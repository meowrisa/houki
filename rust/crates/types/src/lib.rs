//! Data shared by every Houki crate. Plain values only: no I/O, no async, no UI.
//!
//! Keep types plain and free of UI or network dependencies.

pub mod activity;
pub mod diag;
pub mod json;
pub mod media;

use chrono::{DateTime, TimeZone, Utc};
use serde::{Deserialize, Serialize};
use std::cmp::Ordering;
use std::sync::Arc;

/// Cheap-to-clone text. Converts to a GPUI `SharedString` without copying.
pub type Text = Arc<str>;
/// A Discord snowflake at network boundaries, or a synthetic id (`demo`, `studio/lounge`) offline.
/// Never require digits outside `aaacord-net`.
pub type Id = Arc<str>;

pub const FRIENDS_ID: &str = "@friends";
pub const NOTIFICATIONS_ID: &str = "@notifications";
/// Self id of the local demo account.
pub const DEMO_ID: &str = "demo";

/// Highest output and per-person playback volume, in percent. 316 is +10 dB.
pub const MAX_VOLUME: i32 = 316;

const DISCORD_EPOCH_MS: i64 = 1_420_070_400_000;

/// Snowflake order: shorter ids are older, equal lengths compare as text.
pub fn compare_ids(a: &str, b: &str) -> Ordering {
    a.len().cmp(&b.len()).then_with(|| a.cmp(b))
}

pub fn is_snowflake(id: &str) -> bool {
    (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit())
}

pub fn snowflake_time(id: &str) -> Option<DateTime<Utc>> {
    if !is_snowflake(id) {
        return None;
    }
    let ms = (id.parse::<u64>().ok()? >> 22) as i64;
    Utc.timestamp_millis_opt(ms.checked_add(DISCORD_EPOCH_MS)?)
        .single()
}

/// One gateway dispatch, delivered in socket order. `RECONNECTING` is synthetic.
#[derive(Clone, Debug)]
pub struct GatewayEvent {
    pub kind: Text,
    pub data: Arc<serde_json::Value>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Post {
    pub id: Id,
    pub user_id: Id,
    pub author: Text,
    pub nickname: Option<Text>,
    pub handle: Text,
    /// Avatar hash, not a URL.
    pub avatar: Option<Text>,
    pub text: Text,
    pub at: DateTime<Utc>,
    pub edited: bool,
    pub pinned: bool,
    /// Kept visible by the message logger.
    pub deleted: bool,
    pub synthetic: bool,
    pub bot: bool,
    pub kind: i32,
    pub flags: u64,
    pub nonce: Option<Text>,
    pub reply_to: Option<Id>,
    /// Rendered preview of the replied-to message.
    pub quote: Option<Text>,
    pub thread_id: Option<Id>,
    pub application_id: Option<Id>,
    pub interaction_name: Text,
    pub interaction_user: Text,
    pub mentioned_everyone: bool,
    /// User id to display name.
    pub mentions: Vec<(Id, Text)>,
    pub role_mentions: Vec<Id>,
    pub attachments: Vec<Attachment>,
    pub embeds: Vec<Embed>,
    pub components: Vec<Component>,
    pub stickers: Vec<Sticker>,
    pub reactions: Vec<Reaction>,
    /// Earlier versions, oldest first.
    pub history: Vec<Text>,
    /// An invitation to a game or to listen along.
    pub invite: Option<activity::ActivityInvite>,
    /// The demo's bundled pixel-art picture.
    pub landscape: bool,
}

impl Post {
    pub const FLAG_COMPONENTS_V2: u64 = 1 << 15;
    pub const FLAG_SILENT: u64 = 1 << 12;

