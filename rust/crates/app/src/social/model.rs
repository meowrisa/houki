//! Plain view-model structs, sorting, filtering and validation for the social views.
//! No network, no I/O, no timers.

use crate::media::Source;
use aaacord_directory::{
    presence::{Activity, Platform, Status},
    relationships,
};
use aaacord_types::{Id, Relationship, RelationshipKind, Text, User, UserStatus};
use chrono::{DateTime, Local, Utc};
use gpui::SharedString;
use std::collections::HashSet;

/// Maximum username length in the Add Friend input.
pub const MAX_FRIEND_USERNAME: usize = 64;
/// Maximum custom status text length (Discord client limit).
pub const MAX_CUSTOM_STATUS: usize = 128;
/// Maximum cached notifications shown in the panel.
pub const MAX_NOTIFICATIONS: usize = 250;
/// Maximum activities rendered on a profile card.
pub const MAX_ACTIVITIES: usize = 4;
/// Maximum badges rendered inline before collapsing to `+N`.
pub const MAX_BADGES: usize = 6;
/// Maximum role chips rendered on a profile card.
pub const MAX_ROLES: usize = 12;

/// Tabs in the Friends page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FriendsTab {
    #[default]
    Online,
    All,
    Pending,
    Blocked,
    AddFriend,
}

impl FriendsTab {
    pub const ALL: [FriendsTab; 5] = [
        FriendsTab::Online,
        FriendsTab::All,
        FriendsTab::Pending,
        FriendsTab::Blocked,
        FriendsTab::AddFriend,
    ];

    pub fn label(self) -> &'static str {
        match self {
            FriendsTab::Online => "Online",
            FriendsTab::All => "All",
            FriendsTab::Pending => "Pending",
            FriendsTab::Blocked => "Blocked",
            FriendsTab::AddFriend => "Add Friend",
        }
    }
}

/// One row of data for the Friends page.
#[derive(Clone, Debug, PartialEq)]
pub struct FriendEntry {
    pub id: Id,
    pub relationship_id: Id,
    pub name: Text,
    pub handle: Text,
    pub kind: RelationshipKind,
    pub status: Status,
    pub activity: Text,
    pub note: Text,
    pub face: Option<SharedString>,
}

impl FriendEntry {
    pub fn from_relationship(
        rel: &Relationship,
        status: Status,
        activity: impl Into<Text>,
    ) -> Self {
        let name = relationships::name(rel).clone();
        Self {
            id: rel.user.id.clone(),
            relationship_id: rel.user.id.clone(),
            name,
            handle: rel.user.handle.clone(),
            kind: rel.kind,
            status,
            activity: if status.is_online() {
                activity.into()
            } else {
                "".into()
            },
            note: rel.note.clone(),
            face: crate::face::account(&rel.user.id, &rel.user.avatar),
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return true;
        }
        let q = q.to_lowercase();
        self.name.to_lowercase().contains(&q)
            || self.handle.to_lowercase().contains(&q)
            || self.activity.to_lowercase().contains(&q)
            || self.note.to_lowercase().contains(&q)
    }
}

/// Complete view model for the Friends view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct FriendsModel {
    pub signed_in: bool,
    pub busy: bool,
    pub entries: Vec<FriendEntry>,
    pub notice: Option<SharedString>,
    pub notice_error: bool,
}

impl FriendsModel {
    pub fn pending_count(&self) -> usize {
        self.entries
            .iter()
            .filter(|e| e.kind == RelationshipKind::Incoming)
            .count()
    }

