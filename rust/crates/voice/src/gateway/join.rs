//! Collects what the main gateway says about our own voice connection. The voice
//! state and server events are independent and can arrive in either order.

use aaacord_types::json::Json;
use aaacord_types::{Id, Text};
use serde_json::{Value, json};
use url::{Host, Url};

pub(crate) const MOVED: &str = "Left or moved out of the voice channel.";
pub(crate) const SERVER_CHANGED: &str = "Voice server changed. Rejoin when available.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Unrecognized Discord voice endpoint.")]
pub struct EndpointError;

/// Accepts only TLS to a Discord media host and pins voice gateway v8.
pub fn voice_endpoint(authority: &str) -> Result<Url, EndpointError> {
    let raw = authority.trim();
    if raw.is_empty()
        || raw.len() > 256
        || raw.chars().any(char::is_control)
        || raw.contains(['@', '#', '\\'])
    {
        return Err(EndpointError);
    }
    let candidate = if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("wss://{raw}")
    };
    let mut url = Url::parse(&candidate).map_err(|_| EndpointError)?;
    if !matches!(url.scheme(), "wss" | "https" | "ws" | "http")
        || !url.username().is_empty()
        || url.password().is_some()
        || url.fragment().is_some()
    {
        return Err(EndpointError);
    }
    let Some(Host::Domain(domain)) = url.host() else {
        return Err(EndpointError);
    };
    let host = domain.trim_end_matches('.').to_ascii_lowercase();
    let trusted = [
        ".discord.media",
        ".discord.gg",
        ".discord.com",
        ".discordapp.com",
    ];
    if !trusted.iter().any(|suffix| host.ends_with(suffix)) {
        return Err(EndpointError);
    }
    url.set_host(Some(&host)).map_err(|_| EndpointError)?;
    url.set_scheme("wss").map_err(|()| EndpointError)?;
    let query = url.query().unwrap_or("");
    if !query.split('&').any(|part| part.starts_with("v=")) {
        let pinned = if query.is_empty() {
            "v=8".to_owned()
        } else {
            format!("{query}&v=8")
        };
        url.set_query(Some(&pinned));
    }
    Ok(url)
}

/// What the voice gateway needs. `Debug` never shows the token.
#[derive(Clone)]
pub struct Credentials {
    /// Guild id, or the channel id of a private call.
    pub server_id: Id,
    pub channel_id: Id,
    pub user_id: Id,
    pub session_id: Text,
    pub token: Text,
    pub endpoint: Url,
    /// The MLS group id: the channel for calls, the RTC server minus one for streams.
    pub media_group: u64,
}

impl std::fmt::Debug for Credentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Credentials(..)")
    }
}

/// Main gateway opcode 4.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceStateRequest {
    pub guild: Option<Id>,
    /// `None` leaves voice.
    pub channel: Option<Id>,
    pub self_mute: bool,
    pub self_deaf: bool,
}

impl VoiceStateRequest {
    pub fn payload(&self) -> Value {
        json!({
            "op": 4,
            "d": {
                "guild_id": self.guild.as_deref(),
                "channel_id": self.channel.as_deref(),
                "self_mute": self.self_mute || self.self_deaf,
                "self_deaf": self.self_deaf,
            }
        })
    }
}

/// One join attempt for one channel.
pub struct VoiceJoin {
    guild: Option<Id>,
    channel: Id,
    user: Id,
    session_id: Text,
    token: Text,
    endpoint: Option<Url>,
    server_muted: bool,
    server_deafened: bool,
    release_channel: bool,
    ended: Option<&'static str>,
    /// The voice session of a gateway session that is gone.
    stale: Text,
    /// The voice session this one must turn out to be: a rejoin keeps it.
    expected: Text,
    /// Counts the voice servers we were given, `null` included.
    server_revision: u32,
}

impl VoiceJoin {
    pub fn new(guild: Option<Id>, channel: Id, user: Id) -> Self {
        Self {
            guild,
            channel,
            user,
            session_id: "".into(),
            token: "".into(),
            endpoint: None,
            server_muted: false,
            server_deafened: false,
            release_channel: false,
            ended: None,
            stale: "".into(),
            expected: "".into(),
            server_revision: 0,
        }
    }

    fn fresh(&self) -> Self {
        Self::new(self.guild.clone(), self.channel.clone(), self.user.clone())
    }

    /// The same channel again, on the same gateway session.
    pub fn again(&self) -> Self {
        let mut next = self.fresh();
        next.stale = self.stale.clone();
        next.expected = self.known_session().into();
        next
    }

    /// The same channel again, on a new gateway session.
    pub fn renewed(&self, session: Text) -> Self {
        let mut next = self.fresh();
        next.stale = self.known_session().into();
        next.expected = session;
        next
    }

    /// The voice session, or the one a rejoin is still waiting to hear of.
    pub fn known_session(&self) -> &str {
        if self.session_id.is_empty() {
            &self.expected
        } else {
            &self.session_id
        }
    }

