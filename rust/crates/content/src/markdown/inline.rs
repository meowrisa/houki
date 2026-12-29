//! Inline tokens. A fenced block found at the top level is handed back to the
//! block layer; inside a span it degrades to inline code.

use super::{Inline, Link, MAX_NESTING};
use crate::emoji::{self, custom_token_at};
use crate::links::{discord_link, trim_url, web_link};
use crate::scan::Scanner;
use crate::times::TimestampStyle;

pub(super) enum Piece {
    Inline(Inline),
    Fence {
        language: Option<String>,
        code: String,
    },
}

#[derive(Default)]
struct Output(Vec<Piece>);

impl Output {
    fn push(&mut self, inline: Inline) {
        self.0.push(Piece::Inline(inline));
    }

    fn literal(&mut self, text: &str) {
        if text.is_empty() {
            return;
        }
        match self.0.last_mut() {
            Some(Piece::Inline(Inline::Text(last))) => last.push_str(text),
            _ => self.push(Inline::Text(text.to_owned())),
        }
    }

    /// Text outside any token: splits out line breaks and emoji.
    fn plain(&mut self, text: &str) {
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                self.push(Inline::LineBreak);
            }
            for (part, is_emoji) in emoji::split(line.strip_suffix('\r').unwrap_or(line)) {
                if is_emoji {
                    self.push(Inline::Emoji(part.to_owned()));
                } else {
                    self.literal(part);
                }
            }
        }
    }
}

/// Code and its language from the body of a fence.
fn fenced(body: &str) -> (Option<String>, String) {
    let (mut language, mut code) = (None, body);
    if let Some(newline) = body.find('\n').filter(|&at| at < 28) {
        let first = body[..newline].trim();
        if first
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '#' | '+' | '-'))
        {
            language = Some(first.to_owned()).filter(|name| !name.is_empty());
            code = &body[newline + 1..];
        }
    }
    (language, code.trim_end_matches(['\r', '\n']).to_owned())
}

fn nested(text: &str, markdown: bool, depth: u32) -> Vec<Inline> {
    if depth >= MAX_NESTING {
        return vec![Inline::Text(text.to_owned())];
    }
    into_inlines(pieces(text, markdown, depth + 1))
}

pub(super) fn into_inlines(pieces: Vec<Piece>) -> Vec<Inline> {
    pieces
        .into_iter()
        .filter_map(|piece| match piece {
            Piece::Inline(inline) => Some(inline),
            Piece::Fence { .. } => None,
        })
        .collect()
}