    pub fn online(&self, query: &str) -> Vec<&FriendEntry> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .filter(|e| {
                e.kind == RelationshipKind::Friend && e.status.is_online() && e.matches_query(query)
            })
            .collect();
        sort_by_status_then_name(&mut out);
        out
    }

    pub fn all_friends(&self, query: &str) -> Vec<&FriendEntry> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .filter(|e| e.kind == RelationshipKind::Friend && e.matches_query(query))
            .collect();
        sort_by_status_then_name(&mut out);
        out
    }

    pub fn incoming(&self, query: &str) -> Vec<&FriendEntry> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .filter(|e| e.kind == RelationshipKind::Incoming && e.matches_query(query))
            .collect();
        out.sort_by_key(|a| a.name.to_lowercase());
        out
    }

    pub fn outgoing(&self, query: &str) -> Vec<&FriendEntry> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .filter(|e| e.kind == RelationshipKind::Outgoing && e.matches_query(query))
            .collect();
        out.sort_by_key(|a| a.name.to_lowercase());
        out
    }

    pub fn blocked(&self, query: &str) -> Vec<&FriendEntry> {
        let mut out: Vec<_> = self
            .entries
            .iter()
            .filter(|e| e.kind == RelationshipKind::Blocked && e.matches_query(query))
            .collect();
        out.sort_by_key(|a| a.name.to_lowercase());
        out
    }
}

fn sort_by_status_then_name(items: &mut [&FriendEntry]) {
    items.sort_by(|a, b| {
        a.status
            .rank()
            .cmp(&b.status.rank())
            .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
}

/// Validates and trims a plain Discord username.
/// Does not split on `#` because Discord usernames are plain handles.
pub fn validate_friend_username(raw: &str) -> Result<String, &'static str> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("Enter a Discord username.");
    }
    if trimmed.chars().count() > MAX_FRIEND_USERNAME {
        return Err("Username is too long.");
    }
    if trimmed.chars().any(char::is_control) {
        return Err("Enter a valid Discord username.");
    }
    Ok(trimmed.to_string())
}

/// Tabs in the Notifications panel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum NotificationsTab {
    /// Unread direct messages, and mentions of and replies to the user.
    #[default]
    ForYou,
    /// `@everyone`, `@here` and role mentions.
    Broad,
    /// Recent direct messages and mentions received while connected.
    Activity,
    Bookmarks,
    Settings,
}

impl NotificationsTab {
    pub const ALL: [NotificationsTab; 5] = [
        NotificationsTab::ForYou,
        NotificationsTab::Broad,
        NotificationsTab::Activity,
        NotificationsTab::Bookmarks,
        NotificationsTab::Settings,
    ];

    pub fn label(self) -> &'static str {
        match self {
            NotificationsTab::ForYou => "For You",
            NotificationsTab::Broad => "Mentions",
            NotificationsTab::Activity => "Activity",
            NotificationsTab::Bookmarks => "Bookmarks",
            NotificationsTab::Settings => "Settings",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationKind {
    /// A conversation with unread messages.
    Direct,
    Mention,
    Reply,
    Role,
    /// `@everyone` or `@here`.
    Everyone,
    Activity,
    Bookmark,
}

impl NotificationKind {
    pub fn label(self) -> &'static str {
        match self {
            NotificationKind::Direct => "Direct message",
            NotificationKind::Mention => "Mention",
            NotificationKind::Reply => "Reply",
            NotificationKind::Role => "Role mention",
            NotificationKind::Everyone => "@everyone",
            NotificationKind::Activity => "Activity",
            NotificationKind::Bookmark => "Bookmark",
        }
    }

    pub fn is_highlighted(self) -> bool {
        matches!(self, NotificationKind::Mention | NotificationKind::Reply)
    }
}

/// One row in any of the lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationEntry {
    pub room: Id,
    /// The server it came from; empty for direct messages and where it is not known.
    pub guild: Id,
    pub message: Id,
    pub group: Text,
    pub room_label: Text,
    pub author: Text,
    pub text: Text,
    pub at: Option<DateTime<Utc>>,
    pub kind: NotificationKind,
    /// False if the channel is not currently loaded (still shown as "Unloaded channel").
    pub loaded: bool,
    /// The author's picture.
    pub face: Option<SharedString>,
}

