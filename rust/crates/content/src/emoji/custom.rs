//! `<:name:id>` and `<a:name:id>` tokens.

use aaacord_types::json::Json;
use aaacord_types::{CustomEmoji, is_snowflake};
use serde_json::Value;

fn is_name_char(c: char) -> bool {
    c.is_alphanumeric() || c == '_' || c == '-'
}

/// The custom emoji token starting at `at`, with its byte length.
pub fn custom_token_at(text: &str, at: usize) -> Option<(usize, CustomEmoji)> {
    let rest = text.get(at..)?;
    let (animated, body) = match rest.strip_prefix("<a:") {
        Some(body) => (true, body),
        None => (false, rest.strip_prefix("<:")?),
    };
    let name_end = body
        .char_indices()
        .take(33)
        .find(|&(_, c)| !is_name_char(c))?
        .0;
    let name = &body[..name_end];
    if !(2..=32).contains(&name.chars().count()) {
        return None;
    }
    let digits = body[name_end..].strip_prefix(':')?;
    let id_end = digits
        .bytes()
        .take(21)
        .take_while(u8::is_ascii_digit)
        .count();
    let id = &digits[..id_end];
    if !is_snowflake(id) || !digits[id_end..].starts_with('>') {
        return None;
    }
    let length = rest.len() - digits.len() + id_end + 1;
    let emoji = CustomEmoji {
        name: name.into(),
        id: id.into(),
        animated,
    };
    Some((length, emoji))
}

/// The emoji when the whole string is one token.
pub fn parse_custom(token: &str) -> Option<CustomEmoji> {
    custom_token_at(token, 0)
        .filter(|(length, _)| *length == token.len())
        .map(|(_, emoji)| emoji)
}

/// Every token in the text as `(byte offset, byte length, emoji)`.
pub fn custom_tokens(text: &str) -> impl Iterator<Item = (usize, usize, CustomEmoji)> + '_ {
    let mut past = 0;
    text.match_indices('<').filter_map(move |(at, _)| {
        if at < past {
            return None;
        }
        let (length, emoji) = custom_token_at(text, at)?;
        past = at + length;
        Some((at, length, emoji))
    })
}

/// The text with each token replaced by `:name:`.
pub fn display_text(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut past = 0;
    for (at, length, emoji) in custom_tokens(text) {
        out.push_str(&text[past..at]);
        out.push(':');
        out.push_str(&emoji.name);
        out.push(':');
        past = at + length;
    }
    out.push_str(&text[past..]);
    out
}

/// The token that stands for the emoji in message text.
pub fn custom_token(emoji: &CustomEmoji) -> String {
    let animated = if emoji.animated { "a" } else { "" };
    format!("<{animated}:{}:{}>", emoji.name, emoji.id)
}

/// The CDN address of the artwork.
pub fn custom_url(emoji: &CustomEmoji, size: u32) -> String {
    let extension = if emoji.animated { "gif" } else { "png" };
    format!(
        "https://cdn.discordapp.com/emojis/{}.{extension}?size={size}",
        emoji.id
    )
}

/// A guild's `emojis` array, keeping at most 200 well-formed entries.
pub fn parse_emoji_list(data: &Value) -> Vec<CustomEmoji> {
    data.list("emojis")
        .iter()
        .filter_map(|item| {
            let (name, id) = (item.str_("name"), item.str_("id"));
            let valid = (2..=32).contains(&name.chars().count()) && is_snowflake(id);
            valid.then(|| CustomEmoji {
                name: name.into(),
                id: id.into(),
                animated: item.flag("animated"),
            })
        })
        .take(200)
        .collect()
}