/// Reads the token at `at`, if any, and returns where it ends.
fn token(
    scanner: &mut Scanner<'_>,
    at: usize,
    markdown: bool,
    depth: u32,
    out: &mut Vec<Piece>,
) -> Option<usize> {
    let text = scanner.text;
    let inline = |out: &mut Vec<Piece>, value| out.push(Piece::Inline(value));
    let literal = |out: &mut Vec<Piece>, end: usize| {
        inline(out, Inline::Text(text[at..end].to_owned()));
        Some(end)
    };
    match *text.as_bytes().get(at)? {
        b'\\' => {
            let end = scanner.escape(at)?;
            let from = if markdown { at + 1 } else { at };
            inline(out, Inline::Text(text[from..end].to_owned()));
            Some(end)
        }
        b'`' => {
            if let Some(end) = scanner.fence(at) {
                if !markdown {
                    return literal(out, end);
                }
                let (language, code) = fenced(&text[at + 3..end - 3]);
                if depth == 0 {
                    out.push(Piece::Fence { language, code });
                } else {
                    inline(out, Inline::Code(code));
                }
                return Some(end);
            }
            let end = scanner.code(at)?;
            if !markdown {
                return literal(out, end);
            }
            inline(out, Inline::Code(text[at + 1..end - 1].to_owned()));
            Some(end)
        }
        b'|' => {
            let end = scanner.spoiler(at)?;
            let content = nested(&text[at + 2..end - 2], markdown, depth);
            inline(out, Inline::Spoiler(content));
            Some(end)
        }
        b'<' => {
            if let Some((sigil, end)) = scanner.mention(at) {
                let id = text[at + sigil.len()..end - 1].into();
                let mention = match sigil {
                    "<#" => Inline::ChannelMention(id),
                    "<@&" => Inline::RoleMention(id),
                    _ => Inline::UserMention(id),
                };
                inline(out, mention);
                return Some(end);
            }
            if let Some((length, emoji)) = custom_token_at(text, at) {
                inline(out, Inline::CustomEmoji(emoji));
                return Some(at + length);
            }
            let end = scanner.timestamp(at)?;
            let mut fields = text[at + 3..end - 1].split(':');
            let unix: i64 = fields.next()?.parse().ok()?;
            if !TimestampStyle::RANGE.contains(&unix) {
                return literal(out, end);
            }
            let style = fields
                .next()
                .and_then(|f| f.chars().next())
                .and_then(TimestampStyle::from_char)
                .unwrap_or_default();
            inline(out, Inline::Timestamp { unix, style });
            Some(end)
        }
        b'@' => {
            let end = scanner.broadcast(at)?;
            let mention = if &text[at..end] == "@here" {
                Inline::Here
            } else {
                Inline::Everyone
            };
            inline(out, mention);
            Some(end)
        }
        b'h' | b'H' => {
            let end = scanner.url(at)?;
            let trimmed = trim_url(&text[at..end]);
            let Some(url) = web_link(trimmed) else {
                return literal(out, end);
            };
            inline(
                out,
                Inline::Link(Link {
                    url: url.to_string(),
                    text: trimmed.to_owned(),
                    masked: false,
                    discord: discord_link(&url),
                }),
            );
            // Punctuation trimmed off the link is ordinary text.
            Some(at + trimmed.len())
        }
        b'[' => {
            let (label_end, end) = scanner.masked(at, true)?;
            let target = trim_url(&text[label_end + 2..end - 1]);
            let Some(url) = web_link(target).filter(|_| markdown) else {
                return literal(out, end);
            };
            inline(
                out,
                Inline::Link(Link {
                    url: url.to_string(),
                    text: text[at + 1..label_end].to_owned(),
                    masked: true,
                    discord: discord_link(&url),
                }),
            );
            Some(end)
        }
        delimiter @ (b'*' | b'_' | b'~') => {
            let widths: &[usize] = if delimiter == b'*' { &[3, 2, 1] } else { &[2] };
            let (width, end) = widths
                .iter()
                .find_map(|&width| Some((width, scanner.wrapped(at, delimiter, width)?)))?;
            if !markdown {
                return literal(out, end);
            }
            let content = nested(&text[at + width..end - width], markdown, depth);
            let span = match (delimiter, width) {
                (b'*', 3) => Inline::Bold(vec![Inline::Italic(content)]),
                (b'*', 2) => Inline::Bold(content),
                (b'*', _) => Inline::Italic(content),
                (b'_', _) => Inline::Underline(content),
                _ => Inline::Strikethrough(content),
            };
            inline(out, span);
            Some(end)
        }
        _ => None,
    }
}

pub(super) fn pieces(text: &str, markdown: bool, depth: u32) -> Vec<Piece> {
    let mut scanner = Scanner::new(text);
    let mut out = Output::default();
    let mut found = Vec::new();
    let (mut plain, mut at) = (0, 0);
    while at < text.len() {
        match token(&mut scanner, at, markdown, depth, &mut found) {
            Some(end) => {
                out.plain(&text[plain..at]);
                for piece in found.drain(..) {
                    match piece {
                        Piece::Inline(Inline::Text(literal)) => out.literal(&literal),
                        other => out.0.push(other),
                    }
                }
                plain = end;
                at = end;
            }
            // Delimiters are ASCII, so a continuation byte never starts a token.
            None => at += 1,
        }
    }
    out.plain(&text[plain..]);
    out.0
}