impl NotificationEntry {
    pub fn title(&self) -> String {
        let location = if self.loaded {
            if self.group.is_empty() {
                self.room_label.to_string()
            } else {
                format!("{}   /   {}", self.group, self.room_label)
            }
        } else {
            "Unloaded channel".to_string()
        };
        if self.author.is_empty() {
            location
        } else {
            format!("{location}   ·   {}", self.author)
        }
    }

    /// Spoiler-safe preview text for a notification.
    pub fn preview(&self) -> String {
        if !self.loaded && self.text.is_empty() {
            return format!("Message {}   ·   Jump to load", self.message);
        }
        if self.text.contains("||") {
            return "Contains a spoiler   ·   Jump to reveal in chat".to_string();
        }
        if self.text.is_empty() {
            return format!("Message {}", self.message);
        }
        self.text.to_string()
    }

    pub fn timestamp(&self) -> String {
        match self.at {
            Some(at) => at
                .with_timezone(&Local)
                .format("%-m/%-d/%Y %-I:%M %p")
                .to_string(),
            None => String::new(),
        }
    }

    pub fn matches_query(&self, query: &str) -> bool {
        let q = query.trim();
        if q.is_empty() {
            return true;
        }
        let q = q.to_lowercase();
        let preview = self.preview().to_lowercase();
        self.group.to_lowercase().contains(&q)
            || self.room_label.to_lowercase().contains(&q)
            || self.author.to_lowercase().contains(&q)
            || preview.contains(&q)
            || self.kind.label().to_lowercase().contains(&q)
    }
}

/// View model for notification delivery toggles in the Settings tab.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationPrefs {
    pub server_messages: bool,
    pub direct_messages: bool,
    pub everyone: bool,
    pub roles: bool,
    pub mentions: bool,
    pub notify_when_focused: bool,
    pub tray_notify: bool,
    pub sound: bool,
    pub popup: bool,
    pub flash: bool,
    pub silence_all: bool,
    pub show_preview: bool,
    /// Servers that are no favorite raise no alert.
    pub favorites_only: bool,
}

impl Default for NotificationPrefs {
    fn default() -> Self {
        Self {
            server_messages: false,
            direct_messages: true,
            everyone: true,
            roles: false,
            mentions: true,
            notify_when_focused: false,
            tray_notify: true,
            sound: true,
            popup: false,
            flash: true,
            silence_all: false,
            show_preview: true,
            favorites_only: false,
        }
    }
}

/// Complete view model for the Notifications / Activity & Bookmarks panel.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct NotificationsModel {
    pub signed_in: bool,
    pub busy: bool,
    pub for_you: Vec<NotificationEntry>,
    pub broad: Vec<NotificationEntry>,
    pub activity: Vec<NotificationEntry>,
    pub bookmarks: Vec<NotificationEntry>,
    pub notice: Option<SharedString>,
    pub notice_error: bool,
    pub prefs: NotificationPrefs,
    /// Leave out servers that are no favorite. Direct messages stay.
    pub favorites_only: bool,
    pub favorite_servers: HashSet<Id>,
}

impl NotificationsModel {
    pub fn list(&self, tab: NotificationsTab, query: &str) -> Vec<&NotificationEntry> {
        let source = match tab {
            NotificationsTab::ForYou => &self.for_you,
            NotificationsTab::Broad => &self.broad,
            NotificationsTab::Activity => &self.activity,
            NotificationsTab::Bookmarks => &self.bookmarks,
            _ => return Vec::new(),
        };
        source
            .iter()
            .filter(|item| {
                !self.favorites_only
                    || item.guild.is_empty()
                    || self.favorite_servers.contains(&item.guild)
            })
            .take(MAX_NOTIFICATIONS)
            .filter(|item| item.matches_query(query))
            .collect()
    }
}

