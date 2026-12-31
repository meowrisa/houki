//! A bounded presence and activity store.

use crate::util::{non_empty, number};
use aaacord_types::activity::flag;
use aaacord_types::json::Json;
use aaacord_types::{Id, Text};
use serde_json::Value;
use std::collections::{HashMap, VecDeque};

/// Users tracked before the oldest is evicted, status and activity together.
pub const PRESENCE_LIMIT: usize = 5000;
const ACTIVITY_LIMIT: usize = 4;
const PLATFORMS: [Platform; 4] = [
    Platform::Desktop,
    Platform::Mobile,
    Platform::Web,
    Platform::Vr,
];

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Status {
    Online,
    Idle,
    DoNotDisturb,
    Invisible,
    #[default]
    Offline,
    Unknown,
}

impl Status {
    pub fn parse(wire: &str) -> Self {
        match wire {
            "online" => Self::Online,
            "idle" => Self::Idle,
            "dnd" => Self::DoNotDisturb,
            "invisible" => Self::Invisible,
            "offline" => Self::Offline,
            _ => Self::Unknown,
        }
    }
    pub fn is_online(self) -> bool {
        matches!(self, Self::Online | Self::Idle | Self::DoNotDisturb)
    }
    /// Sort order for friend lists.
    pub fn rank(self) -> u8 {
        match self {
            Self::Online => 0,
            Self::Idle => 1,
            Self::DoNotDisturb => 2,
            _ => 3,
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Online => "Online",
            Self::Idle => "Idle",
            Self::DoNotDisturb => "Do not disturb",
            _ => "Offline",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Desktop,
    Mobile,
    Web,
    Vr,
}

impl Platform {
    pub fn wire(self) -> &'static str {
        match self {
            Self::Desktop => "desktop",
            Self::Mobile => "mobile",
            Self::Web => "web",
            Self::Vr => "vr",
        }
    }
    pub fn label(self) -> &'static str {
        match self {
            Self::Desktop => "Desktop",
            Self::Mobile => "Mobile",
            Self::Web => "Web",
            Self::Vr => "VR",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Activity {
    pub kind: i32,
    pub name: Text,
    pub details: Text,
    pub state: Text,
    pub large_image: Text,
    pub small_image: Text,
    pub large_text: Text,
    pub small_text: Text,
    /// Milliseconds since the Unix epoch.
    pub start: Option<i64>,
    pub end: Option<i64>,
    pub application_id: Text,
    pub url: Text,
    /// The Gateway session it belongs to, needed to join it.
    pub session_id: Text,
    pub party_id: Text,
    /// Current and maximum size.
    pub party_size: Option<(u32, u32)>,
    /// The Spotify track.
    pub sync_id: Text,
    /// Bits of [`aaacord_types::activity::flag`].
    pub flags: u64,
    /// Button labels. Discord hands out their addresses separately.
    pub buttons: Vec<Text>,
}

impl Activity {
    /// Whether its party can be asked to let someone in.
    pub fn joinable(&self) -> bool {
        self.flags & flag::JOIN != 0 && !self.party_id.is_empty() && !self.application_id.is_empty()
    }
    /// Whether it is a song others can play along with.
    pub fn can_listen_along(&self) -> bool {
        self.kind == 2
            && self.flags & flag::SYNC != 0
            && !self.sync_id.is_empty()
            && self.party_id.starts_with("spotify:")
    }
    pub fn verb(&self) -> &'static str {
        match self.kind {
            1 => "Streaming",
            2 => "Listening to",
            3 => "Watching",
            5 => "Competing in",
            _ => "Playing",
        }
    }
    pub fn title(&self) -> &Text {
        if self.details.is_empty() {
            &self.name
        } else {
            &self.details
        }
    }
}

fn timestamp(value: &Value, key: &str) -> Option<i64> {
    let field = value.field(key);
    field.as_i64().or_else(|| field.as_str()?.parse().ok())
}

fn party_size(party: &Value) -> Option<(u32, u32)> {
    let [current, max] = party.list("size") else {
        return None;
    };
    let current = current.as_u64().and_then(|n| u32::try_from(n).ok())?;
    let max = max.as_u64().and_then(|n| u32::try_from(n).ok())?;
    (current > 0 && max > 0).then_some((current, max))
}

/// Activities other than the custom status, at most four.
pub fn parse_activities(presence: &Value) -> Vec<Activity> {
    presence
        .list("activities")
        .iter()
        .filter(|a| number(a, "type").unwrap_or(0) != 4)
        .take(ACTIVITY_LIMIT)
        .map(|a| {
            let assets = a.field("assets");
            let stamps = a.field("timestamps");
            let party = a.field("party");
            let buttons = a
                .list("buttons")
                .iter()
                .filter_map(Value::as_str)
                .filter(|label| !label.is_empty())
                .take(2)
                .map(Into::into)
                .collect();
            Activity {
                kind: number(a, "type").unwrap_or(0),
                name: a.text("name"),
                details: a.text("details"),
                state: a.text("state"),
                large_image: assets.text("large_image"),
                small_image: assets.text("small_image"),
                large_text: assets.text("large_text"),
                small_text: assets.text("small_text"),
                start: timestamp(stamps, "start"),
                end: timestamp(stamps, "end"),
                application_id: a.text("application_id"),
                url: a.text("url"),
                session_id: a.text("session_id"),
                party_id: party.text("id"),
                party_size: party_size(party),
                sync_id: a.text("sync_id"),
                flags: a.bits("flags").unwrap_or(0),
                buttons,
            }
        })
        .collect()
}

/// The custom status line, with a `<:name:id>` token for a custom emoji.
pub fn parse_custom_status(presence: &Value) -> String {
    let Some(activity) = presence
        .list("activities")
        .iter()
        .find(|a| number(a, "type") == Some(4))
    else {
        return String::new();
    };
    let emoji = activity.field("emoji");
    let mut name = emoji.str_("name").to_owned();
    let id = emoji.str_("id");
    if !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit()) {
        let open = if emoji.flag("animated") { "<a:" } else { "<:" };
        name = format!("{open}{name}:{id}>");
    }
    format!("{name} {}", activity.str_("state"))
        .trim()
        .to_owned()
}

fn parse_platforms(presence: &Value) -> Vec<Platform> {
    let clients = presence.field("client_status");
    PLATFORMS
        .into_iter()
        .filter(|p| matches!(clients.str_(p.wire()), "online" | "idle" | "dnd"))
        .collect()
}

/// The HTTPS URL of an activity image, or `None` for anything unexpected.
pub fn activity_image(image: &str, application_id: &str) -> Option<String> {
    let token = |s: &str| {
        !s.is_empty()
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    let digits = |s: &str| (1..=20).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_digit());
    let image = non_empty(image)?;
    if let Some(id) = image.strip_prefix("spotify:") {
        return ((1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric()))
            .then(|| format!("https://i.scdn.co/image/{id}"));
    }
    if let Some(rest) = image.strip_prefix("mp:external/") {
        let unsafe_char = |c: char| c.is_control() || matches!(c, ' ' | '\\' | '?' | '#');
        return (!rest.is_empty() && !rest.chars().any(unsafe_char))
            .then(|| format!("https://media.discordapp.net/external/{rest}"));
    }
    if let Some(rest) = image.strip_prefix("mp:app-assets/")
        && let Some((app, asset)) = rest.split_once('/')
        && digits(app)
        && token(asset)
    {
        return Some(format!(
            "https://cdn.discordapp.com/app-assets/{app}/{asset}.png"
        ));
    }
    (digits(application_id) && image.len() <= 128 && token(image))
        .then(|| format!("https://cdn.discordapp.com/app-assets/{application_id}/{image}.png"))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Presence {
    pub status: Status,
    pub custom: Text,
    pub activities: Vec<Activity>,
    pub platforms: Vec<Platform>,
}

impl Presence {
    /// One line for a member or friend row.
    pub fn summary(&self) -> String {
        if !self.custom.is_empty() {
            return self.custom.to_string();
        }
        let Some(first) = self.activities.first() else {
            return String::new();
        };
        let mut line = format!("{} {}", first.verb(), first.name);
        if !first.details.is_empty() {
            line.push_str("  ·  ");
            line.push_str(&first.details);
        }
        line
    }
}

/// What a presence update touched: redraw both.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PresenceChange {
    pub user: Id,
    pub evicted: Option<Id>,
}

#[derive(Debug, Default)]
pub struct PresenceStore {
    entries: HashMap<Id, Presence>,
    order: VecDeque<Id>,
}

impl PresenceStore {
    pub fn get(&self, user: &str) -> Option<&Presence> {
        self.entries.get(user)
    }
    /// `Offline` for users never seen.
    pub fn status(&self, user: &str) -> Status {
        self.entries.get(user).map_or(Status::Offline, |p| p.status)
    }
    pub fn len(&self) -> usize {
        self.entries.len()
    }
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
    pub fn clear(&mut self) {
        self.entries.clear();
        self.order.clear();
    }

