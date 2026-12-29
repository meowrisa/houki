//! Thread and forum parsing, forum sorting, tag filtering and search.

use crate::util::{contains_ignore_case, count, non_empty, number, parse_time, strings};
use aaacord_types::json::Json;
use aaacord_types::{
    Access, Channel, ForumInfo, ForumTag, Id, RoomKind, ThreadInfo, snowflake_time,
};
use chrono::{DateTime, Utc};
use serde_json::Value;

pub const ARCHIVE_DURATIONS: [u32; 4] = [60, 1440, 4320, 10080];
const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;

pub fn valid_archive(minutes: u32) -> bool {
    ARCHIVE_DURATIONS.contains(&minutes)
}

pub fn archive_label(minutes: u32) -> String {
    match minutes {
        60 => "1 hour".into(),
        1440 => "1 day".into(),
        4320 => "3 days".into(),
        10080 => "1 week".into(),
        other => format!("{other} minutes"),
    }
}

/// A snowflake for a locally made (demo) thread or message.
pub fn new_snowflake(at: DateTime<Utc>, sequence: u64) -> String {
    let ms = (at.timestamp_millis() - DISCORD_EPOCH_MS).max(0) as u64;
    ((ms << 22) | (sequence & 0xfff)).to_string()
}

pub fn created_at(id: &str) -> Option<DateTime<Utc>> {
    snowflake_time(id).filter(|_| id.bytes().any(|b| b != b'0'))
}

/// Last message time, else archive time, else creation time.
pub fn last_activity(thread: &Channel) -> Option<DateTime<Utc>> {
    thread
        .last_id
        .as_deref()
        .and_then(created_at)
        .or_else(|| thread.thread.as_ref().and_then(|t| t.archived_at))
        .or_else(|| created_at(&thread.id))
}

/// The `available_tags` of a forum channel.
pub fn parse_tags(data: &Value) -> Vec<ForumTag> {
    data.list("available_tags")
        .iter()
        .filter_map(|tag| {
            Some(ForumTag {
                id: tag.id("id")?,
                name: tag.text("name"),
                emoji_id: tag.id("emoji_id"),
                emoji_name: tag.text("emoji_name"),
                moderated: tag.flag("moderated"),
            })
        })
        .collect()
}

/// A tag's chip label: its Unicode emoji (if any) and name.
pub fn tag_label(tag: &ForumTag) -> String {
    if tag.emoji_name.is_empty() {
        tag.name.to_string()
    } else {
        format!("{} {}", tag.emoji_name, tag.name)
    }
}

/// What a thread offers when no directory permissions apply to it.
pub(crate) fn default_access(read_only: bool) -> Access {
    let send = !read_only;
    Access {
        history: true,
        send,
        attach: send,
        memo: send,
        react: send,
        pin: false,
        mention_everyone: false,
        join: false,
        speak: false,
        stream: false,
    }
}