/// A profile badge displayed beside the username and server tag.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileBadge {
    pub id: Text,
    pub description: Text,
    /// Optional color hex for flag-derived badges (e.g., `"#966BE8"`).
    pub color: Option<u32>,
    /// Optional symbol glyph (Segoe Fluent Icons) for flag-derived badges.
    pub glyph: Option<&'static str>,
    /// Discord's own artwork, for badges it named.
    pub icon: Option<Source>,
}

/// A server role chip displayed on the profile popout.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileRole {
    pub id: Id,
    pub name: Text,
    pub color: Option<u32>,
    pub position: i32,
    pub unicode_emoji: Text,
}

/// A mutual server entry.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MutualServer {
    pub id: Id,
    pub name: Text,
}

/// View model for the compact bottom-left self profile popover.
#[derive(Clone, Debug, PartialEq)]
pub struct SelfProfileModel {
    pub id: Id,
    pub display_name: Text,
    pub handle: Text,
    pub tag: Text,
    pub tag_badge: Option<Source>,
    pub badges: Vec<ProfileBadge>,
    pub pronouns: Text,
    pub bio: Text,
    pub flags: u64,
    pub accent: Option<u32>,
    pub face: Option<SharedString>,
    pub availability: UserStatus,
    pub custom_emoji: Text,
    pub custom_text: Text,
    pub platforms: Vec<Platform>,
    pub activities: Vec<Activity>,
    /// Name of the person whose music this account is following, if any.
    pub listening_with: Option<Text>,
    /// Whether remote activity artwork may be fetched.
    pub allow_images: bool,
    pub use_demo_banner: bool,
    pub now_ms: i64,
}

impl SelfProfileModel {
    pub fn custom_display(&self) -> String {
        let emoji = self.custom_emoji.trim();
        let text = self.custom_text.trim();
        match (emoji.is_empty(), text.is_empty()) {
            (true, true) => String::new(),
            (false, true) => emoji.to_string(),
            (true, false) => text.to_string(),
            (false, false) => format!("{emoji}  {text}"),
        }
    }

    pub fn presence_status(&self) -> Status {
        user_status_to_presence(self.availability)
    }
}

/// Converts saved availability choice to display `Status`.
pub fn user_status_to_presence(status: UserStatus) -> Status {
    match status {
        UserStatus::Online => Status::Online,
        UserStatus::Idle => Status::Idle,
        UserStatus::DoNotDisturb => Status::DoNotDisturb,
        UserStatus::Invisible => Status::Invisible,
    }
}

/// Human-readable label for each availability choice.
pub fn availability_label(status: UserStatus) -> &'static str {
    match status {
        UserStatus::Online => "Online",
        UserStatus::Idle => "Idle",
        UserStatus::DoNotDisturb => "Do not disturb",
        UserStatus::Invisible => "Invisible",
    }
}

/// All selectable availability choices in order.
pub const AVAILABILITY_CHOICES: [UserStatus; 4] = [
    UserStatus::Online,
    UserStatus::Idle,
    UserStatus::DoNotDisturb,
    UserStatus::Invisible,
];

/// Validates custom status emoji and text inputs.
pub fn normalize_custom_status(emoji: &str, text: &str) -> Result<(String, String), &'static str> {
    let emoji = emoji.trim();
    let text = text.trim();
    if text.chars().count() > MAX_CUSTOM_STATUS {
        return Err("Custom status is too long.");
    }
    if emoji.chars().count() > 32 {
        return Err("Invalid emoji.");
    }
    if text.chars().any(char::is_control) || emoji.chars().any(char::is_control) {
        return Err("Status cannot contain control characters.");
    }
    Ok((emoji.to_string(), text.to_string()))
}

