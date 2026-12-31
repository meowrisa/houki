//! Text without formatting: previews, copy text and size labels.

use crate::scan::Scanner;
use aaacord_types::Post;
use aaacord_types::activity::{ActivityInvite, InviteKind};

/// Shown in place of any text that has a spoiler.
pub const SPOILER_PREVIEW: &str = "Contains a spoiler";

/// `<a?:name:id>` as previews accept it, without the length limits of a real
/// token. Returns the end and the name.
fn loose_emoji(text: &str, at: usize) -> Option<(usize, &str)> {
    let rest = &text[at..];
    let body = rest
        .strip_prefix("<:")
        .or_else(|| rest.strip_prefix("<a:"))?;
    let name_end = body.find(|c: char| !(c.is_alphanumeric() || c == '_' || c == '-'))?;
    let digits = body[name_end..].strip_prefix(':')?;
    let id_end = digits.find(|c: char| !c.is_ascii_digit())?;
    if name_end == 0 || id_end == 0 || !digits[id_end..].starts_with('>') {
        return None;
    }
    let end = at + rest.len() - digits.len() + id_end + 1;
    Some((end, &body[..name_end]))
}

/// The replacement for the token at `at`, and where the token ends.
fn replacement<'a>(scanner: &mut Scanner<'a>, at: usize) -> Option<(usize, [&'a str; 3])> {
    let text = scanner.text;
    let bare = |end: usize, inner: &'a str| Some((end, ["", inner, ""]));
    match *text.as_bytes().get(at)? {
        b'`' => {
            if let Some(end) = scanner.fence(at) {
                return bare(end, text[at + 3..end - 3].trim());
            }
            let end = scanner.code(at)?;
            bare(end, &text[at + 1..end - 1])
        }
        b'[' => {
            let (label_end, end) = scanner.masked(at, false)?;
            bare(end, &text[at + 1..label_end])
        }
        b'<' => {
            if let Some((end, name)) = loose_emoji(text, at) {
                return Some((end, [":", name, ":"]));
            }
            let (sigil, end) = scanner.mention(at)?;
            let word = match sigil {
                "<#" => "#channel",
                "<@&" => "@role",
                _ => "@user",
            };
            bare(end, word)
        }
        b'*' => [2, 1].into_iter().find_map(|width| {
            let end = scanner.wrapped(at, b'*', width)?;
            bare(end, &text[at + width..end - width])
        }),
        delimiter @ (b'_' | b'~') => {
            let end = scanner.wrapped(at, delimiter, 2)?;
            bare(end, &text[at + 2..end - 2])
        }
        _ => None,
    }
}

/// One line of text safe to show outside the chat: spoilers are concealed and
/// formatting and ids are removed.
pub fn safe_preview(text: &str) -> String {
    if text.contains("||") {
        return SPOILER_PREVIEW.to_owned();
    }
    let line = text
        .replace("\r\n", " ")
        .replace(['\r', '\n', '\u{c}', '\u{85}', '\u{2028}', '\u{2029}'], " ");
    let mut scanner = Scanner::new(&line);
    let mut out = String::with_capacity(line.len());
    let (mut past, mut at) = (0, 0);
    while at < line.len() {
        match replacement(&mut scanner, at) {
            Some((end, parts)) => {
                out.push_str(&line[past..at]);
                parts.iter().for_each(|part| out.push_str(part));
                past = end;
                at = end;
            }
            None => at += 1,
        }
    }
    out.push_str(&line[past..]);
    out
}

/// Short summary of an activity invitation for previews and notifications.
pub fn invite_preview(invite: &ActivityInvite) -> String {
    match invite.kind {
        InviteKind::Join if invite.name.is_empty() => "Invited you to play".to_owned(),
        InviteKind::Join => format!("Invited you to play {}", invite.name),
        InviteKind::Listen => "Invited you to listen along".to_owned(),
        InviteKind::Request if invite.name.is_empty() => "Asked to join".to_owned(),
        InviteKind::Request => format!("Asked to join {}", invite.name),
    }
}

/// The preview of a whole message: its text, invitation summary, or attachment names.
pub fn post_preview(post: &Post) -> String {
    if !post.text.is_empty() {
        return safe_preview(&post.text);
    }
    if let Some(invite) = &post.invite {
        return invite_preview(invite);
    }
    let names: Vec<&str> = post.attachments.iter().map(|a| &*a.name).collect();
    names.join(", ")
}

/// What "Copy message" puts on the clipboard: the raw text, then attachment links.
pub fn copy_text(post: &Post) -> String {
    let parts: Vec<&str> = std::iter::once(&*post.text)
        .chain(post.attachments.iter().map(|a| &*a.url))
        .filter(|part| !part.is_empty())
        .collect();
    parts.join("\n").trim_end().to_owned()
}

/// `512 B`, `8.0 KiB` or `1.5 MiB`.
pub fn size_label(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}
