//! Main-gateway events and voice dispatches: who is where, which DMs exist, and the
//! call state machine's inputs.

use super::engine::{State, new_calls, now};
use super::view::Member;
use aaacord_types::json::Json;
use aaacord_types::{GatewayEvent, Id, Text};
use aaacord_voice::call::CallTarget;
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::SystemTime;

/// Voice dispatches held while the gateway is not ready.
const HELD: usize = 512;

impl State {
    pub fn gateway(&mut self, event: &GatewayEvent) {
        let data = &*event.data;
        match &*event.kind {
            // These come through the voice hook.
            "VOICE_STATE_UPDATE" | "VOICE_SERVER_UPDATE" => {}
            "READY" => self.ready(event),
            "RESUMED" => {
                self.live = true;
                self.feed(event);
                self.release();
                self.resync(false);
            }
            "RECONNECTING" => {
                self.live = false;
                self.feed(event);
            }
            "READY_SUPPLEMENTAL" => {
                self.supplemental(data);
                self.feed(event);
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" => self.private_channel(data),
            "CHANNEL_DELETE" => {
                if let Some(id) = data.id("id") {
                    self.private.remove(&id);
                    let effects = self.calls.channel_unavailable(&id, now());
                    self.apply(effects);
                }
            }
            "GUILD_CREATE" => {
                if let Some(guild) = data.id("id") {
                    for state in data.list("voice_states") {
                        self.member(&guild, None, state);
                    }
                    self.feed(event);
                }
            }
            "GUILD_DELETE" => {
                if let Some(guild) = data.id("id") {
                    self.members.retain(|(g, _), _| *g != guild);
                    if let Some(CallTarget::Guild {
                        guild: ours,
                        channel,
                    }) = self.calls.target()
                        && *ours == guild
                    {
                        let channel = channel.clone();
                        let effects = self.calls.channel_unavailable(&channel, now());
                        self.apply(effects);
                    }
                }
            }
            "CALL_CREATE" | "CALL_UPDATE" => {
                if let Some(channel) = data.id("channel_id") {
                    for state in data.list("voice_states") {
                        self.member("", Some(&channel), state);
                    }
                    self.feed(event);
                }
            }
            "CALL_DELETE" => {
                let channel = data.id("channel_id");
                // Already handled by the hook. Apply it again, in queue order, to undo
                // an older `CALL_CREATE`, unless it would end a call started since.
                let replayed = channel
                    .as_ref()
                    .is_some_and(|c| self.deleted_calls.remove(c));
                if !replayed
                    || self.calls.target().and_then(CallTarget::channel) != channel.as_ref()
                {
                    self.feed(event);
                }
            }
            "PASSIVE_UPDATE_V1" | "PASSIVE_UPDATE_V2" => self.passive(&event.kind, data),
            _ => {}
        }
    }

    fn feed(&mut self, event: &GatewayEvent) {
        let effects = self.calls.gateway(event, now());
        self.apply(effects);
    }

    fn ready(&mut self, event: &GatewayEvent) {
        let data = &*event.data;
        let me = data.field("user").str_("id");
        if me.is_empty() {
            return;
        }
        if *self.self_id != *me {
            // Another account: nothing recorded or tested for the previous one survives.
            if !self.self_id.is_empty() {
                self.cancel_memo();
                self.test = None;
                self.stop_memo();
                self.forget_streams();
            }
            let effects = self.calls.reset(now());
            self.apply(effects);
            self.self_id = me.into();
            self.calls = new_calls(self.self_id.clone(), &self.settings);
            self.private.clear();
        }
        self.replay_missed();
        self.members.clear();
        self.live = true;
        self.feed(event);
        for channel in data.list("private_channels") {
            self.private_channel(channel);
        }
        // Known DMs must survive a reconnect that does not list them all.
        for (channel, group) in &self.private {
            self.calls.set_private_channel(channel.clone(), *group);
        }
        self.ready_guilds = data
            .list("guilds")
            .iter()
            .map(|g| g.str_("id").into())
            .collect();
        for guild in data.list("guilds") {
            if let Some(id) = guild.id("id") {
                self.seed(&id, guild.list("voice_states"));
            }
        }
        self.release();
        self.resync(true);
    }

    fn supplemental(&mut self, data: &Value) {
        for (index, guild) in data.list("guilds").iter().enumerate() {
            if let Some(id) = guild
                .id("id")
                .or_else(|| self.ready_guilds.get(index).cloned())
            {
                self.seed(&id, guild.list("voice_states"));
            }
        }
        for state in data.list("voice_states") {
            if let Some(guild) = state.id("guild_id") {
                self.seed(&guild, std::slice::from_ref(state));
            }
        }
        for channel in data.list("lazy_private_channels") {
            self.private_channel(channel);
        }
    }

    /// Registers a DM or group DM, the only private rooms that can be called.
    fn private_channel(&mut self, channel: &Value) {
        let kind = channel.int("type");
        if let Some(id) = channel.id("id")
            && matches!(kind, Some(1 | 3))
        {
            let group = kind == Some(3);
            self.private.insert(id.clone(), group);
            self.calls.set_private_channel(id, group);
        }
    }

    /// Who is already there, without cues.
    fn seed(&mut self, guild: &Id, states: &[Value]) {
        for state in states {
            self.member(guild, None, state);
            if let (Some(user), Some(channel)) = (state.id("user_id"), state.id("channel_id")) {
                self.calls.seed_voice_state(guild.clone(), user, channel);
            }
        }
    }

    /// Records one voice state. `guild` is empty for private calls.
    fn member(&mut self, guild: &str, channel: Option<&Id>, state: &Value) {
        let Some(user) = state.id("user_id") else {
            return;
        };
        let key = (Id::from(guild), user);
        match state.id("channel_id").or_else(|| channel.cloned()) {
            Some(channel) => {
                self.members.insert(
                    key,
                    Member {
                        channel,
                        muted: state.flag("self_mute")
                            || state.flag("mute")
                            || state.flag("suppress"),
                        deafened: state.flag("self_deaf") || state.flag("deaf"),
                        streaming: state.flag("self_stream"),
                    },
                );
            }
            None => {
                self.members.remove(&key);
            }
        }
    }

    /// Large servers report voice changes in bulk. While we are in a call there, the
    /// ordinary events already cover it.
    fn passive(&mut self, kind: &str, data: &Value) {
        let Some(guild) = data.id("guild_id") else {
            return;
        };
        let ours =
            matches!(self.calls.target(), Some(CallTarget::Guild { guild: g, .. }) if *g == guild);
        let is_v2 = kind == "PASSIVE_UPDATE_V2"
            || data.field("updated_voice_states").is_array()
            || data.field("removed_voice_states").is_array();
        let mut gone: Vec<Id> = data
            .list("removed_voice_states")
            .iter()
            .filter_map(|item| {
                item.as_str()
                    .filter(|s| !s.is_empty())
                    .map(Into::into)
                    .or_else(|| item.id("user_id"))
            })
            .collect();
        if !is_v2 && let Some(all) = data.field("voice_states").as_array() {
            gone.extend(
                self.members
                    .keys()
                    .filter(|(g, user)| {
                        *g == guild && !all.iter().any(|s| s.str_("user_id") == &**user)
                    })
                    .map(|(_, user)| user.clone()),
            );
        }
        if ours {
            return;
        }
        if !is_v2 {
            self.seed(&guild, data.list("voice_states"));
        }
        self.seed(&guild, data.list("updated_voice_states"));
        for user in gone {
            if user == self.self_id {
                continue;
            }
            self.members.remove(&(guild.clone(), user.clone()));
            self.feed(&GatewayEvent {
                kind: "VOICE_STATE_UPDATE".into(),
                data: Arc::new(
                    json!({ "guild_id": &*guild, "user_id": &*user, "channel_id": null }),
                ),
            });
        }
    }

    /// A dispatch from the voice hook, ahead of the event queue.
    pub fn voice(&mut self, kind: Text, data: Arc<Value>) {
        if kind.starts_with("STREAM_") {
            return self.stream_dispatch(&kind, &data);
        }
        if let Some(held) = &mut self.held {
            if held.len() == HELD {
                // A missed kick or move of ours must survive a busy replay.
                let other = held.iter().position(|(kind, data)| {
                    &**kind == "VOICE_STATE_UPDATE" && data.str_("user_id") != &*self.self_id
                });
                if other.is_none()
                    && &*kind == "VOICE_STATE_UPDATE"
                    && data.str_("user_id") != &*self.self_id
                {
                    return;
                }
                let index = other.unwrap_or(0);
                held.remove(index);
                self.missed -= usize::from(index < self.missed);
            }
            held.push((kind, data));
            return;
        }
        match &*kind {
            "VOICE_STATE_UPDATE" => {
                let guild = data.str_("guild_id").to_owned();
                self.member(&guild, None, &data);
            }
            "CALL_DELETE" => {
                if let Some(channel) = data.id("channel_id") {
                    self.members
                        .retain(|(g, _), m| !g.is_empty() || m.channel != channel);
                    self.deleted_calls.insert(channel);
                }
            }
            _ => {}
        }
        self.feed(&GatewayEvent { kind, data });
    }

    /// Before a new session: what the old one still said about us, such as a kick. The
    /// new one only cleans up after it.
    fn replay_missed(&mut self) {
        let missed = std::mem::take(&mut self.missed);
        if !self.calls.knows_session() {
            return;
        }
        let Some(mut held) = self.held.take() else {
            return;
        };
        let missed = missed.min(held.len());
        let later = held.split_off(missed);
        let (ours, mut held): (Vec<_>, Vec<_>) = held.into_iter().partition(|(kind, data)| {
            &**kind == "VOICE_STATE_UPDATE" && data.str_("user_id") == &*self.self_id
        });
        for (kind, data) in ours {
            self.voice(kind, data);
        }
        held.extend(later);
        self.held = Some(held);
    }

    /// The state is seeded: apply what arrived meanwhile.
    fn release(&mut self) {
        for (kind, data) in self.held.take().unwrap_or_default() {
            self.voice(kind, data);
        }
    }

    /// The main gateway connection is gone. A call keeps its own for a while.
    pub fn disconnected(&mut self, since: SystemTime) {
        self.live = false;
        // A resume that broke off does not replay what it already delivered.
        self.missed = self.held.get_or_insert_with(Vec::new).len();
        self.deleted_calls.clear();
        let effects = self.calls.gateway_lost(since, now());
        self.apply(effects);
    }
}