/// View model for the other-user profile popout.
#[derive(Clone, Debug, PartialEq)]
pub struct ProfileModel {
    pub user: User,
    pub guild_nick: Text,
    pub status: Status,
    pub custom_status: Text,
    pub platforms: Vec<Platform>,
    pub badges: Vec<ProfileBadge>,
    pub mutual_servers: Vec<MutualServer>,
    pub mutual_friends: Vec<Text>,
    pub mutual_friends_count: usize,
    pub roles: Vec<ProfileRole>,
    pub activities: Vec<Activity>,
    /// Party ids the current account is already in.
    pub own_party_ids: Vec<Text>,
    /// User id whose music the current account is currently following.
    pub listening_to: Option<Id>,
    /// Whether remote activity artwork may be fetched.
    pub allow_images: bool,
    pub can_message: bool,
    pub use_demo_banner: bool,
    pub now_ms: i64,
}

impl ProfileModel {
    pub fn display_name(&self) -> &str {
        if !self.user.name.is_empty() {
            &self.user.name
        } else if !self.user.handle.is_empty() {
            &self.user.handle
        } else {
            &self.user.id
        }
    }

    pub fn friend_count(&self) -> usize {
        self.mutual_friends_count.max(self.mutual_friends.len())
    }

    pub fn mutual_servers_label(&self) -> Option<String> {
        let count = self.mutual_servers.len();
        if count == 0 {
            return None;
        }
        Some(if count == 1 {
            "1 mutual server".to_string()
        } else {
            format!("{count} mutual servers")
        })
    }

    pub fn mutual_friends_label(&self) -> Option<String> {
        let count = self.friend_count();
        if count == 0 {
            return None;
        }
        Some(if count == 1 {
            "1 mutual friend".to_string()
        } else {
            format!("{count} mutual friends")
        })
    }

