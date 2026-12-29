//! `READY`, `READY_SUPPLEMENTAL` and passive updates.
//!
//! READY de-duplicates user objects across guilds and lists members separately, by
//! guild position (`merged_members`). Guild names sit in `properties`.

use crate::guild::GuildDirectory;
use crate::relationships::parse_user;
use crate::updates::{Change, Changes, Directory};
use crate::util::{count, non_empty};
use aaacord_types::json::Json;
use aaacord_types::{Id, Text, User};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CachedUser {
    /// Display name.
    pub name: Text,
    pub handle: Text,
    pub avatar: Text,
    pub bot: bool,
}

/// Accounts by id, for payloads that refer to users by id only.
#[derive(Clone, Debug, Default)]
pub struct UserCache(HashMap<Id, CachedUser>);

impl UserCache {
    pub fn get(&self, id: &str) -> Option<&CachedUser> {
        self.0.get(id)
    }
    pub fn len(&self) -> usize {
        self.0.len()
    }
    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
    pub fn clear(&mut self) {
        self.0.clear();
    }
    /// Caches a user object that has an id and a name.
    pub fn insert(&mut self, user: &Value) {
        let (Some(id), name) = (user.id("id"), user.display_name()) else {
            return;
        };
        if name.is_empty() {
            return;
        }
        self.0.insert(
            id,
            CachedUser {
                name: name.into(),
                handle: user.text("username"),
                avatar: user.text("avatar"),
                bot: user.flag("bot"),
            },
        );
    }
    fn index(&mut self, data: &Value) {
        for user in data.list("users") {
            self.insert(user);
        }
        self.insert(data.field("user"));
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ReadState {
    /// Empty when never read.
    pub last_message_id: Id,
    pub mention_count: u32,
}

/// `read_state` is a plain array, or `{entries: […]}` with versioned read states.
fn read_state_rows(data: &Value) -> Option<&[Value]> {
    let field = data.field("read_state");
    if field.is_array() {
        return Some(data.list("read_state"));
    }
    field
        .field("entries")
        .is_array()
        .then(|| field.list("entries"))
}

/// Every presence object in `READY`, `READY_SUPPLEMENTAL` or a guild payload.
pub fn presences(data: &Value) -> impl Iterator<Item = &Value> {
    let merged = data.field("merged_presences");
    data.list("presences")
        .iter()
        .chain(merged.list("friends"))
        .chain(data.list("guilds").iter().flat_map(|g| g.list("presences")))
        .chain(
            merged
                .list("guilds")
                .iter()
                .filter_map(Value::as_array)
                .flatten(),
        )
}

/// Non-empty user ids from `removed_voice_states`, accepting bare strings or `{ "user_id": ... }`.
fn removed_voice_users(data: &Value) -> Vec<Id> {
    data.list("removed_voice_states")
        .iter()
        .filter_map(|item| {
            item.as_str()
                .and_then(non_empty)
                .map(Into::into)
                .or_else(|| item.id("user_id"))
        })
        .collect()
}

/// The rows of one guild in a positional array of arrays.
fn at(arrays: &[Value], index: usize) -> &[Value] {
    arrays
        .get(index)
        .and_then(Value::as_array)
        .map_or(&[], Vec::as_slice)
}

impl Directory {
    /// This account as READY described it.
    pub fn own_user(&self) -> &User {
        &self.me_user
    }

    /// Where else this account is signed in, which is how its own status and activities
    /// arrive: nobody is sent a presence of their own.
    pub(crate) fn sessions(&mut self, rows: &[Value], changes: &mut Changes) {
        let merged = rows.iter().find(|row| row.str_("session_id") == "all");
        let shown = merged.or_else(|| {
            let busy = |row: &&Value| !row.list("activities").is_empty();
            rows.iter().find(busy).or(rows.first())
        });
        let Some(shown) = shown.filter(|_| !self.me.is_empty()) else {
            return;
        };
        let clients: serde_json::Map<String, Value> = rows
            .iter()
            .filter(|row| row.str_("session_id") != "all")
            .map(|row| {
                let client = row.field("client_info").str_("client");
                (client.to_owned(), row.str_("status").into())
            })
            .filter(|(client, _)| !client.is_empty())
            .collect();
        let presence = serde_json::json!({
            "user_id": &*self.me,
            "status": shown.str_("status"),
            "activities": shown.field("activities"),
            "client_status": clients,
        });
        self.presence_event(&presence, changes);
    }

    fn load_read_states(&mut self, data: &Value, replace: bool, changes: &mut Changes) {
        if replace {
            self.read_states.clear();
        }
        for state in read_state_rows(data).unwrap_or_default() {
            // Entries of other types describe events and settings, not channels.
            if state.int("read_state_type").unwrap_or(0) != 0 {
                continue;
            }
            let Some(channel) = state.id("id").or_else(|| state.id("channel_id")) else {
                continue;
            };
            self.read_states.insert(
                channel,
                ReadState {
                    last_message_id: state.str_("last_message_id").into(),
                    mention_count: count(state, "mention_count").unwrap_or(0),
                },
            );
        }
        changes.push(Change::ReadStates);
    }

    pub(crate) fn ready(&mut self, data: &Value, changes: &mut Changes) {
        let initial = !self.ready_seen;
        self.ready_seen = true;
        let me = data.field("user");
        if let Some(id) = me.id("id") {
            self.me = id;
            self.me_name = me.display_name().into();
            self.me_avatar = me.text("avatar");
            self.me_user = parse_user(me);
        }
        // A new session knows nothing about who was where.
        self.presence.clear();
        self.voice.clear();
        self.users.clear();
        if initial || read_state_rows(data).is_some() {
            self.load_read_states(data, true, changes);
        }
        self.ready_private = data.field("private_channels").is_array().then(|| {
            data.list("private_channels")
                .iter()
                .filter(|dm| matches!(dm.int("type"), Some(1 | 3)))
                .filter_map(|dm| dm.id("id"))
                .collect()
        });
        let guilds = data.list("guilds");
        self.ready_guilds = guilds.iter().map(|g| g.str_("id").into()).collect();
        self.users.index(data);
        self.sessions(data.list("sessions"), changes);
        let merged = data.list("merged_members");

        let added = self
            .direct
            .merge(data.list("private_channels"), &self.me, &self.users);
        if !data.list("private_channels").is_empty() {
            changes.push(Change::DirectRooms);
        }
        if !added.is_empty() {
            changes.push(Change::DirectPromoted(added));
        }
        if data.field("relationships").is_array() {
            self.friends
                .replace(data.list("relationships"), &self.users);
            changes.push(Change::Friends);
        }

        self.servers.reserve(guilds.len());
        self.index.reserve(guilds.len());
        for (i, guild) in guilds.iter().enumerate() {
            let Some(id) = guild.id("id").filter(|_| !guild.flag("unavailable")) else {
                continue;
            };
            let props = match guild.field("properties") {
                props @ Value::Object(_) => props,
                _ => guild,
            };
            let at_index = self.ensure_server(&id, props.str_("name"), changes);
            let server = &mut self.servers[at_index];
            server.read_info(props, guild, changes);
            let rows = at(merged, i);
            match &mut server.channels {
                Some(directory) if !guild.field("channels").is_array() => {
                    directory.update_owner(props.str_("owner_id"));
                    for role in guild.list("roles") {
                        directory.update_role(role);
                    }
                    for member in rows.iter().chain(guild.list("members")) {
                        directory.member(member, &self.users);
                    }
                }
                slot => {
                    *slot = Some(GuildDirectory::snapshot(guild, &self.me, &self.users, rows));
                }
            }
            // Without a channel list the visible channels are still unknown.
            if guild.field("channels").is_array() {
                changes.push(Change::Channels(id.clone()));
            } else {
                changes.push(Change::Members(id.clone()));
            }
            self.voice_snapshot(&id, guild, changes);
        }
        for presence in presences(data) {
            self.presence_event(presence, changes);
        }
    }

    pub(crate) fn ready_supplemental(&mut self, data: &Value, changes: &mut Changes) {
        self.users.index(data);
        if read_state_rows(data).is_some() {
            self.load_read_states(data, false, changes);
        }
        let guilds = data.list("guilds");
        let merged = data.list("merged_members");
        let member_count = if self.ready_guilds.is_empty() {
            merged.len()
        } else {
            self.ready_guilds.len().min(merged.len())
        };
        for i in 0..member_count {
            let id = if self.ready_guilds.is_empty() {
                guilds
                    .get(i)
                    .and_then(|g| g.id("id").or_else(|| g.id("guild_id")))
            } else {
                self.ready_guilds.get(i).cloned()
            };
            let Some(id) = id else {
                continue;
            };
            let Some(&at_index) = self.index.get(&id) else {
                continue;
            };
            let rows = at(merged, i);
            if let Some(directory) = self.servers[at_index].channels.as_mut() {
                for member in rows {
                    directory.member(member, &self.users);
                }
                if !rows.is_empty() {
                    changes.push(Change::Members(id));
                }
            }
        }
        for (i, guild) in guilds.iter().enumerate() {
            let Some(id) = guild
                .id("id")
                .or_else(|| guild.id("guild_id"))
                .or_else(|| self.ready_guilds.get(i).cloned())
            else {
                continue;
            };
            if !self.index.contains_key(&id) {
                continue;
            }
            self.voice_snapshot(&id, guild, changes);
        }

        let lazy = data.list("lazy_private_channels");
        if !self.direct.merge(lazy, &self.me, &self.users).is_empty() {
            changes.push(Change::DirectRooms);
        }
        // READY plus the lazy list is the whole inbox; anything else is stale.
        if let Some(mut keep) = self.ready_private.take() {
            keep.extend(lazy.iter().filter_map(|dm| dm.id("id")));
            let removed = self.direct.retain(|id| keep.contains(id));
            if !removed.is_empty() {
                changes.push(Change::DirectRooms);
            }
            for id in removed {
                changes.push(Change::DirectRemoved(id));
            }
        }

        let mut seen = HashSet::new();
        for state in data.list("voice_states") {
            let Some(guild) = state.id("guild_id").filter(|g| self.index.contains_key(g)) else {
                continue;
            };
            self.voice_state(Some(&guild), state);
            if seen.insert(guild.clone()) {
                changes.push(Change::Voice(Some(guild)));
            }
        }
        for presence in presences(data) {
            self.presence_event(presence, changes);
        }
        self.users.clear();
    }

    pub(crate) fn passive_update(&mut self, kind: &str, data: &Value, changes: &mut Changes) {
        let Some(&i) = data.id("guild_id").and_then(|g| self.index.get(&g)) else {
            return;
        };
        let guild = self.servers[i].id.clone();
        if let Some(directory) = self.servers[i].channels.as_mut() {
            let mut changed = false;
            for member in data
                .list("members")
                .iter()
                .chain(data.list("updated_members"))
            {
                changed |= directory.member(member, &self.users).is_some();
            }
            if changed {
                let me = &*self.me;
                let mine = data
                    .list("members")
                    .iter()
                    .chain(data.list("updated_members"))
                    .any(|m| {
                        non_empty(m.str_("user_id")).unwrap_or(m.field("user").str_("id")) == me
                    });
                changes.push(if mine {
                    Change::Channels(guild.clone())
                } else {
                    Change::Members(guild.clone())
                });
            }
        }
        let is_v2 = kind == "PASSIVE_UPDATE_V2"
            || data.field("updated_voice_states").is_array()
            || data.field("removed_voice_states").is_array();
        if !is_v2 && data.field("voice_states").is_array() {
            self.voice_snapshot(&guild, data, changes);
            return;
        }
        let mut voice = false;
        for state in data.list("updated_voice_states") {
            voice |= self.voice_state(Some(&guild), state);
        }
        for user in removed_voice_users(data) {
            voice |= self.voice.remove(Some(&guild), &user);
        }
        if voice {
            changes.push(Change::Voice(Some(guild)));
        }
    }
}
