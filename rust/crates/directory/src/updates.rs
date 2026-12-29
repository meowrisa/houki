//! The account's directory and the gateway events that keep it current.
//!
//! [`Directory::apply`] takes each dispatch and returns what the UI must refresh.
//! Member list events (`*_MEMBER_LIST_UPDATE`) go to
//! [`crate::roster::MemberPanel`] instead, because they depend on the subscription.

use crate::dms::{DirectChange, DirectRooms};
use crate::guild::GuildDirectory;
use crate::presence::PresenceStore;
use crate::ready::{ReadState, UserCache};
use crate::relationships::Relationships;
use crate::util::{has, non_empty, number};
use crate::voice::{VoiceIndex, participant};
use aaacord_types::json::Json;
use aaacord_types::{CustomEmoji, Id, Sticker, Text, User, VoiceMember};
use serde_json::Value;
use std::collections::{HashMap, HashSet};

const EMOJI_LIMIT: usize = 200;

/// Something the UI must refresh.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    ServerAdded(Id),
    /// `unavailable` keeps the entry (an outage); otherwise the user left, and
    /// saved tabs, stars and order for it can be forgotten.
    ServerRemoved {
        guild: Id,
        unavailable: bool,
    },
    /// Name, icon or system message settings.
    ServerInfo(Id),
    Emojis(Id),
    Stickers(Id),
    /// Recompute the guild's visible channels (which also refreshes its members):
    /// close rooms that vanished, stop calls or shares no longer permitted.
    Channels(Id),
    /// Member names, roles or avatars.
    Members(Id),
    MemberRemoved {
        guild: Id,
        user: Id,
    },
    /// Voice participants of a guild, or of private calls (`None`).
    Voice(Option<Id>),
    Presence(Id),
    /// The private conversation list or a title in it.
    DirectRooms,
    /// Move these conversations to the top (see [`crate::dms::promote`]).
    DirectPromoted(Vec<Id>),
    DirectRemoved(Id),
    Friends,
    ReadStates,
    Pins(Id),
}

/// A list without repeats, in the order the changes happened.
#[derive(Debug, Default)]
pub(crate) struct Changes(pub(crate) Vec<Change>);

impl Changes {
    pub(crate) fn push(&mut self, change: Change) {
        // Presence floods are the only large batches and need no de-duplication.
        if matches!(change, Change::Presence(_)) || !self.0.contains(&change) {
            self.0.push(change);
        }
    }
}

/// One server in the account.
#[derive(Debug)]
pub struct Server {
    pub id: Id,
    pub name: Text,
    pub icon: Text,
    /// -1 until Discord says.
    pub system_channel_flags: i32,
    pub emojis: Vec<CustomEmoji>,
    pub stickers: Vec<Sticker>,
    /// `None` until a payload with channels arrives, or during an outage.
    pub channels: Option<GuildDirectory>,
}

impl Server {
    fn new(id: Id, name: &str) -> Self {
        Self {
            id,
            name: name.into(),
            icon: "".into(),
            system_channel_flags: -1,
            emojis: Vec::new(),
            stickers: Vec::new(),
            channels: None,
        }
    }

    /// Name, icon, flags, emoji and stickers from a guild payload or its properties.
    pub(crate) fn read_info(&mut self, props: &Value, lists: &Value, changes: &mut Changes) {
        let before = (
            self.name.clone(),
            self.icon.clone(),
            self.system_channel_flags,
        );
        if let Some(name) = non_empty(props.str_("name")) {
            self.name = name.into();
        }
        if has(props, "icon") {
            self.icon = props.text("icon");
        }
        self.system_channel_flags =
            number(props, "system_channel_flags").unwrap_or(self.system_channel_flags);
        if before
            != (
                self.name.clone(),
                self.icon.clone(),
                self.system_channel_flags,
            )
        {
            changes.push(Change::ServerInfo(self.id.clone()));
        }
        if lists.field("emojis").is_array() {
            self.emojis = parse_emojis(lists);
            changes.push(Change::Emojis(self.id.clone()));
        }
        if lists.field("stickers").is_array() {
            self.stickers = parse_stickers(&self.id, &self.name, lists);
            changes.push(Change::Stickers(self.id.clone()));
        }
    }
}