    /// Roles sorted by descending position then case-insensitive name, capped at `MAX_ROLES`.
    pub fn sorted_roles(&self) -> Vec<&ProfileRole> {
        let mut sorted: Vec<_> = self
            .roles
            .iter()
            .filter(|r| !r.name.is_empty() && r.name.as_ref() != "@everyone")
            .collect();
        sorted.sort_by(|a, b| {
            b.position
                .cmp(&a.position)
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        sorted.truncate(MAX_ROLES);
        sorted
    }
}

/// Validates inline quick-message text before emitting.
pub fn validate_quick_message(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    Some(trimmed.to_string())
}

/// Formats seconds as `M:SS` or `H:MM:SS`, clamping non-positive values.
pub fn clock(seconds: i64) -> String {
    if seconds <= 0 {
        return "0:00".to_string();
    }
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let secs = seconds % 60;
    if hours > 0 {
        format!("{hours}:{minutes:02}:{secs:02}")
    } else {
        format!("{minutes}:{secs:02}")
    }
}

/// Converts millisecond duration to formatted clock string.
pub fn activity_time(ms: i64) -> String {
    clock(if ms <= 0 { 0 } else { ms / 1000 })
}

/// Progress bar and labels for an activity.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityTiming {
    pub progress: f32,
    pub elapsed: String,
    pub total: String,
}

pub fn activity_timing(
    start: Option<i64>,
    end: Option<i64>,
    now_ms: i64,
) -> Option<ActivityTiming> {
    let started = start.filter(|&s| s > 0)?;
    let elapsed_ms = now_ms.saturating_sub(started).max(0);
    if let Some(ended) = end.filter(|&e| e > started) {
        let duration = ended.saturating_sub(started);
        if duration > 0 {
            let clamped = elapsed_ms.min(duration);
            let progress = (clamped as f64 / duration as f64).clamp(0.0, 1.0) as f32;
            return Some(ActivityTiming {
                progress,
                elapsed: activity_time(clamped),
                total: activity_time(duration),
            });
        }
    }
    Some(ActivityTiming {
        progress: 0.0,
        elapsed: activity_time(elapsed_ms),
        total: String::new(),
    })
}

/// Activity header text.
pub fn activity_header(activity: &Activity) -> String {
    let verb = activity.verb();
    let title = activity.title();
    if !activity.name.is_empty() && activity.name != *title {
        format!("{verb} {}", activity.name)
    } else {
        verb.to_string()
    }
}

/// Activity state line with optional party size appended (`In a match (2 of 4)`).
pub fn activity_state_line(activity: &Activity) -> String {
    match activity.party_size.filter(|&(_, max)| max > 0) {
        Some((cur, max)) if !activity.state.is_empty() => {
            format!("{} ({cur} of {max})", activity.state)
        }
        Some((cur, max)) => format!("{cur} of {max}"),
        None => activity.state.to_string(),
    }
}

/// Converts a locally shared [`aaacord_types::activity::OwnActivity`] for display in `activity_card`.
pub fn activity_from_own(own: &aaacord_types::activity::OwnActivity) -> Activity {
    Activity {
        kind: own.kind,
        name: if own.name.is_empty() && own.is_spotify() {
            "Spotify".into()
        } else {
            own.name.clone()
        },
        details: own.details.clone(),
        state: own.state.clone(),
        large_image: own.large_image.clone(),
        small_image: own.small_image.clone(),
        large_text: own.large_text.clone(),
        small_text: own.small_text.clone(),
        start: own.start,
        end: own.end,
        application_id: own.app_id.clone().unwrap_or_else(|| "".into()),
        party_id: own.party_id.clone(),
        party_size: own.party_size,
        sync_id: own.sync_id.clone(),
        ..Activity::default()
    }
}

/// Offline public-flag badges.
pub fn flag_badges(flags: u64) -> Vec<ProfileBadge> {
    const TABLE: [(u32, &str, &str, u32); 10] = [
        (0, "\u{e713}", "Discord staff", 0x7494EF),
        (1, "\u{e71b}", "Partner", 0x9588EF),
        (2, "\u{e735}", "HypeSquad Events", 0xF1A83B),
        (3, "\u{ebe8}", "Bug Hunter", 0x4CBC87),
        (6, "\u{e945}", "House Bravery", 0x966BE8),
        (7, "\u{e945}", "House Brilliance", 0xEF7664),
        (8, "\u{e945}", "House Balance", 0x33BEB1),
        (9, "\u{eb51}", "Early Supporter", 0xE377A8),
        (14, "\u{ebe8}", "Bug Hunter Level 2", 0xF1A83B),
        (17, "\u{e943}", "Early Verified Bot Developer", 0x7494EF),
    ];
    TABLE
        .iter()
        .filter(|(bit, _, _, _)| flags & (1u64 << bit) != 0)
        .map(|(bit, glyph, name, color)| ProfileBadge {
            id: format!("flag-{bit}").into(),
            description: (*name).into(),
            color: Some(*color),
            glyph: Some(*glyph),
            icon: None,
        })
        .collect()
}

/// Offline demo data for the friends, notifications, and profile views.
pub mod demo {
    use super::*;
    use chrono::TimeZone;

    fn make_friend(
        id: &str,
        name: &str,
        kind: RelationshipKind,
        status: Status,
        activity: &str,
        note: &str,
    ) -> FriendEntry {
        FriendEntry {
            id: id.into(),
            relationship_id: id.into(),
            name: name.into(),
            handle: name.to_lowercase().into(),
            kind,
            status,
            activity: activity.into(),
            note: note.into(),
            face: None,
        }
    }

