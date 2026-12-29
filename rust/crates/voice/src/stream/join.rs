//! The main-gateway half of one Go Live stream. `STREAM_CREATE` and
//! `STREAM_SERVER_UPDATE` can arrive in either order. Only this stream's credentials
//! are used, with the parent call's voice session id.
//!
//! Every request is returned as data; the caller sends it on the main gateway.

use crate::gateway::{Credentials, voice_endpoint};
use aaacord_types::json::Json;
use aaacord_types::{Id, Text};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::time::Duration;
use url::Url;

/// How long the caller should wait for [`StreamProgress::Connect`].
pub const STREAM_JOIN_TIMEOUT: Duration = Duration::from_secs(15);
/// Viewers kept from one gateway event.
pub const MAX_VIEWERS: usize = 512;

const SERVER_MOVED: &str = "The stream server changed.";
const SERVER_CHANGED: &str = "The stream server changed. Reopen the stream.";
const UNAVAILABLE: &str = "The stream server is unavailable.";

/// What one gateway event did.
#[derive(Debug)]
pub enum StreamProgress {
    /// Another stream, or this one is already over.
    Ignored,
    /// Read [`StreamJoin::viewers`] and [`StreamJoin::paused`] again.
    Updated,
    /// Both halves arrived. Returned once: start [`super::run`] with these. A
    /// publisher then sends [`StreamJoin::pause_request`]`(false)`.
    Connect(Box<Credentials>),
    /// The stream is over for this reason. End its connection.
    Ended(&'static str),
}

/// One publish or watch attempt.
pub struct StreamJoin {
    guild: Option<Id>,
    channel: Id,
    user: Id,
    session_id: Text,
    owner: Id,
    key: String,
    server: String,
    room: String,
    token: Text,
    endpoint: Option<Url>,
    connected: bool,
    ended: Option<&'static str>,
    deleted: bool,
    parent_left: bool,
    paused: bool,
    viewers: Vec<Id>,
}

impl std::fmt::Debug for StreamJoin {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StreamJoin(..)")
    }
}

fn snowflake(value: &str) -> Option<u64> {
    value
        .bytes()
        .all(|b| b.is_ascii_digit())
        .then(|| value.parse::<u64>().ok())
        .flatten()
        .filter(|&id| id > 1)
}

impl StreamJoin {
    /// `parent` is the established call's credentials and `owner` the user whose screen
    /// it is; our own id publishes. `None` for ids that are not snowflakes.
    pub fn new(parent: &Credentials, owner: Id) -> Option<Self> {
        snowflake(&owner)?;
        snowflake(&parent.channel_id)?;
        // A private call identifies itself by its channel.
        let guild = (parent.server_id != parent.channel_id).then(|| parent.server_id.clone());
        let key = match &guild {
            Some(guild) => format!("guild:{guild}:{}:{owner}", parent.channel_id),
            None => format!("call:{}:{owner}", parent.channel_id),
        };
        Some(Self {
            guild,
            channel: parent.channel_id.clone(),
            user: parent.user_id.clone(),
            session_id: parent.session_id.clone(),
            owner,
            key,
            server: String::new(),
            room: String::new(),
            token: "".into(),
            endpoint: None,
            connected: false,
            ended: None,
            deleted: false,
            parent_left: false,
            paused: false,
            viewers: Vec::new(),
        })
    }

    pub fn key(&self) -> &str {
        &self.key
    }

    pub fn owner(&self) -> &Id {
        &self.owner
    }

    pub fn publishing(&self) -> bool {
        self.owner == self.user
    }

    pub fn viewers(&self) -> &[Id] {
        &self.viewers
    }

    /// The owner paused the stream, as the gateway reports it.
    pub fn paused(&self) -> bool {
        self.paused
    }

    /// `STREAM_DELETE` arrived.
    pub fn deleted(&self) -> bool {
        self.deleted
    }