/// A guild's `emojis` array.
pub fn parse_emojis(data: &Value) -> Vec<CustomEmoji> {
    data.list("emojis")
        .iter()
        .filter(|e| (2..=32).contains(&e.str_("name").chars().count()))
        .filter(|e| aaacord_types::is_snowflake(e.str_("id")))
        .map(|e| CustomEmoji {
            name: e.text("name"),
            id: e.str_("id").into(),
            animated: e.flag("animated"),
        })
        .take(EMOJI_LIMIT)
        .collect()
}

/// Printable text on one line, at most `max` characters.
fn clean(value: &str, max: usize) -> String {
    let printable: String = value
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect();
    let joined = printable.split_whitespace().collect::<Vec<_>>().join(" ");
    joined
        .chars()
        .take(max)
        .collect::<String>()
        .trim_end()
        .to_owned()
}

/// A guild's `stickers` array as its picker pack.
pub fn parse_stickers(guild: &Id, guild_name: &str, data: &Value) -> Vec<Sticker> {
    let pack: Text = match clean(guild_name, 100) {
        name if name.is_empty() => "Discord".into(),
        name => name.into(),
    };
    let mut seen = HashSet::new();
    data.list("stickers")
        .iter()
        .filter_map(|item| {
            let id = item.str_("id");
            let valid = aaacord_types::is_snowflake(id) && id.parse::<u64>().is_ok_and(|n| n > 0);
            if !valid || item.field("available").as_bool() == Some(false) || !seen.insert(id) {
                return None;
            }
            let mut tags: Vec<Text> = Vec::new();
            let mut unique = HashSet::new();
            for tag in item.str_("tags").split(',') {
                let tag = clean(tag, 32);
                if tags.len() < 16 && !tag.is_empty() && unique.insert(tag.to_lowercase()) {
                    tags.push(tag.into());
                }
            }
            let name = clean(item.str_("name"), 80);
            Some(Sticker {
                id: id.into(),
                name: if name.is_empty() {
                    "Sticker".into()
                } else {
                    name.into()
                },
                pack: pack.clone(),
                pack_id: guild.clone(),
                tags,
                format: number(item, "format_type").unwrap_or(1),
                local_path: "".into(),
            })
        })
        .collect()
}

/// Everything the gateway tells about the account's places and people.
#[derive(Debug, Default)]
pub struct Directory {
    pub(crate) me: Id,
    pub(crate) me_name: Text,
    pub(crate) me_avatar: Text,
    pub(crate) me_user: User,
    pub(crate) servers: Vec<Server>,
    pub(crate) index: HashMap<Id, usize>,
    /// READY's de-duplicated accounts, kept until READY_SUPPLEMENTAL.
    pub users: UserCache,
    pub direct: DirectRooms,
    pub voice: VoiceIndex,
    pub presence: PresenceStore,
    pub friends: Relationships,
    pub(crate) read_states: HashMap<Id, ReadState>,
    /// Guild ids in READY order, which positional arrays refer to.
    pub(crate) ready_guilds: Vec<Id>,
    /// DM ids READY listed, until the lazy list confirms the rest.
    pub(crate) ready_private: Option<HashSet<Id>>,
    pub(crate) ready_seen: bool,
}

impl Directory {
    pub fn new(self_id: impl Into<Id>) -> Self {
        Self {
            me: self_id.into(),
            ..Self::default()
        }
    }

    pub fn self_id(&self) -> &Id {
        &self.me
    }
    /// In READY order, then by arrival.
    pub fn servers(&self) -> &[Server] {
        &self.servers
    }
    pub fn server(&self, guild: &str) -> Option<&Server> {
        self.index.get(guild).map(|&i| &self.servers[i])
    }
    pub fn guild(&self, guild: &str) -> Option<&GuildDirectory> {
        self.server(guild)?.channels.as_ref()
    }
    pub fn guild_mut(&mut self, guild: &str) -> Option<&mut GuildDirectory> {
        let &i = self.index.get(guild)?;
        self.servers[i].channels.as_mut()
    }
    pub fn read_state(&self, channel: &str) -> Option<&ReadState> {
        self.read_states.get(channel)
    }
    /// The channel was marked read here.
    pub fn set_read(&mut self, channel: &str, message: &str) {
        self.read_states
            .entry(channel.into())
            .or_default()
            .last_message_id = message.into();
    }

