//! Embed cards.

use super::{parse_time, unsigned};
use aaacord_types::json::Json;
use aaacord_types::{Embed, EmbedField, Media};
use serde_json::Value;

fn media(data: &Value, url_key: &str, proxy_key: &str) -> Option<Media> {
    let media = Media {
        id: data.text("attachment_id"),
        url: data.text(url_key),
        proxy_url: data.text(proxy_key),
        content_type: data.text("content_type"),
        width: unsigned(data, "width"),
        height: unsigned(data, "height"),
    };
    let named = !media.url.is_empty() || !media.proxy_url.is_empty() || !media.id.is_empty();
    named.then_some(media)
}

/// The `url` form used by embed pictures and component media.
pub(super) fn picture(data: &Value) -> Option<Media> {
    media(data, "url", "proxy_url")
}

pub(super) fn color(data: &Value, key: &str) -> Option<u32> {
    data.int(key)
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n <= 0xFF_FFFF)
}

pub fn parse_embed(data: &Value) -> Embed {
    let author = data.field("author");
    let provider = data.field("provider");
    let footer = data.field("footer");
    Embed {
        kind: data.text("type"),
        title: data.text("title"),
        body: data.text("description"),
        url: data.text("url"),
        color: color(data, "color"),
        timestamp: parse_time(data.str_("timestamp")),
        provider: provider.text("name"),
        provider_url: provider.text("url"),
        author: author.text("name"),
        author_url: author.text("url"),
        author_icon: media(author, "icon_url", "proxy_icon_url"),
        footer: footer.text("text"),
        footer_icon: media(footer, "icon_url", "proxy_icon_url"),
        image: picture(data.field("image")),
        thumbnail: picture(data.field("thumbnail")),
        video: picture(data.field("video")),
        fields: data
            .list("fields")
            .iter()
            .take(25)
            .map(|field| EmbedField {
                name: field.text("name"),
                value: field.text("value"),
                inline: field.flag("inline"),
            })
            .collect(),
    }
}