    pub fn ended(&self) -> Option<&'static str> {
        self.ended
    }

    /// Opcode 18 to publish, or 20 to watch.
    pub fn create_request(&self) -> Value {
        if self.publishing() {
            json!({ "op": 18, "d": {
                "type": if self.guild.is_some() { "guild" } else { "call" },
                "guild_id": self.guild.as_deref(),
                "channel_id": &*self.channel,
                "preferred_region": null,
            } })
        } else {
            json!({ "op": 20, "d": { "stream_key": self.key } })
        }
    }

    /// Opcode 22, only for our own stream while it is open.
    pub fn pause_request(&self, paused: bool) -> Option<Value> {
        (self.publishing() && self.ended.is_none())
            .then(|| json!({ "op": 22, "d": { "stream_key": self.key, "paused": paused } }))
    }

    /// Ends the attempt and returns the opcode 19 to send, if one is still owed. Call
    /// once; skip the send when the main gateway is down.
    pub fn close(&mut self) -> Option<Value> {
        let owed = !self.deleted && !self.parent_left && self.ended != Some("Stream closed.");
        self.end("Stream closed.");
        // A second close owes nothing.
        self.parent_left = true;
        owed.then(|| json!({ "op": 19, "d": { "stream_key": self.key } }))
    }

    /// The parent call ended: nothing more is sent for this stream.
    pub fn parent_left(&mut self) {
        self.parent_left = true;
        self.end("Left voice.");
    }

    /// The first reason wins.
    pub fn end(&mut self, reason: &'static str) {
        self.ended.get_or_insert(reason);
    }

    fn fail(&mut self, reason: &'static str) -> StreamProgress {
        self.end(reason);
        StreamProgress::Ended(reason)
    }

    /// Feeds `STREAM_CREATE`, `STREAM_UPDATE`, `STREAM_SERVER_UPDATE` and
    /// `STREAM_DELETE`.
    pub fn receive(&mut self, kind: &str, data: &Value) -> StreamProgress {
        if self.ended.is_some() || data.str_("stream_key") != self.key {
            return StreamProgress::Ignored;
        }
        match kind {
            "STREAM_CREATE" | "STREAM_UPDATE" => {
                if kind == "STREAM_CREATE" {
                    let next = data.str_("rtc_server_id");
                    let channel = data.str_("rtc_channel_id");
                    let server = snowflake(next);
                    let Some(server) =
                        server.filter(|_| channel.is_empty() || snowflake(channel).is_some())
                    else {
                        return self.fail(SERVER_MOVED);
                    };
                    // Older voice v8 responses may omit the RTC channel.
                    let room = if channel.is_empty() {
                        (server - 1).to_string()
                    } else {
                        channel.to_owned()
                    };
                    if !self.server.is_empty() && (self.server != next || self.room != room) {
                        return self.fail(SERVER_MOVED);
                    }
                    self.server = next.to_owned();
                    self.room = room;
                }
                if data.field("viewer_ids").is_array() {
                    let mut seen = HashSet::new();
                    self.viewers = data
                        .list("viewer_ids")
                        .iter()
                        .filter_map(Value::as_str)
                        .filter(|id| snowflake(id).is_some() && *id != &*self.owner)
                        .filter(|id| seen.insert(*id))
                        .take(MAX_VIEWERS)
                        .map(Id::from)
                        .collect();
                }
                if let Some(paused) = data.field("paused").as_bool() {
                    self.paused = paused;
                }
            }
            "STREAM_SERVER_UPDATE" => {
                let Ok(endpoint) = voice_endpoint(data.str_("endpoint")) else {
                    return self.fail(UNAVAILABLE);
                };
                let token = data.str_("token");
                if token.is_empty()
                    || self
                        .endpoint
                        .as_ref()
                        .is_some_and(|old| *old != endpoint || &*self.token != token)
                {
                    return self.fail(SERVER_CHANGED);
                }
                self.endpoint = Some(endpoint);
                self.token = token.into();
            }
            "STREAM_DELETE" => {
                self.deleted = true;
                return self.fail(match data.str_("reason") {
                    "stream_full" => "This stream is full.",
                    "unauthorized" => "You don\u{2019}t have permission to use this stream.",
                    "safety_guild_rate_limited" => "Try again in a few minutes.",
                    "invalid_channel" => "This channel can\u{2019}t host a stream.",
                    _ if data.flag("unavailable") => "Stream unavailable.",
                    _ => "Stream ended.",
                });
            }
            _ => return StreamProgress::Ignored,
        }
        match self.credentials() {
            Some(credentials) if !self.connected => {
                self.connected = true;
                StreamProgress::Connect(Box::new(credentials))
            }
            _ => StreamProgress::Updated,
        }
    }

    fn credentials(&self) -> Option<Credentials> {
        // The stream RTC channel and the MLS media session are different ids.
        Some(Credentials {
            server_id: self.server.as_str().into(),
            channel_id: self.room.as_str().into(),
            user_id: self.user.clone(),
            session_id: self.session_id.clone(),
            token: self.token.clone(),
            endpoint: self.endpoint.clone()?,
            media_group: snowflake(&self.server)? - 1,
        })
    }
}