    /// Who is in a voice channel. `guild` is `None` for a private call.
    pub fn voice_members(
        &self,
        guild: Option<&str>,
        channel: &str,
        nicknames: bool,
    ) -> Vec<VoiceMember> {
        let server = guild.and_then(|g| self.server(g));
        let room = self.direct.get(channel);
        self.voice
            .states(channel)
            .iter()
            .map(|state| {
                let user = &*state.user_id;
                let known = match server {
                    Some(server) => server.channels.as_ref().and_then(|d| d.find_member(user)),
                    None => room.and_then(|r| r.channel.recipients.iter().find(|m| *m.id == *user)),
                };
                let mine = user == &*self.me;
                // The member's own avatar may only be known from another server.
                let elsewhere = || {
                    self.servers
                        .iter()
                        .filter_map(|s| s.channels.as_ref()?.find_member(user))
                        .map(|m| &*m.avatar)
                        .find(|a| !a.is_empty())
                };
                let avatar = if mine && !self.me_avatar.is_empty() {
                    &*self.me_avatar
                } else if known.is_none_or(|m| m.avatar.is_empty()) {
                    elsewhere().unwrap_or("")
                } else {
                    ""
                };
                participant(
                    state,
                    server.map(|s| &s.id),
                    known,
                    if mine { &self.me_name } else { "" },
                    avatar,
                    nicknames,
                )
            })
            .collect()
    }

    pub(crate) fn ensure_server(&mut self, id: &Id, name: &str, changes: &mut Changes) -> usize {
        if let Some(&i) = self.index.get(id) {
            return i;
        }
        self.servers.push(Server::new(id.clone(), name));
        let i = self.servers.len() - 1;
        self.index.insert(id.clone(), i);
        changes.push(Change::ServerAdded(id.clone()));
        i
    }

    /// A server known from REST before the gateway described it.
    pub fn add_server(&mut self, guild: &str, name: &str) -> Option<Change> {
        let mut changes = Changes::default();
        self.ensure_server(&guild.into(), name, &mut changes);
        changes.0.pop()
    }

    /// Channels loaded outside the gateway, for a server READY sent without any.
    pub fn set_channels(&mut self, directory: GuildDirectory) -> Option<Change> {
        let guild = directory.guild_id().clone();
        let &i = self.index.get(&guild)?;
        self.servers[i].channels = Some(directory);
        Some(Change::Channels(guild))
    }

    /// Forgets a server: `unavailable` keeps the entry for when it comes back.
    pub fn remove_server(&mut self, guild: &str, unavailable: bool) -> Option<Change> {
        let &i = self.index.get(guild)?;
        let id = self.servers[i].id.clone();
        self.voice.clear_guild(Some(guild));
        if unavailable {
            self.servers[i].channels = None;
            self.servers[i].stickers.clear();
        } else {
            self.servers.remove(i);
            self.index = self
                .servers
                .iter()
                .enumerate()
                .map(|(i, s)| (s.id.clone(), i))
                .collect();
        }
        Some(Change::ServerRemoved {
            guild: id,
            unavailable,
        })
    }

    pub(crate) fn presence_event(&mut self, data: &Value, changes: &mut Changes) {
        if let Some(change) = self.presence.apply(data, None) {
            changes.push(Change::Presence(change.user));
            if let Some(evicted) = change.evicted {
                changes.push(Change::Presence(evicted));
            }
        }
    }

    /// Applies one voice state, merging its member into the guild directory.
    pub(crate) fn voice_state(&mut self, guild: Option<&str>, data: &Value) -> bool {
        if let Some(guild) = guild
            && data.field("member").is_object()
            && data.id("channel_id").is_some()
            && let Some(&i) = self.index.get(guild)
            && let Some(directory) = self.servers[i].channels.as_mut()
        {
            directory.member(data, &self.users);
        }
        self.voice.apply(guild, data).is_some()
    }

    /// Replaces a guild's voice states when `data.voice_states` is present.
    pub(crate) fn voice_snapshot(&mut self, guild: &str, data: &Value, changes: &mut Changes) {
        if !data.field("voice_states").is_array() {
            return;
        }
        self.voice.clear_guild(Some(guild));
        for state in data.list("voice_states") {
            self.voice_state(Some(guild), state);
        }
        changes.push(Change::Voice(Some(guild.into())));
    }

