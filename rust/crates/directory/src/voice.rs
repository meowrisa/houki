//! Voice states indexed by channel. Names are resolved when read, so nickname and
//! avatar changes reach the participant list without a second pass.

use crate::util::{non_empty, text};
use aaacord_types::json::Json;
use aaacord_types::{Id, Member, Text, VoiceMember};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VoiceState {
    pub user_id: Id,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
    /// From the state's own member payload, when it had one.
    nick: Text,
    name: Text,
    avatar: Text,
}

/// What a voice state change touched.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceMove {
    pub from: Option<Id>,
    pub to: Option<Id>,
}

#[derive(Debug, Default)]
pub struct VoiceIndex {
    channels: HashMap<Id, Vec<VoiceState>>,
    /// Guild (`None` for private calls) to user to channel.
    located: HashMap<Option<Id>, HashMap<Id, Id>>,
}

impl VoiceIndex {
    /// Applies one voice state. A null or missing `channel_id` means the user left.
    pub fn apply(&mut self, guild: Option<&str>, data: &Value) -> Option<VoiceMove> {
        let user: Id = data.id("user_id")?;
        let scope: Option<Id> = guild.map(Into::into);
        let channel = data.id("channel_id");
        let from = match &channel {
            Some(channel) => self
                .located
                .entry(scope)
                .or_default()
                .insert(user.clone(), channel.clone()),
            None => self.located.get_mut(&scope).and_then(|m| m.remove(&user)),
        };
        let mut previous = None;
        if let Some(from) = &from
            && let Some(states) = self.channels.get_mut(from)
            && let Some(at) = states.iter().position(|s| s.user_id == user)
        {
            // A change within one channel keeps the participant's position.
            if channel.as_ref() == Some(from) {
                previous = Some(states[at].clone());
                let next = read(data, user, previous.as_ref());
                states[at] = next;
                return Some(VoiceMove {
                    from: channel.clone(),
                    to: channel,
                });
            }
            previous = Some(states.remove(at));
            if states.is_empty() {
                self.channels.remove(from);
            }
        }
        if let Some(channel) = &channel {
            self.channels.entry(channel.clone()).or_default().push(read(
                data,
                user,
                previous.as_ref(),
            ));
        }
        (from.is_some() || channel.is_some()).then_some(VoiceMove { from, to: channel })
    }

    /// Removes a user from a guild's voice channels.
    pub fn remove(&mut self, guild: Option<&str>, user: &str) -> bool {
        let scope: Option<Id> = guild.map(Into::into);
        let Some(channel) = self.located.get_mut(&scope).and_then(|m| m.remove(user)) else {
            return false;
        };
        if let Some(states) = self.channels.get_mut(&channel) {
            states.retain(|s| &*s.user_id != user);
            if states.is_empty() {
                self.channels.remove(&channel);
            }
        }
        true
    }

    /// Forgets every state of a guild (or of private calls).
    pub fn clear_guild(&mut self, guild: Option<&str>) {
        let scope: Option<Id> = guild.map(Into::into);
        for (user, channel) in self.located.remove(&scope).unwrap_or_default() {
            if let Some(states) = self.channels.get_mut(&channel) {
                states.retain(|s| s.user_id != user);
                if states.is_empty() {
                    self.channels.remove(&channel);
                }
            }
        }
    }

    pub fn clear_channel(&mut self, channel: &str) {
        self.channels.remove(channel);
        for users in self.located.values_mut() {
            users.retain(|_, c| &**c != channel);
        }
    }

    pub fn clear(&mut self) {
        self.channels.clear();
        self.located.clear();
    }

    /// Participants in join order.
    pub fn states(&self, channel: &str) -> &[VoiceState] {
        self.channels.get(channel).map_or(&[], Vec::as_slice)
    }

    pub fn channel_of(&self, guild: Option<&str>, user: &str) -> Option<&Id> {
        self.located.get(&guild.map(Into::into))?.get(user)
    }
}

fn read(data: &Value, user: Id, previous: Option<&VoiceState>) -> VoiceState {
    let member = data.field("member");
    let account = member.field("user");
    let keep = |new: &str, old: fn(&VoiceState) -> &Text| {
        non_empty(new)
            .map(text)
            .or_else(|| previous.map(|p| old(p).clone()))
            .unwrap_or_else(|| "".into())
    };
    VoiceState {
        muted: data.flag("self_mute") || data.flag("mute") || data.flag("suppress"),
        deafened: data.flag("self_deaf") || data.flag("deaf"),
        streaming: data.flag("self_stream"),
        nick: if member.is_object() {
            member.text("nick")
        } else {
            keep("", |p| &p.nick)
        },
        name: keep(account.display_name(), |p| &p.name),
        avatar: keep(account.str_("avatar"), |p| &p.avatar),
        user_id: user,
    }
}

/// How one participant is shown. `known` is the directory member or DM recipient;
/// `fallback_name` and `fallback_avatar` cover the signed-in user.
pub fn participant(
    state: &VoiceState,
    guild: Option<&Id>,
    known: Option<&Member>,
    fallback_name: &str,
    fallback_avatar: &str,
    nicknames: bool,
) -> VoiceMember {
    let known_name = known
        .map(|m| if nicknames { m.display() } else { &m.name })
        .filter(|n| !n.is_empty());
    let own_nick = if nicknames { &*state.nick } else { "" };
    let name: Text = match known_name {
        Some(name) => name.clone(),
        None => non_empty(own_nick)
            .or_else(|| non_empty(&state.name))
            .or_else(|| non_empty(fallback_name))
            .unwrap_or("Unknown user")
            .into(),
    };
    let avatar = known
        .map(|m| &*m.avatar)
        .and_then(non_empty)
        .or_else(|| non_empty(&state.avatar))
        .or_else(|| non_empty(fallback_avatar))
        .map(Into::into);
    VoiceMember {
        id: state.user_id.clone(),
        name,
        avatar,
        guild_id: guild.cloned(),
        guild_avatar: known
            .map(|m| &*m.guild_avatar)
            .and_then(non_empty)
            .map(Into::into),
        muted: state.muted,
        deafened: state.deafened,
        streaming: state.streaming,
    }
}