    pub fn new(
        id: impl Into<Id>,
        user_id: impl Into<Id>,
        author: impl Into<Text>,
        text: impl Into<Text>,
        at: DateTime<Utc>,
    ) -> Self {
        Self {
            id: id.into(),
            user_id: user_id.into(),
            author: author.into(),
            text: text.into(),
            at,
            nickname: None,
            handle: "".into(),
            avatar: None,
            edited: false,
            pinned: false,
            deleted: false,
            synthetic: false,
            bot: false,
            kind: 0,
            flags: 0,
            nonce: None,
            reply_to: None,
            quote: None,
            thread_id: None,
            application_id: None,
            interaction_name: "".into(),
            interaction_user: "".into(),
            mentioned_everyone: false,
            mentions: vec![],
            role_mentions: vec![],
            attachments: vec![],
            embeds: vec![],
            components: vec![],
            stickers: vec![],
            reactions: vec![],
            history: vec![],
            invite: None,
            landscape: false,
        }
    }
    pub fn components_v2(&self) -> bool {
        self.flags & Self::FLAG_COMPONENTS_V2 != 0
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Attachment {
    pub id: Id,
    pub name: Text,
    pub description: Text,
    pub url: Text,
    pub proxy_url: Text,
    pub content_type: Text,
    pub size: u64,
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    /// Base64 waveform of a voice memo.
    pub waveform: Text,
}

impl Attachment {
    pub fn is_spoiler(&self) -> bool {
        self.name
            .get(..8)
            .is_some_and(|p| p.eq_ignore_ascii_case("SPOILER_"))
    }
    pub fn is_image(&self) -> bool {
        matches!(
            &*self.content_type,
            "image/png" | "image/apng" | "image/gif" | "image/jpeg" | "image/webp"
        )
    }
    pub fn is_video(&self) -> bool {
        let name = self.name.to_ascii_lowercase();
        self.content_type.starts_with("video/")
            || [".mp4", ".webm", ".mov", ".m4v"]
                .iter()
                .any(|e| name.ends_with(e))
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Media {
    pub id: Text,
    pub url: Text,
    pub proxy_url: Text,
    pub content_type: Text,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Embed {
    pub kind: Text,
    pub title: Text,
    pub body: Text,
    pub url: Text,
    pub color: Option<u32>,
    pub timestamp: Option<DateTime<Utc>>,
    pub provider: Text,
    pub provider_url: Text,
    pub author: Text,
    pub author_url: Text,
    pub author_icon: Option<Media>,
    pub footer: Text,
    pub footer_icon: Option<Media>,
    pub image: Option<Media>,
    pub thumbnail: Option<Media>,
    pub video: Option<Media>,
    pub fields: Vec<EmbedField>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct EmbedField {
    pub name: Text,
    pub value: Text,
    pub inline: bool,
}

/// One Discord component; `kind` is Discord's numeric component type. Depth and count are
/// bounded by the parser.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Component {
    pub kind: i32,
    pub style: i32,
    pub color: Option<u32>,
    pub min: u32,
    pub max: u32,
    pub spacing: i32,
    pub min_length: u32,
    pub max_length: u32,
    pub disabled: bool,
    pub spoiler: bool,
    pub divider: bool,
    pub required: bool,
    pub text: Text,
    pub custom_id: Text,
    pub url: Text,
    /// Unicode, or a `<:name:id>` token.
    pub emoji: Text,
    pub placeholder: Text,
    pub value: Text,
    pub description: Text,
    pub media: Option<Media>,
    pub children: Vec<Component>,
    pub accessory: Option<Box<Component>>,
    pub options: Vec<ComponentOption>,
    pub defaults: Vec<Id>,
    pub channel_types: Vec<i32>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ComponentOption {
    pub label: Text,
    pub value: Text,
    pub description: Text,
    pub emoji: Text,
    pub selected: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Reaction {
    /// Unicode emoji, or the custom emoji's name.
    pub name: Text,
    pub id: Option<Id>,
    pub animated: bool,
    pub count: u32,
    pub mine: bool,
}

impl Reaction {
    /// Path segment for the reaction endpoints, before percent-encoding.
    pub fn api_name(&self) -> String {
        self.id
            .as_ref()
            .map_or_else(|| self.name.to_string(), |id| format!("{}:{id}", self.name))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Sticker {
    pub id: Id,
    pub name: Text,
    pub pack: Text,
    pub pack_id: Id,
    pub tags: Vec<Text>,
    /// 1 PNG, 2 APNG, 3 Lottie, 4 GIF.
    pub format: i32,
    /// Set only for the user's own local stickers.
    pub local_path: Text,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CustomEmoji {
    pub name: Text,
    pub id: Id,
    pub animated: bool,
}

/// What the signed-in user may do in a room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Access {
    pub history: bool,
    pub send: bool,
    pub attach: bool,
    pub memo: bool,
    pub react: bool,
    pub pin: bool,
    pub mention_everyone: bool,
    pub join: bool,
    pub speak: bool,
    pub stream: bool,
}

impl Access {
    pub const NONE: Self = Self {
        history: false,
        send: false,
        attach: false,
        memo: false,
        react: false,
        pin: false,
        mention_everyone: false,
        join: false,
        speak: false,
        stream: false,
    };
    pub const DEFAULT: Self = Self {
        history: true,
        send: true,
        attach: true,
        memo: true,
        react: true,
        pin: false,
        mention_everyone: false,
        join: true,
        speak: true,
        stream: false,
    };
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RoomKind {
    #[default]
    Text,
    Announcement,
    Voice,
    Stage,
    Forum,
    MediaForum,
    Thread,
    Dm,
    GroupDm,
    /// Friends and Notifications: tabs with no channel behind them.
    Page,
}

impl RoomKind {
    pub fn is_voice(self) -> bool {
        matches!(self, Self::Voice | Self::Stage)
    }
    pub fn is_forum(self) -> bool {
        matches!(self, Self::Forum | Self::MediaForum)
    }
    pub fn is_dm(self) -> bool {
        matches!(self, Self::Dm | Self::GroupDm)
    }
}

/// A channel as described by Discord. Mutable per-room UI state lives in `aaacord-state`.
#[derive(Clone, Debug, PartialEq)]
pub struct Channel {
    pub id: Id,
    pub name: Text,
    pub topic: Text,
    pub kind: RoomKind,
    pub guild_id: Option<Id>,
    /// Parent channel of a thread.
    pub parent_id: Option<Id>,
    pub category_id: Option<Id>,
    pub category: Option<Text>,
    pub last_id: Option<Id>,
    pub access: Access,
    pub recipients: Vec<Member>,
    pub thread: Option<ThreadInfo>,
    pub forum: Option<ForumInfo>,
}

impl Channel {
    pub fn new(id: impl Into<Id>, name: impl Into<Text>, kind: RoomKind) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            topic: "".into(),
            kind,
            guild_id: None,
            parent_id: None,
            category_id: None,
            category: None,
            last_id: None,
            access: Access::DEFAULT,
            recipients: vec![],
            thread: None,
            forum: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForumTag {
    pub id: Id,
    pub name: Text,
    pub emoji_id: Option<Id>,
    pub emoji_name: Text,
    pub moderated: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ForumInfo {
    pub tags: Vec<ForumTag>,
    pub default_sort: i32,
    pub default_layout: i32,
    pub can_post: bool,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct ThreadInfo {
    pub owner_id: Id,
    pub archived: bool,
    pub locked: bool,
    pub joined: bool,
    pub private: bool,
    /// Made from an announcement channel post (Discord type 10).
    pub announcement: bool,
    pub auto_archive_minutes: u32,
    pub archived_at: Option<DateTime<Utc>>,
    pub message_count: u32,
    pub member_count: u32,
    pub applied_tags: Vec<Id>,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Member {
    pub id: Id,
    pub name: Text,
    pub handle: Text,
    pub nick: Text,
    pub avatar: Text,
    /// Per-guild avatar hash.
    pub guild_avatar: Text,
    pub roles: Vec<Id>,
    pub bot: bool,
}

impl Member {
    pub fn display(&self) -> &Text {
        if self.nick.is_empty() {
            &self.name
        } else {
            &self.nick
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Role {
    pub id: Id,
    pub name: Text,
    pub position: i32,
    /// 0 means no color.
    pub color: u32,
    pub hoist: bool,
    pub mentionable: bool,
    pub icon: Text,
    pub unicode_emoji: Text,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct VoiceMember {
    pub id: Id,
    pub name: Text,
    pub avatar: Option<Text>,
    pub guild_id: Option<Id>,
    pub guild_avatar: Option<Text>,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum UserStatus {
    #[default]
    Online,
    Idle,
    DoNotDisturb,
    Invisible,
}

impl UserStatus {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Online => "online",
            Self::Idle => "idle",
            Self::DoNotDisturb => "dnd",
            Self::Invisible => "invisible",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct User {
    pub id: Id,
    pub name: Text,
    pub handle: Text,
    pub avatar: Text,
    pub banner: Text,
    pub bio: Text,
    pub pronouns: Text,
    pub accent: Option<u32>,
    pub bot: bool,
    pub flags: u64,
    /// Server tag shown beside the name, when its guild identity is enabled.
    pub tag: Text,
    pub tag_guild_id: Id,
    pub tag_badge: Text,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RelationshipKind {
    Friend,
    Blocked,
    Incoming,
    Outgoing,
    Other(i32),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Relationship {
    pub user: User,
    pub kind: RelationshipKind,
    pub nickname: Text,
    pub note: Text,
    pub spam: bool,
    pub stranger: bool,
    pub since: Option<DateTime<Utc>>,
}

/// One bounded page request against a guild's member list (gateway op 37).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MemberSubscription {
    pub guild: Id,
    pub channel: Id,
    pub thread: bool,
    pub first_page: u32,
    pub last_page: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn ids_order_like_snowflakes() {
        assert_eq!(compare_ids("9", "10"), Ordering::Less);
        assert_eq!(compare_ids("11", "10"), Ordering::Greater);
        assert_eq!(compare_ids("studio", "studio"), Ordering::Equal);
    }
    #[test]
    fn snowflake_times() {
        assert_eq!(
            snowflake_time("175928847299117063")
                .unwrap()
                .timestamp_millis(),
            1_462_015_105_796
        );
        assert!(snowflake_time("studio/lounge").is_none());
    }
    #[test]
    fn spoiler_prefix_is_safe_on_short_and_multibyte_names() {
        let named = |n: &str| {
            Attachment {
                name: n.into(),
                ..Default::default()
            }
            .is_spoiler()
        };
        assert!(named("spoiler_cat.png"));
        assert!(!named("a.png"));
        assert!(!named("画像ファイル.png"));
    }
}