    /// Applies one gateway dispatch. Events this crate does not own return nothing.
    pub fn apply(&mut self, kind: &str, data: &Value) -> Vec<Change> {
        let mut changes = Changes::default();
        match kind {
            "READY" => self.ready(data, &mut changes),
            "READY_SUPPLEMENTAL" => self.ready_supplemental(data, &mut changes),
            "PASSIVE_UPDATE_V1" | "PASSIVE_UPDATE_V2" => {
                self.passive_update(kind, data, &mut changes)
            }
            "SESSIONS_REPLACE" => {
                self.sessions(data.as_array().map_or(&[][..], Vec::as_slice), &mut changes);
            }
            "PRESENCE_UPDATE" => self.presence_event(data, &mut changes),
            "VOICE_STATE_UPDATE" => self.voice_update(data, &mut changes),
            "CALL_CREATE" | "CALL_UPDATE" | "CALL_DELETE" => {
                self.call_event(kind, data, &mut changes);
            }
            "MESSAGE_CREATE" => self.direct_message(data, &mut changes),
            "CHANNEL_PINS_UPDATE" => {
                if let Some(channel) = data.id("channel_id") {
                    changes.push(Change::Pins(channel));
                }
            }
            _ if kind.starts_with("RELATIONSHIP_") => {
                if self.friends.apply(kind, data, &self.users) {
                    changes.push(Change::Friends);
                }
            }
            _ if kind.starts_with("GUILD_")
                || kind.starts_with("CHANNEL_")
                || kind.starts_with("THREAD_") =>
            {
                self.structure_event(kind, data, &mut changes);
            }
            _ => {}
        }
        changes.0
    }

    fn voice_update(&mut self, data: &Value, changes: &mut Changes) {
        match data.id("guild_id") {
            Some(guild) => {
                if self.index.contains_key(&guild) && self.voice_state(Some(&guild), data) {
                    changes.push(Change::Voice(Some(guild)));
                }
            }
            None => {
                // Only conversations we know can hold a private call.
                let known = data
                    .id("channel_id")
                    .is_none_or(|c| self.direct.get(&c).is_some());
                if known && self.voice.apply(None, data).is_some() {
                    changes.push(Change::Voice(None));
                }
            }
        }
    }

    fn call_event(&mut self, kind: &str, data: &Value, changes: &mut Changes) {
        let channel = data.str_("channel_id");
        if self.direct.get(channel).is_none() {
            return;
        }
        if kind == "CALL_DELETE" {
            self.voice.clear_channel(channel);
        } else if data.field("voice_states").is_array() {
            self.voice.clear_channel(channel);
            for state in data.list("voice_states") {
                let mut state = state.clone();
                if let Value::Object(map) = &mut state {
                    map.insert("channel_id".into(), channel.into());
                }
                self.voice.apply(None, &state);
            }
        }
        changes.push(Change::Voice(None));
    }

    fn direct_message(&mut self, data: &Value, changes: &mut Changes) {
        if data.id("guild_id").is_some() {
            return;
        }
        let channel = data.str_("channel_id");
        if self.direct.note_message(channel, data.str_("id"))
            && data.field("author").str_("id") != &*self.me
        {
            changes.push(Change::DirectPromoted(vec![channel.into()]));
        }
    }

    /// The guild a structural event is about, if any.
    fn event_guild(&self, kind: &str, data: &Value) -> Option<Id> {
        let own = matches!(kind, "GUILD_CREATE" | "GUILD_DELETE" | "GUILD_UPDATE");
        if let Some(id) = data.id(if own { "id" } else { "guild_id" }) {
            return Some(id);
        }
        if !matches!(kind, "THREAD_MEMBER_UPDATE" | "THREAD_MEMBERS_UPDATE") {
            return None;
        }
        let thread = non_empty(data.str_("id")).unwrap_or(data.str_("thread_id"));
        self.servers
            .iter()
            .find(|s| s.channels.as_ref().is_some_and(|d| d.is_thread(thread)))
            .map(|s| s.id.clone())
    }

