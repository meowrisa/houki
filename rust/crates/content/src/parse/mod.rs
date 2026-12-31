//! Message payloads into [`Post`] values.
//!
//! Ids are only checked for presence here; `aaacord-net` validates snowflakes
//! before putting one into a request.

mod components;
mod embeds;
mod reactions;
mod stickers;
mod system;

pub use components::*;
pub use embeds::*;
pub use reactions::*;
pub use stickers::*;
pub use system::*;

use crate::plain::{invite_preview, safe_preview};
use aaacord_types::activity::{ActivityInvite, InviteKind};
use aaacord_types::json::Json;
use aaacord_types::{Attachment, Post, Text};
use chrono::{DateTime, NaiveDateTime, Utc};
use serde_json::Value;

/// Shown for a message with nothing to render.
pub const NO_CONTENT: &str = "[No visible text or media]";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ParseError {
    #[error("the message has no id")]
    MissingId,
    #[error("the message has no author")]
    MissingAuthor,
    #[error("the message has no readable timestamp")]
    BadTimestamp,
}

/// An ISO 8601 timestamp; one without an offset is UTC.
pub fn parse_time(value: &str) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value)
        .map(|at| at.with_timezone(&Utc))
        .ok()
        .or_else(|| {
            NaiveDateTime::parse_from_str(value, "%Y-%m-%dT%H:%M:%S%.f")
                .ok()
                .map(|at| at.and_utc())
        })
}

fn number(value: &Value, key: &str) -> Option<i32> {
    value.int(key).and_then(|n| i32::try_from(n).ok())
}

/// A non-negative count; anything else reads as zero.
fn unsigned(value: &Value, key: &str) -> u32 {
    value
        .int(key)
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0)
}

pub fn parse_attachment(data: &Value) -> Attachment {
    let content_type = data.str_("content_type");
    let content_type = content_type.split(';').next().unwrap_or("");
    Attachment {
        id: data.text("id"),
        name: data.text("filename"),
        description: data.text("description"),
        url: data.text("url"),
        proxy_url: data.text("proxy_url"),
        content_type: content_type.to_lowercase().into(),
        size: data
            .int("size")
            .and_then(|n| u64::try_from(n).ok())
            .unwrap_or(0),
        width: unsigned(data, "width"),
        height: unsigned(data, "height"),
        duration: data.field("duration_secs").as_f64().unwrap_or(0.0),
        waveform: data.text("waveform"),
    }
}

pub fn parse_invite(msg: &Value) -> Option<ActivityInvite> {
    let activity = msg.field("activity");
    if !activity.is_object() {
        return None;
    }
    let kind = match number(activity, "type") {
        Some(1) => InviteKind::Join,
        Some(3) => InviteKind::Listen,
        Some(5) => InviteKind::Request,
        _ => return None,
    };
    let application = msg.field("application");
    let app_id = application.id("id").or_else(|| msg.id("application_id"));
    let name = match activity.str_("name_override") {
        "" => application.str_("name"),
        value => value,
    };
    let icon = match activity.str_("icon_override") {
        "" => application.str_("icon"),
        value => value,
    };
    Some(ActivityInvite {
        kind,
        party_id: activity.text("party_id"),
        app_id,
        name: name.into(),
        icon: icon.into(),
    })
}

/// A complete message, as sent in history and `MESSAGE_CREATE`.
pub fn parse_post(msg: &Value) -> Result<Post, ParseError> {
    let author_data = msg.field("author");
    let user_id = author_data.id("id").ok_or(ParseError::MissingAuthor)?;
    let id = msg.id("id").ok_or(ParseError::MissingId)?;
    let at = parse_time(msg.str_("timestamp")).ok_or(ParseError::BadTimestamp)?;
    let author = match author_data.display_name() {
        "" => "Someone",
        name => name,
    };
    let kind = number(msg, "type").unwrap_or(0);

    let mut body = msg.str_("content").to_owned();
    let mut synthetic = false;
    if let Some(system) = system_text(msg, kind, author, at) {
        body = system;
        synthetic = true;
    } else if body.is_empty()
        && ["attachments", "embeds", "sticker_items", "components"]
            .iter()
            .all(|key| msg.list(key).is_empty())
        && number(msg, "flags").unwrap_or(0) as u64 & Post::FLAG_COMPONENTS_V2 == 0
        && parse_invite(msg).is_none()
    {
        body = match kind {
            24 => "AutoModeration action.",
            41 => "Gift.",
            46 => "Poll results.",
            48 => "Nitro promotion.",
            50 => "Gift prompt.",
            64 => "Group invite.",
            66 => "Server boost.",
            20 => "Command response",
            _ => NO_CONTENT,
        }
        .to_owned();
        synthetic = true;
    }

    let mut post = Post::new(id, user_id, author, body, at);
    let reference = msg.field("referenced_message");
    let reply_to = msg.field("message_reference").id("message_id");
    post.quote = if reference.is_object() {
        let author = reference.field("author").display_name();
        let raw = reference.str_("content");
        let preview = if !raw.is_empty() {
            safe_preview(raw)
        } else if let Some(invite) = parse_invite(reference) {
            invite_preview(&invite)
        } else {
            String::new()
        };
        Some(format!("{author}   {preview}").into())
    } else {
        reply_to
            .as_ref()
            .map(|_| "Original message unavailable".into())
    };
    post.avatar = author_data.id("avatar");
    post.handle = author_data.text("username");
    post.bot = author_data.flag("bot");
    post.nickname = msg.field("member").id("nick");
    post.reply_to = reply_to;
    post.nonce = msg.id("nonce");
    post.edited = !msg.str_("edited_timestamp").is_empty();
    post.synthetic = synthetic;
    post.kind = kind;
    merge_post(&mut post, msg);
    Ok(post)
}