    /// Applies a presence object. Activities and platforms keep their old values
    /// when absent and are dropped when the user goes offline.
    pub fn apply(&mut self, data: &Value, fallback_id: Option<&str>) -> Option<PresenceChange> {
        let id: Id = non_empty(data.field("user").str_("id"))
            .or_else(|| non_empty(data.str_("user_id")))
            .or_else(|| fallback_id.and_then(non_empty))?
            .into();
        let status = non_empty(data.str_("status"))?;
        let new = !self.entries.contains_key(&id);
        let mut evicted = None;
        if new && self.entries.len() >= PRESENCE_LIMIT {
            while let Some(first) = self.order.pop_front() {
                if self.entries.remove(&first).is_some() {
                    evicted = Some(first);
                    break;
                }
            }
        }
        if new {
            self.order.push_back(id.clone());
        }
        let entry = self.entries.entry(id.clone()).or_default();
        entry.status = Status::parse(status);
        if matches!(entry.status, Status::Offline | Status::Invisible) {
            entry.activities.clear();
            entry.platforms.clear();
            entry.custom = "".into();
        } else {
            if data.field("activities").is_array() {
                entry.activities = parse_activities(data);
                entry.custom = parse_custom_status(data).into();
            }
            if data.field("client_status").is_object() {
                entry.platforms = parse_platforms(data);
            }
        }
        Some(PresenceChange { user: id, evicted })
    }
}