    fn structure_event(&mut self, kind: &str, data: &Value, changes: &mut Changes) {
        let Some(guild) = self.event_guild(kind, data) else {
            if kind.starts_with("CHANNEL_") {
                self.direct_channel_event(kind, data, changes);
            }
            return;
        };
        match kind {
            "GUILD_DELETE" => {
                if let Some(change) = self.remove_server(&guild, data.flag("unavailable")) {
                    changes.push(change);
                }
                return;
            }
            "GUILD_CREATE" => {
                self.guild_create(&guild, data, changes);
                return;
            }
            _ => {}
        }
        let Some(&i) = self.index.get(&guild) else {
            return;
        };
        let server = &mut self.servers[i];
        match kind {
            "GUILD_STICKERS_UPDATE" => {
                if data.field("stickers").is_array() {
                    server.stickers = parse_stickers(&guild, &server.name, data);
                    changes.push(Change::Stickers(guild));
                }
                return;
            }
            "GUILD_EMOJIS_UPDATE" => {
                if data.field("emojis").is_array() {
                    server.emojis = parse_emojis(data);
                    changes.push(Change::Emojis(guild));
                }
                return;
            }
            "GUILD_UPDATE" => {
                let props = match data.field("properties") {
                    props @ Value::Object(_) => props,
                    _ => data,
                };
                server.read_info(props, data, changes);
            }
            _ => {}
        }
        let Some(directory) = server.channels.as_mut() else {
            return;
        };
        match kind {
            "GUILD_UPDATE" => {
                directory.update_owner(data.str_("owner_id"));
                directory.update_owner(data.field("properties").str_("owner_id"));
            }
            "CHANNEL_CREATE" | "CHANNEL_UPDATE" | "THREAD_CREATE" | "THREAD_UPDATE" => {
                directory.put(data);
            }
            "CHANNEL_DELETE" | "THREAD_DELETE" => directory.remove(data.str_("id")),
            "THREAD_LIST_SYNC" => directory.sync_threads(data),
            "THREAD_MEMBERS_UPDATE" => directory.apply_thread_members(data),
            "THREAD_MEMBER_UPDATE" => directory.apply_thread_member(data),
            "GUILD_MEMBERS_CHUNK" => {
                for member in data.list("members") {
                    directory.member(member, &self.users);
                }
                changes.push(Change::Members(guild));
                for presence in data.list("presences") {
                    self.presence_event(presence, changes);
                }
                return;
            }
            "GUILD_MEMBER_ADD" | "GUILD_MEMBER_UPDATE" => {
                directory.member(data, &self.users);
                let mine =
                    data.field("user").str_("id") == &*self.me || data.str_("user_id") == &*self.me;
                changes.push(if kind == "GUILD_MEMBER_UPDATE" && mine {
                    Change::Channels(guild)
                } else {
                    Change::Members(guild)
                });
                return;
            }
            "GUILD_MEMBER_REMOVE" => {
                let user = non_empty(data.str_("user_id")).unwrap_or(data.field("user").str_("id"));
                if user.is_empty() {
                    return;
                }
                directory.remove_member(user);
                changes.push(Change::MemberRemoved {
                    guild: guild.clone(),
                    user: user.into(),
                });
                changes.push(Change::Members(guild));
                return;
            }
            "GUILD_ROLE_CREATE" | "GUILD_ROLE_UPDATE" => directory.update_role(data.field("role")),
            "GUILD_ROLE_DELETE" => directory.delete_role(data.str_("role_id")),
            _ => return,
        }
        changes.push(Change::Channels(guild));
    }

    fn guild_create(&mut self, guild: &Id, data: &Value, changes: &mut Changes) {
        if data.flag("unavailable") {
            return;
        }
        let props = match data.field("properties") {
            props @ Value::Object(_) => props,
            _ => data,
        };
        let i = self.ensure_server(guild, props.str_("name"), changes);
        self.servers[i].read_info(props, data, changes);
        if data.field("channels").is_array() {
            self.servers[i].channels =
                Some(GuildDirectory::snapshot(data, &self.me, &self.users, &[]));
            changes.push(Change::Channels(guild.clone()));
        }
        self.voice_snapshot(guild, data, changes);
        for presence in data.list("presences") {
            self.presence_event(presence, changes);
        }
    }

    fn direct_channel_event(&mut self, kind: &str, data: &Value, changes: &mut Changes) {
        match self.direct.apply(kind, data, &self.me, &self.users) {
            Some(DirectChange::Created(id)) => {
                changes.push(Change::DirectRooms);
                changes.push(Change::DirectPromoted(vec![id]));
            }
            Some(DirectChange::Updated(_)) => changes.push(Change::DirectRooms),
            Some(DirectChange::Removed(id)) => {
                self.voice.clear_channel(&id);
                changes.push(Change::DirectRemoved(id));
                changes.push(Change::DirectRooms);
            }
            None => {}
        }
    }
}