    pub(crate) fn stale_session(&self, session: &str) -> bool {
        !session.is_empty() && session == &*self.stale
    }

    /// Changes whenever the voice server does.
    pub fn server_revision(&self) -> u32 {
        self.server_revision
    }

    pub fn guild(&self) -> Option<&Id> {
        self.guild.as_ref()
    }

    pub fn channel(&self) -> &Id {
        &self.channel
    }

    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Muted or suppressed by the server.
    pub fn server_muted(&self) -> bool {
        self.server_muted
    }

    pub fn server_deafened(&self) -> bool {
        self.server_deafened
    }

    /// Set when the call ended in a way that still needs an explicit leave.
    pub fn release_channel(&self) -> bool {
        self.release_channel
    }

    /// Why the join is over, if it is.
    pub fn ended(&self) -> Option<&'static str> {
        self.ended
    }

    /// The first reason wins.
    pub fn end(&mut self, reason: &'static str) {
        self.ended.get_or_insert(reason);
    }

    pub fn ready(&self) -> bool {
        self.ended.is_none()
            && !self.session_id.is_empty()
            && !self.token.is_empty()
            && self.endpoint.is_some()
    }

    /// Available once both events arrived. Fails for a non-numeric channel id.
    pub fn credentials(&self) -> Option<Credentials> {
        if !self.ready() {
            return None;
        }
        Some(Credentials {
            server_id: self.guild.clone().unwrap_or_else(|| self.channel.clone()),
            channel_id: self.channel.clone(),
            user_id: self.user.clone(),
            session_id: self.session_id.clone(),
            token: self.token.clone(),
            endpoint: self.endpoint.clone()?,
            media_group: self.channel.parse().ok()?,
        })
    }

    pub fn state_request(&self, muted: bool, deaf: bool) -> VoiceStateRequest {
        VoiceStateRequest {
            guild: self.guild.clone(),
            channel: Some(self.channel.clone()),
            self_mute: muted || deaf,
            self_deaf: deaf,
        }
    }

    pub fn leave_request(&self) -> VoiceStateRequest {
        VoiceStateRequest {
            guild: self.guild.clone(),
            channel: None,
            self_mute: true,
            self_deaf: true,
        }
    }

    /// Feeds `VOICE_STATE_UPDATE`, `VOICE_SERVER_UPDATE` and `CALL_DELETE`.
    pub fn receive(&mut self, kind: &str, data: &Value) {
        if self.ended.is_some() || data.str_("guild_id") != self.guild.as_deref().unwrap_or("") {
            return;
        }
        if self.guild.is_none()
            && matches!(kind, "VOICE_SERVER_UPDATE" | "CALL_DELETE")
            && data.str_("channel_id") != &*self.channel
        {
            return;
        }
        match kind {
            "CALL_DELETE" => {
                if self.guild.is_none() {
                    self.end("Call ended.");
                }
            }
            "VOICE_STATE_UPDATE" if data.str_("user_id") == &*self.user => self.own_state(data),
            "VOICE_SERVER_UPDATE" => self.server(data),
            _ => {}
        }
    }

    fn own_state(&mut self, data: &Value) {
        let channel = data.str_("channel_id");
        let session = data.str_("session_id");
        if self.stale_session(session) {
            return;
        }
        // Another device took the account's voice while we were rejoining.
        if !channel.is_empty() && !self.expected.is_empty() && session != &*self.expected {
            self.end(MOVED);
            return;
        }
        let ours = &*self.session_id;
        if channel != &*self.channel {
            if channel.is_empty() {
                if !session.is_empty() && session == ours {
                    self.end(MOVED);
                }
            } else if (session.is_empty() || ours.is_empty() || session == ours) && !ours.is_empty()
            {
                self.end(MOVED);
            }
            return;
        }
        if session.is_empty() || (!ours.is_empty() && session != ours) {
            self.end("Voice session changed.");
            return;
        }
        self.session_id = session.into();
        self.server_muted = data.flag("mute") || data.flag("suppress");
        self.server_deafened = data.flag("deaf");
    }

    fn server(&mut self, data: &Value) {
        let (endpoint, token) = (data.str_("endpoint"), data.str_("token"));
        // A null endpoint: the server is being reallocated and another update follows.
        if endpoint.is_empty() {
            if self.endpoint.take().is_some() {
                self.server_revision += 1;
            }
            self.token = "".into();
            return;
        }
        if token.is_empty() {
            self.release_channel = true;
            self.end(SERVER_CHANGED);
            return;
        }
        match voice_endpoint(endpoint) {
            Ok(url) => {
                if self.endpoint.as_ref() != Some(&url) || token != &*self.token {
                    self.endpoint = Some(url);
                    self.token = token.into();
                    self.server_revision += 1;
                }
            }
            Err(_) => {
                self.release_channel = true;
                self.end("Unexpected voice endpoint.");
            }
        }
    }
}
