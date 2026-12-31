//! Outbound gateway operations: presence, voice state, stream control and member ranges.

use super::GatewayError;
use crate::error::{Error, Uncertain};
use crate::rest::{Session, lock};
use crate::transport::Frame;
use aaacord_types::{MemberSubscription, UserStatus, is_snowflake};
use serde_json::{Map, Value, json};

fn id(value: &str) -> Result<&str, Error> {
    if is_snowflake(value) {
        Ok(value)
    } else {
        Err(Error::Invalid("Unexpected Discord identifier."))
    }
}

fn optional(value: Option<&str>) -> Result<Option<&str>, Error> {
    value.map(id).transpose()
}

fn stream_key(key: &str) -> Result<&str, Error> {
    let parts: Vec<&str> = key.split(':').collect();
    let valid = match parts.as_slice() {
        ["call", channel, owner] => is_snowflake(channel) && is_snowflake(owner),
        ["guild", guild, channel, owner] => {
            is_snowflake(guild) && is_snowflake(channel) && is_snowflake(owner)
        }
        _ => false,
    };
    if valid {
        Ok(key)
    } else {
        Err(Error::Invalid("Unexpected Discord identifier."))
    }
}

/// Pages 0 plus the visible ones, as `[start, end]` row ranges.
fn ranges(sub: &MemberSubscription) -> Vec<[u64; 2]> {
    let first = u64::from(sub.first_page.max(1));
    let extra = (first..=u64::from(sub.last_page)).take(99);
    std::iter::once(0)
        .chain(extra)
        .map(|page| [page * 100, page * 100 + 99])
        .collect()
}

/// The op 37 payload that moves the member-list subscription from `previous` to `current`.
pub(crate) fn subscription_payload(
    previous: Option<&MemberSubscription>,
    current: Option<&MemberSubscription>,
) -> Value {
    let mut subscriptions = Map::new();
    if let Some(old) = previous
        && current.is_none_or(|c| c.guild != old.guild)
    {
        subscriptions.insert(old.guild.to_string(), json!({"typing": false, "activities": false, "threads": false, "channels": {}, "thread_member_lists": []}));
    }
    if let Some(sub) = current {
        let mut channels = Map::new();
        if !sub.thread {
            channels.insert(sub.channel.to_string(), json!(ranges(sub)));
        }
        let threads: Vec<&str> = if sub.thread {
            vec![&sub.channel]
        } else {
            vec![]
        };
        subscriptions.insert(sub.guild.to_string(), json!({"typing": true, "activities": true, "threads": true, "channels": channels, "thread_member_lists": threads}));
    }
    json!({"op": 37, "d": {"subscriptions": subscriptions}})
}

impl Session {
    /// Writes to the live connection. Available from READY or RESUMED until it drops.
    async fn command(&self, payload: Value) -> Result<(), Error> {
        if self.ended() {
            return Err(Error::Ended);
        }
        let Some(sink) = lock(&self.gateway.live).clone() else {
            return Err(Error::NotConnected);
        };
        super::write(&sink, Frame::Text(payload.to_string()))
            .await
            .map_err(|error| match error {
                GatewayError::Timeout => Error::Uncertain(Uncertain::Timeout),
                _ => Error::Uncertain(Uncertain::Network),
            })
    }

    /// Whether commands can be sent now.
    pub fn live(&self) -> bool {
        !self.ended() && lock(&self.gateway.live).is_some()
    }

    /// Moves the member-list subscription. `current` is replayed after a resume, even if
    /// this send fails.
    pub async fn subscribe_members(
        &self,
        previous: Option<&MemberSubscription>,
        current: Option<&MemberSubscription>,
    ) -> Result<(), Error> {
        for sub in [previous, current].into_iter().flatten() {
            id(&sub.guild)?;
            id(&sub.channel)?;
        }
        lock(&self.gateway.member_range).clone_from(&current.cloned());
        self.command(subscription_payload(previous, current)).await
    }

    /// Op 3. Callers keep the 15 s presence cooldown.
    pub async fn set_presence(
        &self,
        status: UserStatus,
        activities: &[Value],
    ) -> Result<(), Error> {
        let idle = status == UserStatus::Idle;
        let since = idle.then(|| chrono::Utc::now().timestamp_millis());
        let activities = if status == UserStatus::Invisible {
            &[]
        } else {
            activities
        };
        self.command(json!({"op": 3, "d": {"since": since, "activities": activities, "status": status.wire(), "afk": idle}})).await
    }

    /// Op 4. `channel: None` leaves voice. `guild: None` is a private call. Muted is implied
    /// by deafened.
    pub async fn voice_state(
        &self,
        guild: Option<&str>,
        channel: Option<&str>,
        muted: bool,
        deafened: bool,
    ) -> Result<(), Error> {
        let (guild, channel) = (optional(guild)?, optional(channel)?);
        self.command(json!({"op": 4, "d": {"guild_id": guild, "channel_id": channel, "self_mute": muted || deafened, "self_deaf": deafened}})).await
    }

    /// Op 18: start publishing in the current call.
    pub async fn stream_create(&self, guild: Option<&str>, channel: &str) -> Result<(), Error> {
        let (guild, channel) = (optional(guild)?, id(channel)?);
        let kind = if guild.is_none() { "call" } else { "guild" };
        self.command(json!({"op": 18, "d": {"type": kind, "guild_id": guild, "channel_id": channel, "preferred_region": null}})).await
    }

    /// Op 19.
    pub async fn stream_delete(&self, key: &str) -> Result<(), Error> {
        self.command(json!({"op": 19, "d": {"stream_key": stream_key(key)?}}))
            .await
    }

    /// Op 20: watch someone else's stream.
    pub async fn stream_watch(&self, key: &str) -> Result<(), Error> {
        self.command(json!({"op": 20, "d": {"stream_key": stream_key(key)?}}))
            .await
    }

    /// Op 22.
    pub async fn stream_set_paused(&self, key: &str, paused: bool) -> Result<(), Error> {
        self.command(json!({"op": 22, "d": {"stream_key": stream_key(key)?, "paused": paused}}))
            .await
    }
}