    pub fn friends() -> FriendsModel {
        FriendsModel {
            signed_in: true,
            busy: false,
            entries: vec![
                make_friend(
                    "mika",
                    "Mika",
                    RelationshipKind::Friend,
                    Status::DoNotDisturb,
                    "🎨 Playing Pixel Workshop",
                    "",
                ),
                make_friend(
                    "tess",
                    "Tess",
                    RelationshipKind::Friend,
                    Status::Online,
                    "🐾 Testing shader outlines",
                    "",
                ),
                make_friend(
                    "nico",
                    "nico",
                    RelationshipKind::Friend,
                    Status::Idle,
                    "🎧 Listening to Rain",
                    "",
                ),
                make_friend(
                    "rowan",
                    "Rowan",
                    RelationshipKind::Friend,
                    Status::Online,
                    "☕ Writing release notes",
                    "",
                ),
                make_friend(
                    "casey",
                    "Casey",
                    RelationshipKind::Friend,
                    Status::Offline,
                    "",
                    "",
                ),
                make_friend(
                    "jules",
                    "Jules",
                    RelationshipKind::Incoming,
                    Status::Offline,
                    "",
                    "Hey, it's Jules from the studio! ✨",
                ),
                make_friend(
                    "ari",
                    "Ari",
                    RelationshipKind::Incoming,
                    Status::Offline,
                    "",
                    "",
                ),
                make_friend(
                    "sam",
                    "Sam",
                    RelationshipKind::Outgoing,
                    Status::Offline,
                    "",
                    "",
                ),
                make_friend(
                    "vex",
                    "Vex",
                    RelationshipKind::Blocked,
                    Status::Offline,
                    "",
                    "",
                ),
            ],
            notice: None,
            notice_error: false,
        }
    }

    pub fn notifications() -> NotificationsModel {
        let ts = |hour, min| Utc.with_ymd_and_hms(2026, 12, 23, hour, min, 0).single();
        NotificationsModel {
            signed_in: true,
            busy: false,
            for_you: vec![
                NotificationEntry {
                    room: "dm/nico".into(),
                    guild: "".into(),
                    message: "m1".into(),
                    group: "Direct Messages".into(),
                    room_label: "nico".into(),
                    author: "nico".into(),
                    text: "This is a local conversation. Try sending a message or opening another tab.".into(),
                    at: ts(20, 54),
                    kind: NotificationKind::Direct,
                    loaded: true,
                    face: None,
                },
                NotificationEntry {
                    room: "studio/pixel-art".into(),
                    guild: "studio".into(),
                    message: "m10".into(),
                    group: "Nightshift Studio".into(),
                    room_label: "#pixel-art".into(),
                    author: "Mika".into(),
                    text: "@Local demo check the east platform lighting ✨".into(),
                    at: ts(21, 20),
                    kind: NotificationKind::Mention,
                    loaded: true,
                    face: None,
                },
                NotificationEntry {
                    room: "studio/general".into(),
                    guild: "studio".into(),
                    message: "m11".into(),
                    group: "Nightshift Studio".into(),
                    room_label: "#general".into(),
                    author: "Tess".into(),
                    text: "Replying to your palette note — looks great! 💜".into(),
                    at: ts(21, 8),
                    kind: NotificationKind::Reply,
                    loaded: true,
                    face: None,
                },
            ],
            broad: vec![
                NotificationEntry {
                    room: "systems/graphics".into(),
                    guild: "systems".into(),
                    message: "m3".into(),
                    group: "Systems Club".into(),
                    room_label: "#graphics".into(),
                    author: "nico".into(),
                    text: "@Reviewers the new batcher saves two draw calls. Please take a look.".into(),
                    at: ts(21, 17),
                    kind: NotificationKind::Role,
                    loaded: true,
                    face: None,
                },
                NotificationEntry {
                    room: "studio/general".into(),
                    guild: "studio".into(),
                    message: "m2".into(),
                    group: "Nightshift Studio".into(),
                    room_label: "#general".into(),
                    author: "Rowan".into(),
                    text: "@everyone Playtest starts at eight. Bring headphones! 🎧".into(),
                    at: ts(21, 12),
                    kind: NotificationKind::Everyone,
                    loaded: true,
                    face: None,
                },
            ],
            activity: vec![
                NotificationEntry {
                    room: "systems/graphics".into(),
                    guild: "systems".into(),
                    message: "m12".into(),
                    group: "Systems Club".into(),
                    room_label: "#graphics".into(),
                    author: "nico".into(),
                    text: "||secret benchmark result||".into(),
                    at: ts(20, 45),
                    kind: NotificationKind::Activity,
                    loaded: true,
                    face: None,
                },
            ],
            bookmarks: vec![
                NotificationEntry {
                    room: "studio/pixel-art".into(),
                    guild: "studio".into(),
                    message: "b1".into(),
                    group: "Nightshift Studio".into(),
                    room_label: "#pixel-art".into(),
                    author: "Mika".into(),
                    text: "Frame 18 dusk palette reference 🎨".into(),
                    at: ts(19, 30),
                    kind: NotificationKind::Bookmark,
                    loaded: true,
                    face: None,
                },
                NotificationEntry {
                    room: "systems/news".into(),
                    guild: "systems".into(),
                    message: "b2".into(),
                    group: "Systems Club".into(),
                    room_label: "#news".into(),
                    author: "Rowan".into(),
                    text: "Offline build checklist and budgets.".into(),
                    at: ts(18, 10),
                    kind: NotificationKind::Bookmark,
                    loaded: true,
                    face: None,
                },
            ],
            notice: None,
            notice_error: false,
            prefs: NotificationPrefs::default(),
            favorites_only: false,
            favorite_servers: HashSet::new(),
        }
    }

