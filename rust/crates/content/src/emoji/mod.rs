//! Finding emoji in text. See [`twemoji`](TwemojiArchive) for the artwork.

mod catalog;
mod custom;
mod twemoji;

pub use catalog::*;
pub use custom::*;
pub use twemoji::*;

use crate::text::utf16_len;

fn is_regional(c: char) -> bool {
    matches!(c, '\u{1F1E6}'..='\u{1F1FF}')
}

fn is_base(c: char) -> bool {
    matches!(u32::from(c),
        0x1F000..=0x1FAFF
        | 0x2600..=0x27BF
        | 0x2300..=0x23FF
        | 0x2B00..=0x2BFF
        | 0x2190..=0x21FF
        | 0x25A0..=0x25FF
        | 0x00A9 | 0x00AE | 0x203C | 0x2049 | 0x2122 | 0x2139 | 0x24C2
        | 0x2934 | 0x2935 | 0x3030 | 0x303D | 0x3297 | 0x3299)
}

/// Variation selectors, skin tones and tag characters.
fn is_modifier(c: char) -> bool {
    matches!(c, '\u{FE0F}' | '\u{FE0E}' | '\u{1F3FB}'..='\u{1F3FF}' | '\u{E0020}'..='\u{E007F}')
}

/// Byte length of the emoji sequence starting at `at`: flags, keycaps, and bases
/// with modifiers joined by zero-width joiners.
pub fn read_emoji(text: &str, at: usize) -> Option<usize> {
    let mut chars = text.get(at..)?.chars().peekable();
    let first = chars.next()?;
    let mut length = first.len_utf8();
    if is_regional(first) {
        let second = chars.next().filter(|&c| is_regional(c))?;
        return Some(length + second.len_utf8());
    }
    if first.is_ascii_digit() || first == '#' || first == '*' {
        if chars.next_if_eq(&'\u{FE0F}').is_some() {
            length += '\u{FE0F}'.len_utf8();
        }
        let cap = chars.next().filter(|&c| c == '\u{20E3}')?;
        return Some(length + cap.len_utf8());
    }
    if !is_base(first) {
        return None;
    }
    loop {
        if let Some(c) = chars.next_if(|&c| is_modifier(c)) {
            length += c.len_utf8();
            continue;
        }
        if chars.next_if_eq(&'\u{200D}').is_some()
            && let Some(joined) = chars.next_if(|&c| is_base(c))
        {
            length += '\u{200D}'.len_utf8() + joined.len_utf8();
            continue;
        }
        return Some(length);
    }
}

/// The text cut into runs; the flag marks a single emoji.
pub fn split(text: &str) -> Vec<(&str, bool)> {
    let mut parts = Vec::new();
    let (mut start, mut at) = (0, 0);
    while let Some(c) = text[at..].chars().next() {
        // ASCII can only begin an emoji as a keycap.
        let possible = !c.is_ascii() || c.is_ascii_digit() || c == '#' || c == '*';
        match possible.then(|| read_emoji(text, at)).flatten() {
            Some(length) => {
                if at > start {
                    parts.push((&text[start..at], false));
                }
                parts.push((&text[at..at + length], true));
                at += length;
                start = at;
            }
            None => at += c.len_utf8(),
        }
    }
    if start < text.len() {
        parts.push((&text[start..], false));
    }
    parts
}

/// One to nine emoji and nothing else but whitespace, so they can be drawn large.
pub fn only_emoji(text: &str) -> bool {
    if text.is_empty() || utf16_len(text) > 256 {
        return false;
    }
    let (mut at, mut count) = (0, 0);
    while let Some(c) = text[at..].chars().next() {
        let custom = custom_token_at(text, at).map(|(length, _)| length);
        if let Some(length) = custom.or_else(|| read_emoji(text, at)) {
            count += 1;
            at += length;
        } else if matches!(c, ' ' | '\t' | '\n' | '\r') {
            at += 1;
        } else {
            return false;
        }
    }
    (1..=9).contains(&count)
}