/// Applies a `MESSAGE_UPDATE`. A field the payload does not carry keeps its old
/// value; an empty array clears it. Clone first to compare before and after.
pub fn merge_post(post: &mut Post, msg: &Value) {
    let has = |key: &str| msg.get(key).is_some();
    if has("type") {
        post.kind = number(msg, "type").unwrap_or(post.kind);
    }
    if is_system_message(post.kind) {
        // Only rewrite the line when the payload carries what it is built from.
        if system_text_input(post.kind).is_none_or(has)
            && let Some(system) = system_text(msg, post.kind, &post.author, post.at)
        {
            post.text = system.into();
            post.synthetic = true;
        }
    } else if let Some(text) = msg.field("content").as_str()
        && (!text.is_empty() || !post.synthetic)
    {
        post.text = text.into();
        post.synthetic = false;
    }
    if has("edited_timestamp") {
        post.edited = !msg.str_("edited_timestamp").is_empty();
    }
    if has("pinned") {
        post.pinned = msg.flag("pinned");
    }
    if has("thread") {
        post.thread_id = msg.field("thread").id("id");
    }
    if has("mention_everyone") {
        post.mentioned_everyone = msg.flag("mention_everyone");
    }
    if has("mentions") {
        post.mentions.clear();
        for person in msg.list("mentions") {
            let Some(id) = person.id("id") else { continue };
            let name: Text = person.display_name().into();
            match post.mentions.iter_mut().find(|(known, _)| *known == id) {
                Some(entry) => entry.1 = name,
                None => post.mentions.push((id, name)),
            }
        }
    }
    if has("mention_roles") {
        post.role_mentions = msg
            .list("mention_roles")
            .iter()
            .filter_map(Value::as_str)
            .filter(|role| !role.is_empty())
            .map(Into::into)
            .collect();
    }
    if has("attachments") {
        post.attachments = msg
            .list("attachments")
            .iter()
            .take(10)
            .map(parse_attachment)
            .collect();
    }
    if has("sticker_items") {
        let items = msg.list("sticker_items");
        post.stickers = parse_stickers(&items[..items.len().min(3)], "", "Discord");
    }
    if has("embeds") {
        post.embeds = msg
            .list("embeds")
            .iter()
            .take(10)
            .map(parse_embed)
            .collect();
    }
    if has("flags") {
        post.flags = msg.field("flags").as_u64().unwrap_or(0);
    }
    let interaction = msg.field("interaction");
    if interaction.is_object() {
        post.interaction_name = interaction.text("name");
        post.interaction_user = interaction.field("user").display_name().into();
    }
    if has("components") {
        post.components = parse_components(msg);
    }
    let application = msg
        .id("application_id")
        .or_else(|| msg.field("interaction_metadata").id("application_id"));
    if application.is_some() || has("application_id") {
        post.application_id = application;
    }
    if has("activity") {
        post.invite = parse_invite(msg);
    }
    let has_body = post.components_v2()
        || !post.components.is_empty()
        || !post.embeds.is_empty()
        || !post.attachments.is_empty()
        || !post.stickers.is_empty()
        || post.invite.is_some();
    if post.synthetic && &*post.text == NO_CONTENT && has_body {
        post.text = "".into();
        post.synthetic = false;
    }
    if has("reactions") {
        post.reactions = parse_reactions(msg.list("reactions"));
    }
}