/// Parses a thread object from REST. `guild` is used when the payload lacks one.
pub fn parse_thread(data: &Value, guild: &str, parent_name: Option<&str>) -> Option<Channel> {
    let id = data.id("id")?;
    let meta = data.field("thread_metadata");
    let kind = number(data, "type").unwrap_or(11);
    let info = ThreadInfo {
        owner_id: data.text("owner_id"),
        archived: meta.flag("archived"),
        locked: meta.flag("locked"),
        joined: data.field("thread_member").is_object() || data.field("member").is_object(),
        private: kind == 12,
        announcement: kind == 10,
        auto_archive_minutes: count(meta, "auto_archive_duration").unwrap_or(1440),
        archived_at: parse_time(meta.str_("archive_timestamp")),
        message_count: count(data, "message_count").unwrap_or(0),
        member_count: count(data, "member_count").unwrap_or(0),
        applied_tags: strings(data, "applied_tags"),
    };
    let mut channel = Channel::new(id, data.text("name"), RoomKind::Thread);
    channel.guild_id = non_empty(data.str_("guild_id"))
        .or(non_empty(guild))
        .map(Into::into);
    channel.parent_id = data.id("parent_id");
    channel.last_id = data.id("last_message_id");
    channel.topic = match parent_name.and_then(non_empty) {
        Some(parent) => format!("Thread in #{parent}").into(),
        None => "Thread".into(),
    };
    channel.access = default_access(info.archived || info.locked);
    channel.thread = Some(info);
    Some(channel)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadMember {
    pub thread_id: Id,
    pub user_id: Id,
    pub joined_at: Option<DateTime<Utc>>,
    pub flags: i32,
}

pub fn parse_thread_member(data: &Value) -> ThreadMember {
    ThreadMember {
        thread_id: data.str_("id").into(),
        user_id: data.str_("user_id").into(),
        joined_at: parse_time(data.str_("join_timestamp")),
        flags: number(data, "flags").unwrap_or(0),
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ForumSort {
    /// Most recent activity first.
    #[default]
    Latest,
    /// Most messages first.
    Active,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ForumFilter {
    pub query: String,
    pub tag: Option<Id>,
    pub sort: ForumSort,
}

impl ForumFilter {
    /// Text for an empty result.
    pub fn empty_message(&self) -> &'static str {
        if !self.query.trim().is_empty() {
            "No posts match your search."
        } else if self.tag.is_some() {
            "No posts use this tag."
        } else {
            "No posts yet. Start the first one."
        }
    }
}

/// What the caller knows about a post beyond the directory.
#[derive(Clone, Copy, Debug, Default)]
pub struct PostContext<'a> {
    pub author: &'a str,
    /// Text of the preview line.
    pub preview: &'a str,
    /// Messages loaded locally, 0 when none.
    pub loaded_messages: usize,
}

/// Posts matching the tag filter and search (title, author, tag name, preview),
/// in the chosen order. Ties keep the input order.
pub fn forum_posts<'a>(
    posts: &'a [Channel],
    forum: Option<&ForumInfo>,
    filter: &ForumFilter,
    context: impl Fn(&Channel) -> PostContext<'a>,
) -> Vec<&'a Channel> {
    let query = filter.query.trim().to_lowercase();
    let matches = |post: &Channel| {
        let applied = post.thread.as_ref().map_or(&[][..], |t| &t.applied_tags);
        if filter
            .tag
            .as_ref()
            .is_some_and(|tag| !applied.contains(tag))
        {
            return false;
        }
        if query.is_empty() {
            return true;
        }
        let context = context(post);
        contains_ignore_case(&post.name, &query)
            || contains_ignore_case(context.author, &query)
            || forum.is_some_and(|forum| {
                applied.iter().any(|id| {
                    forum
                        .tags
                        .iter()
                        .find(|t| &t.id == id)
                        .is_some_and(|t| contains_ignore_case(&t.name, &query))
                })
            })
            || contains_ignore_case(context.preview, &query)
    };
    let mut result: Vec<&Channel> = posts.iter().filter(|p| matches(p)).collect();
    let size = |post: &Channel| {
        let counted = post.thread.as_ref().map_or(0, |t| t.message_count as usize);
        counted.max(context(post).loaded_messages)
    };
    result.sort_by(|a, b| {
        let by_size = match filter.sort {
            ForumSort::Latest => std::cmp::Ordering::Equal,
            ForumSort::Active => size(b).cmp(&size(a)),
        };
        by_size.then_with(|| last_activity(b).cmp(&last_activity(a)))
    });
    result
}

/// Replies shown on a post card; the starter message is not a reply.
pub fn reply_count(thread: &ThreadInfo, loaded_messages: usize) -> usize {
    (thread.message_count as usize).max(loaded_messages.saturating_sub(1))
}

pub fn reply_label(replies: usize) -> String {
    if replies == 1 {
        "1 reply".into()
    } else {
        format!("{replies} replies")
    }
}
