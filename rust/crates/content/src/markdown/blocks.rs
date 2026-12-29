//! Line structure: quotes, lists, headings, subtext and fenced code.

use super::inline::{Piece, pieces};
use super::{Block, Inline, LineStyle, ListItem, MAX_QUOTE_DEPTH, Options};
use crate::scan::Scanner;
use std::iter::Peekable;

enum Kind {
    Plain,
    Heading(u8),
    Subtext,
    Item {
        depth: u8,
        number: Option<u32>,
        style: LineStyle,
    },
}

struct Line {
    quote: u8,
    kind: Kind,
    pieces: Vec<Piece>,
}

/// Splits at newlines that are not inside code, a spoiler or an escape.
fn split_lines(text: &str) -> Vec<&str> {
    let mut scanner = Scanner::new(text);
    let mut lines = Vec::new();
    let (mut start, mut at) = (0, 0);
    while at < text.len() {
        let opaque = scanner
            .escape(at)
            .or_else(|| scanner.fence(at))
            .or_else(|| scanner.code(at))
            .or_else(|| scanner.spoiler(at));
        if let Some(end) = opaque {
            at = end;
            continue;
        }
        if text.as_bytes()[at] == b'\n' {
            let line = &text[start..at];
            lines.push(line.strip_suffix('\r').unwrap_or(line));
            start = at + 1;
        }
        at += 1;
    }
    lines.push(&text[start..]);
    lines
}

fn heading(line: &str) -> (LineStyle, &str) {
    for (marker, style) in [
        ("# ", LineStyle::Heading(1)),
        ("## ", LineStyle::Heading(2)),
        ("### ", LineStyle::Heading(3)),
        ("-# ", LineStyle::Subtext),
    ] {
        if let Some(rest) = line.strip_prefix(marker) {
            return (style, rest);
        }
    }
    (LineStyle::Normal, line)
}

/// A list marker: its depth, number and the text after it.
fn list_item(line: &str) -> Option<(u8, Option<u32>, &str)> {
    let item = line.trim_start_matches(' ');
    let depth = ((line.len() - item.len()) / 2).min(10) as u8;
    if let Some(rest) = item.strip_prefix("- ").or_else(|| item.strip_prefix("* ")) {
        return Some((depth, None, rest));
    }
    let digits = item.bytes().take(10).take_while(u8::is_ascii_digit).count();
    if !(1..=9).contains(&digits) {
        return None;
    }
    let rest = item[digits..].strip_prefix(". ")?;
    Some((depth, item[..digits].parse().ok(), rest))
}

fn read_line(mut line: &str, quote_rest: &mut bool) -> Line {
    if !*quote_rest && let Some(rest) = line.strip_prefix(">>> ") {
        *quote_rest = true;
        line = rest;
    }
    let mut quote = u8::from(*quote_rest);
    while quote < MAX_QUOTE_DEPTH
        && let Some(rest) = line.strip_prefix("> ")
    {
        quote += 1;
        line = rest;
    }
    let (kind, content) = match list_item(line) {
        Some((depth, number, rest)) => {
            let (style, content) = heading(rest);
            let kind = Kind::Item {
                depth,
                number,
                style,
            };
            (kind, content)
        }
        None => {
            let (style, content) = heading(line);
            let kind = match style {
                LineStyle::Normal => Kind::Plain,
                LineStyle::Heading(level) => Kind::Heading(level),
                LineStyle::Subtext => Kind::Subtext,
            };
            (kind, content)
        }
    };
    Line {
        quote,
        kind,
        pieces: pieces(content, true, 0),
    }
}

fn is_blank(inlines: &[Inline]) -> bool {
    inlines.iter().all(|inline| match inline {
        Inline::Text(text) => text.trim().is_empty(),
        Inline::LineBreak => true,
        _ => false,
    })
}

#[derive(Default)]
struct Builder {
    blocks: Vec<Block>,
    paragraph: Option<Vec<Inline>>,
}

impl Builder {
    fn flush(&mut self) {
        if let Some(content) = self.paragraph.take() {
            self.blocks.push(Block::Paragraph(content));
        }
    }

    fn text_line(&mut self, content: Vec<Inline>) {
        match &mut self.paragraph {
            Some(paragraph) => {
                paragraph.push(Inline::LineBreak);
                paragraph.extend(content);
            }
            None => self.paragraph = Some(content),
        }
    }

    fn styled(&mut self, kind: &Kind, content: Vec<Inline>) {
        self.flush();
        match *kind {
            Kind::Plain => self.text_line(content),
            Kind::Heading(level) => self.blocks.push(Block::Heading { level, content }),
            Kind::Subtext => self.blocks.push(Block::Subtext(content)),
            Kind::Item {
                depth,
                number,
                style,
            } => {
                let item = ListItem {
                    depth,
                    number,
                    style,
                    content,
                };
                match self.blocks.last_mut() {
                    Some(Block::List(items)) => items.push(item),
                    _ => self.blocks.push(Block::List(vec![item])),
                }
            }
        }
    }

    /// Adds a line, breaking it wherever it holds a fenced code block.
    fn line(&mut self, line: Line) {
        let mut segment = Vec::new();
        let mut fenced = false;
        for piece in line.pieces {
            match piece {
                Piece::Inline(inline) => segment.push(inline),
                Piece::Fence { language, code } => {
                    let before = std::mem::take(&mut segment);
                    if !is_blank(&before) {
                        if fenced || matches!(line.kind, Kind::Plain) {
                            self.text_line(before);
                        } else {
                            self.styled(&line.kind, before);
                        }
                    }
                    self.flush();
                    self.blocks.push(Block::CodeBlock { language, code });
                    fenced = true;
                }
            }
        }
        if fenced {
            if !is_blank(&segment) {
                self.text_line(segment);
            }
        } else if matches!(line.kind, Kind::Plain) {
            self.text_line(segment);
        } else {
            self.styled(&line.kind, segment);
        }
    }
}

/// Groups lines at `level`, recursing for deeper quotes. Depth is bounded by
/// [`MAX_QUOTE_DEPTH`].
fn build(lines: &mut Peekable<std::vec::IntoIter<Line>>, level: u8) -> Vec<Block> {
    let mut builder = Builder::default();
    while let Some(quote) = lines.peek().map(|line| line.quote) {
        if quote < level {
            break;
        }
        if quote > level {
            builder.flush();
            let inner = build(lines, level + 1);
            builder.blocks.push(Block::Quote(inner));
        } else if let Some(line) = lines.next() {
            builder.line(line);
        }
    }
    builder.flush();
    builder.blocks
}

pub(super) fn parse(text: &str, options: Options) -> Vec<Block> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut quote_rest = false;
    let lines: Vec<Line> = if options.markdown && options.blocks {
        split_lines(text)
            .into_iter()
            .map(|line| read_line(line, &mut quote_rest))
            .collect()
    } else {
        vec![Line {
            quote: 0,
            kind: Kind::Plain,
            pieces: pieces(text, options.markdown, 0),
        }]
    };
    build(&mut lines.into_iter().peekable(), 0)
}
