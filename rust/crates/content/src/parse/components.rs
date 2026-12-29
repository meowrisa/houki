//! Message components (classic and V2) and application modals.

use super::embeds::{color, picture};
use super::number;
use crate::text::take_utf16;
use aaacord_types::json::Json;
use aaacord_types::{Component, ComponentOption, Id, Post, Text, is_snowflake};
use serde_json::Value;

/// Components kept per message, counting nested ones.
pub const MAX_COMPONENTS: u32 = 80;
/// Deepest nesting level read; the top level is zero.
pub const MAX_COMPONENT_DEPTH: u32 = 6;

fn emoji_text(emoji: &Value) -> Text {
    let (name, id) = (emoji.str_("name"), emoji.str_("id"));
    if id.is_empty() {
        return name.into();
    }
    let animated = if emoji.flag("animated") { "a" } else { "" };
    format!("<{animated}:{name}:{id}>").into()
}

fn read(item: &Value, depth: u32, kind: i32, remaining: &mut u32) -> Component {
    *remaining = remaining.saturating_sub(1);
    let bounded = |key: &str, fallback: i32, low: i32, high: i32| {
        number(item, key).unwrap_or(fallback).clamp(low, high) as u32
    };
    let label = match kind {
        10 => "content",
        11..=13 => "description",
        3 | 5..=8 => "placeholder",
        _ => "label",
    };
    let off = |key: &str| item.field(key).as_bool() == Some(false);
    let mut part = Component {
        kind,
        style: number(item, "style").unwrap_or(0),
        color: color(item, "accent_color"),
        min: bounded("min_values", 1, 0, 25),
        max: bounded("max_values", 1, 1, 25),
        min_length: bounded("min_length", 0, 0, 4000),
        max_length: number(item, "max_length")
            .filter(|n| (1..=4000).contains(n))
            .map_or(4000, |n| n as u32),
        required: kind != 4 || !off("required"),
        disabled: item.flag("disabled"),
        spoiler: item.flag("spoiler"),
        divider: !off("divider"),
        spacing: number(item, "spacing").unwrap_or(1),
        text: item.text(label),
        placeholder: item.text("placeholder"),
        value: item.text("value"),
        description: item.text("description"),
        custom_id: item.text("custom_id"),
        url: item.text("url"),
        emoji: emoji_text(item.field("emoji")),
        media: picture(item.field(if kind == 13 { "file" } else { "media" })),
        ..Component::default()
    };
    if kind == 3 {
        part.options = item
            .list("options")
            .iter()
            .take(25)
            .map(|option| ComponentOption {
                label: option.text("label"),
                value: option.text("value"),
                description: option.text("description"),
                emoji: emoji_text(option.field("emoji")),
                selected: option.flag("default"),
            })
            .collect();
    }
    if (5..=8).contains(&kind) {
        part.defaults = item
            .list("default_values")
            .iter()
            .take(25)
            .map(|value| Id::from(value.str_("id")))
            .collect();
    }
    if kind == 8 {
        part.channel_types = item
            .list("channel_types")
            .iter()
            .take(32)
            .map(|v| v.as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(-1))
            .collect();
    }
    if depth >= MAX_COMPONENT_DEPTH || *remaining == 0 {
        return part;
    }
    let child_kind = |child: &Value| number(child, "type").unwrap_or(0);
    let accessory = item.field("accessory");
    if kind == 9 && accessory.is_object() {
        let child = read(accessory, depth + 1, child_kind(accessory), remaining);
        part.accessory = Some(Box::new(child));
    }
    let single = item.field("component");
    if kind == 18 && single.is_object() {
        part.children = vec![read(single, depth + 1, child_kind(single), remaining)];
    } else if matches!(kind, 1 | 9 | 12 | 17 | 18) {
        let (key, limit) = if kind == 12 {
            ("items", 10)
        } else {
            ("components", 40)
        };
        for child in item.list(key).iter().take(limit) {
            if *remaining == 0 {
                break;
            }
            // Gallery items have no type of their own; they draw as thumbnails.
            let kind = if kind == 12 { 11 } else { child_kind(child) };
            part.children.push(read(child, depth + 1, kind, remaining));
        }
    }
    part
}

/// The `components` of a message or modal, bounded in count and depth.
pub fn parse_components(message: &Value) -> Vec<Component> {
    let mut remaining = MAX_COMPONENTS;
    let mut parts = Vec::new();
    for item in message.list("components").iter().take(40) {
        if remaining == 0 {
            break;
        }
        let kind = number(item, "type").unwrap_or(0);
        parts.push(read(item, 0, kind, &mut remaining));
    }
    parts
}

/// A form an application asked the client to show.
#[derive(Clone, Debug, PartialEq)]
pub struct ModalRequest {
    pub id: Id,
    pub application_id: Id,
    pub channel_id: Id,
    pub guild_id: Option<Id>,
    pub title: Text,
    pub custom_id: Text,
    pub components: Vec<Component>,
}

/// `INTERACTION_MODAL_CREATE`. Malformed ids are refused because they are echoed
/// back on submit.
pub fn parse_modal(data: &Value) -> Option<ModalRequest> {
    let id = data.str_("id");
    let application = match data.field("application").str_("id") {
        "" => data.str_("application_id"),
        id => id,
    };
    let custom_id = data.str_("custom_id");
    if !is_snowflake(id)
        || !is_snowflake(application)
        || !(1..=100).contains(&custom_id.chars().count())
    {
        return None;
    }
    Some(ModalRequest {
        id: id.into(),
        application_id: application.into(),
        channel_id: data.text("channel_id"),
        guild_id: data.id("guild_id"),
        title: take_utf16(data.str_("title"), 45).into(),
        custom_id: custom_id.into(),
        components: parse_components(data),
    })
}

fn is_select(kind: i32) -> bool {
    kind == 3 || (5..=8).contains(&kind)
}

/// Whether a button or select of this message may be used. The caller also
/// requires a live, resumable session.
pub fn can_interact(post: &Post, part: &Component) -> bool {
    !post.deleted
        && !part.disabled
        && post.application_id.as_deref().is_some_and(is_snowflake)
        && (1..=100).contains(&part.custom_id.chars().count())
        && (part.kind == 2 && (1..=4).contains(&part.style) || is_select(part.kind))
}

/// Whether the chosen values are acceptable for this select.
pub fn valid_selection(part: &Component, values: &[&str]) -> bool {
    let count = values.len();
    is_select(part.kind)
        && count >= part.min as usize
        && count <= part.max as usize
        && values.iter().enumerate().all(|(at, value)| {
            !values[..at].contains(value)
                && if part.kind == 3 {
                    part.options.iter().any(|option| &*option.value == *value)
                } else {
                    is_snowflake(value)
                }
        })
}
