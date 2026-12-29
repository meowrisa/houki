//! Sticker entries of messages, guilds and packs.

use super::number;
use crate::text::clean_text;
use aaacord_types::json::Json;
use aaacord_types::{Sticker, Text, is_snowflake};
use serde_json::Value;
use std::collections::HashSet;

/// A nonzero numeric id, safe to put in a media address.
fn valid_id(id: &str) -> bool {
    is_snowflake(id) && id.parse::<u64>().is_ok_and(|n| n > 0)
}

fn tags(value: &str) -> Vec<Text> {
    let mut seen = HashSet::new();
    value
        .split(',')
        .map(|tag| clean_text(tag.trim(), 32))
        .filter(|tag| !tag.is_empty() && seen.insert(tag.to_lowercase()))
        .take(16)
        .map(Into::into)
        .collect()
}

/// Reads sticker items, skipping unavailable, malformed and repeated ones.
pub fn parse_stickers(items: &[Value], pack_id: &str, pack_name: &str) -> Vec<Sticker> {
    let mut pack = clean_text(pack_name, 100);
    if pack.is_empty() {
        pack = "Discord".into();
    }
    let mut seen = HashSet::new();
    items
        .iter()
        .filter_map(|item| {
            let id = item.str_("id");
            let unavailable = item.field("available").as_bool() == Some(false);
            if !valid_id(id) || unavailable || !seen.insert(id) {
                return None;
            }
            let mut name = clean_text(item.str_("name"), 80);
            if name.is_empty() {
                name = "Sticker".into();
            }
            Some(Sticker {
                id: id.into(),
                name: name.into(),
                pack: pack.as_str().into(),
                pack_id: pack_id.into(),
                tags: tags(item.str_("tags")),
                format: number(item, "format_type").unwrap_or(1),
                local_path: "".into(),
            })
        })
        .collect()
}

/// The CDN picture of a Discord sticker. `None` for Lottie and local stickers.
pub fn sticker_url(sticker: &Sticker) -> Option<String> {
    let extension = match sticker.format {
        1 | 2 => "png",
        4 => "gif",
        _ => return None,
    };
    (sticker.local_path.is_empty() && valid_id(&sticker.id)).then(|| {
        format!(
            "https://media.discordapp.net/stickers/{}.{extension}",
            sticker.id
        )
    })
}