    pub fn self_profile() -> SelfProfileModel {
        SelfProfileModel {
            id: aaacord_types::DEMO_ID.into(),
            display_name: "Local demo".into(),
            handle: "local".into(),
            tag: "NITE".into(),
            tag_badge: None,
            badges: Vec::new(),
            pronouns: "".into(),
            bio: "Pixel artist  ·  Nightshift Studio".into(),
            flags: 576,
            accent: None,
            face: None,
            availability: UserStatus::Online,
            custom_emoji: "✨".into(),
            custom_text: "Building tiny worlds".into(),
            platforms: vec![Platform::Desktop],
            activities: vec![Activity {
                kind: 0,
                name: "Pixel Workshop".into(),
                details: "Designing the east platform".into(),
                ..Activity::default()
            }],
            listening_with: None,
            allow_images: true,
            use_demo_banner: true,
            now_ms: 0,
        }
    }

    pub fn profile() -> ProfileModel {
        ProfileModel {
            user: User {
                id: "mika".into(),
                name: "Mika".into(),
                handle: "mika".into(),
                avatar: "".into(),
                banner: "".into(),
                bio: "Pixel artist  ·  Nightshift Studio  ✨🎨".into(),
                pronouns: "".into(),
                accent: None,
                bot: false,
                flags: 576,
                tag: "NITE".into(),
                tag_guild_id: "studio".into(),
                tag_badge: "".into(),
            },
            guild_nick: "".into(),
            status: Status::Idle,
            custom_status: "✨ Building tiny worlds".into(),
            platforms: vec![Platform::Desktop],
            badges: Vec::new(),
            mutual_servers: vec![MutualServer {
                id: "studio".into(),
                name: "Nightshift Studio".into(),
            }],
            mutual_friends: vec!["Tess".into(), "Rowan".into()],
            mutual_friends_count: 2,
            roles: vec![
                ProfileRole {
                    id: "art".into(),
                    name: "Pixel Artist".into(),
                    color: Some(0x9588EF),
                    position: 10,
                    unicode_emoji: "🎨".into(),
                },
                ProfileRole {
                    id: "lead".into(),
                    name: "Studio".into(),
                    color: Some(0x4CBC87),
                    position: 5,
                    unicode_emoji: "".into(),
                },
            ],
            activities: vec![Activity {
                kind: 0,
                name: "Pixel Workshop".into(),
                details: "Co-op Level Editor".into(),
                state: "In a match".into(),
                application_id: "100000000000000001".into(),
                party_id: "party-pixel-workshop".into(),
                party_size: Some((2, 4)),
                flags: aaacord_types::activity::flag::JOIN,
                buttons: vec!["Watch stream".into(), "Project page".into()],
                ..Activity::default()
            }],
            own_party_ids: Vec::new(),
            listening_to: None,
            allow_images: true,
            can_message: true,
            use_demo_banner: true,
            now_ms: 0,
        }
    }
}
