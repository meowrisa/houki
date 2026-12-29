//! One guild's navigation data and permission resolution.
//!
//! Only the fields needed for navigation and permissions are copied out of the
//! payloads; no JSON is retained. Unknown permissions (the signed-in member or
//! the `@everyone` role has not arrived) keep text channels usable but grant
//! nothing that must be proven, such as voice, uploads or reactions.

use crate::ready::UserCache;
use crate::threads;
use crate::util::{count, has, non_empty, number, parse_time, strings, text};
use aaacord_types::json::Json;
use aaacord_types::{
    Access, Channel, ForumInfo, ForumTag, Id, Member, Role, RoomKind, Text, ThreadInfo,
    compare_ids, is_snowflake,
};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering as Atomic};

/// Discord permission bits used by the client.
pub mod bits {
    pub const CREATE_INVITE: u64 = 1;
    pub const ADMINISTRATOR: u64 = 1 << 3;
    pub const MANAGE_GUILD: u64 = 1 << 5;
    pub const ADD_REACTIONS: u64 = 1 << 6;
    pub const STREAM: u64 = 1 << 9;
    pub const VIEW_CHANNEL: u64 = 1 << 10;
    pub const SEND_MESSAGES: u64 = 1 << 11;
    pub const ATTACH_FILES: u64 = 1 << 15;
    pub const READ_HISTORY: u64 = 1 << 16;
    pub const MENTION_EVERYONE: u64 = 1 << 17;
    pub const CONNECT: u64 = 1 << 20;
    pub const SPEAK: u64 = 1 << 21;
    pub const CREATE_PUBLIC_THREADS: u64 = 1 << 35;
    pub const CREATE_PRIVATE_THREADS: u64 = 1 << 36;
    pub const SEND_IN_THREADS: u64 = 1 << 38;
    pub const SEND_VOICE_MESSAGES: u64 = 1 << 46;
    pub const PIN_MESSAGES: u64 = 1 << 51;
}

static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Debug)]
struct Overwrite {
    id: Id,
    kind: i32,
    allow: u64,
    deny: u64,
}

#[derive(Clone, Debug, Default)]
struct Entry {
    id: Id,
    kind: i32,
    parent: Text,
    position: i32,
    name: Text,
    topic: Text,
    last: Text,
    rules: Vec<Overwrite>,
    archived: bool,
    locked: bool,
    joined: bool,
    owner_id: Text,
    message_count: u32,
    member_count: u32,
    applied_tags: Vec<Id>,
    auto_archive: u32,
    archived_at: Option<DateTime<Utc>>,
    tags: Vec<ForumTag>,
    sort_order: i32,
    forum_layout: i32,
}

impl Entry {
    fn is_thread(&self) -> bool {
        matches!(self.kind, 10..=12)
    }
    fn is_forum(&self) -> bool {
        matches!(self.kind, 15 | 16)
    }
    fn room_kind(&self) -> Option<RoomKind> {
        Some(match self.kind {
            0 => RoomKind::Text,
            2 => RoomKind::Voice,
            5 => RoomKind::Announcement,
            10..=12 => RoomKind::Thread,
            13 => RoomKind::Stage,
            15 => RoomKind::Forum,
            16 => RoomKind::MediaForum,
            _ => return None,
        })
    }
    fn thread_info(&self) -> ThreadInfo {
        ThreadInfo {
            owner_id: self.owner_id.clone(),
            archived: self.archived,
            locked: self.locked,
            joined: self.joined,
            private: self.kind == 12,
            announcement: self.kind == 10,
            auto_archive_minutes: self.auto_archive,
            archived_at: self.archived_at,
            message_count: self.message_count,
            member_count: self.member_count,
            applied_tags: self.applied_tags.clone(),
        }
    }
}

/// Navigation data for one guild, seen by one signed-in user.
#[derive(Clone, Debug)]
pub struct GuildDirectory {
    guild: Id,
    me: Id,
    instance: u64,
    entries: HashMap<Id, Entry>,
    permissions: HashMap<Id, u64>,
    self_roles: HashSet<Id>,
    members: HashMap<Id, Member>,
    roles: HashMap<Id, Role>,
    owner: bool,
    member_known: bool,
    timeout: Option<DateTime<Utc>>,
}

impl GuildDirectory {
    pub fn new(guild: impl Into<Id>, self_id: impl Into<Id>) -> Self {
        Self {
            guild: guild.into(),
            me: self_id.into(),
            instance: NEXT_INSTANCE.fetch_add(1, Atomic::Relaxed),
            entries: HashMap::new(),
            permissions: HashMap::new(),
            self_roles: HashSet::new(),
            members: HashMap::new(),
            roles: HashMap::new(),
            owner: false,
            member_known: false,
            timeout: None,
        }
    }

    /// Builds a directory from a guild payload (`GUILD_CREATE` or a `READY.guilds`
    /// entry). `merged` holds that guild's `READY.merged_members` rows.
    pub fn snapshot(data: &Value, self_id: &str, users: &UserCache, merged: &[Value]) -> Self {
        let mut result = Self::new(data.str_("id"), self_id);
        result.owner = !self_id.is_empty()
            && (data.str_("owner_id") == self_id
                || data.field("properties").str_("owner_id") == self_id);
        for role in data.list("roles") {
            result.update_role(role);
        }
        for member in data.list("members").iter().chain(merged) {
            result.member(member, users);
        }
        result.entries.reserve(data.list("channels").len());
        for channel in data.list("channels").iter().chain(data.list("threads")) {
            result.put(channel);
        }
        result
    }

    pub fn guild_id(&self) -> &Id {
        &self.guild
    }
    pub fn self_id(&self) -> &Id {
        &self.me
    }
    /// Changes whenever a directory is rebuilt, so cached member lists can be dropped.
    pub fn instance(&self) -> u64 {
        self.instance
    }

    // Members and roles

    /// Merges a member-shaped payload (guild member, thread member, voice state or
    /// member-list row) and returns the user id. Missing fields keep old values.
    pub fn member(&mut self, data: &Value, users: &UserCache) -> Option<Id> {
        // Thread membership and voice states can carry the id outside the guild member.
        let outer_id = data.str_("user_id");
        let outer_user = data.field("presence").field("user");
        let data = match data.field("member") {
            inner @ Value::Object(_) => inner,
            _ => data,
        };
        let mut user = data.field("user");
        if !user.is_object() || user.str_("id").is_empty() || user.str_("username").is_empty() {
            let mut fallback = data.field("presence").field("user");
            if !fallback.is_object() || fallback.str_("username").is_empty() {
                fallback = outer_user;
            }
            if fallback.is_object()
                && (!fallback.str_("id").is_empty() || !fallback.str_("username").is_empty())
            {
                user = fallback;
            }
        }
        let id: Id = non_empty(user.str_("id"))
            .or_else(|| non_empty(data.str_("user_id")))
            .or_else(|| non_empty(outer_id))?
            .into();

        let old = self.members.get(&id);
        let known = match old {
            Some(old) if !old.name.is_empty() => None,
            _ => users.get(&id),
        };
        let handle: Text = non_empty(user.str_("username"))
            .map(text)
            .or_else(|| known.map(|k| k.handle.clone()))
            .or_else(|| old.map(|o| o.handle.clone()))
            .unwrap_or_else(|| "".into());
        let mut name: Text = if has(user, "global_name") {
            user.display_name().into()
        } else if let Some(known) = known {
            known.name.clone()
        } else {
            match old {
                Some(old) if old.name != old.handle => old.name.clone(),
                _ => handle.clone(),
            }
        };
        if name.is_empty() {
            name = handle.clone();
        }
        let avatar: Text = if has(user, "avatar") {
            user.text("avatar")
        } else {
            known
                .map(|k| k.avatar.clone())
                .or_else(|| old.map(|o| o.avatar.clone()))
                .unwrap_or_else(|| "".into())
        };
        let nick: Text = if has(data, "nick") {
            data.text("nick")
        } else {
            old.map_or_else(|| "".into(), |o| o.nick.clone())
        };
        let bot = if has(user, "bot") {
            user.flag("bot")
        } else {
            known
                .map(|k| k.bot)
                .or_else(|| old.map(|o| o.bot))
                .unwrap_or(false)
        };
        let has_roles = data.field("roles").is_array();
        let roles = if has_roles {
            strings(data, "roles")
        } else {
            old.map(|o| o.roles.clone()).unwrap_or_default()
        };
        let guild_avatar = if has(data, "avatar") {
            data.text("avatar")
        } else {
            old.map_or_else(|| "".into(), |o| o.guild_avatar.clone())
        };
        if id == self.me {
            if has_roles {
                self.self_roles = roles.iter().cloned().collect();
                self.member_known = true;
            }
            if has(data, "communication_disabled_until") {
                self.timeout = parse_time(data.str_("communication_disabled_until"));
            }
        }
        self.members.insert(
            id.clone(),
            Member {
                id: id.clone(),
                name,
                handle,
                nick,
                avatar,
                guild_avatar,
                roles,
                bot,
            },
        );
        Some(id)
    }

    pub fn remove_member(&mut self, id: &str) {
        self.members.remove(id);
        if id == &*self.me {
            self.self_roles.clear();
            self.member_known = false;
        }
    }

    pub fn includes(&self, user: &str) -> bool {
        self.members.contains_key(user)
    }
    pub fn find_member(&self, user: &str) -> Option<&Member> {
        self.members.get(user)
    }
    /// Unordered.
    pub fn members(&self) -> impl Iterator<Item = &Member> {
        self.members.values()
    }
    pub fn role(&self, id: &str) -> Option<&Role> {
        self.roles.get(id)
    }
    /// Unordered.
    pub fn roles(&self) -> impl Iterator<Item = &Role> {
        self.roles.values()
    }

    pub fn has_self_role(&self, id: &str) -> bool {
        self.self_roles.contains(id)
            || self
                .members
                .get(&self.me)
                .is_some_and(|m| m.roles.iter().any(|r| &**r == id))
    }

    /// The colour of the member's highest coloured role; 0 means none.
    pub fn name_color(&self, member: &Member) -> u32 {
        member
            .roles
            .iter()
            .filter_map(|id| self.roles.get(id))
            .filter(|role| role.color > 0)
            .max_by(|a, b| {
                a.position
                    .cmp(&b.position)
                    .then_with(|| compare_ids(&b.id, &a.id))
            })
            .map_or(0, |role| role.color)
    }

    /// Applies a full or partial role object.
    pub fn update_role(&mut self, data: &Value) {
        let Some(id) = data.id("id") else { return };
        if has(data, "permissions") {
            self.permissions
                .insert(id.clone(), data.bits("permissions").unwrap_or(0));
        }
        let old = self.roles.get(&id);
        let keep = |key: &str, previous: Option<&Text>| {
            if has(data, key) {
                data.text(key)
            } else {
                previous.cloned().unwrap_or_else(|| "".into())
            }
        };
        let flag = |key: &str, previous: Option<bool>| {
            if has(data, key) {
                data.flag(key)
            } else {
                previous.unwrap_or(false)
            }
        };
        let rgb = |v: &Value| v.as_i64().and_then(|n| u32::try_from(n).ok()).unwrap_or(0);
        let color = if let Some(primary) = data.field("colors").get("primary_color") {
            rgb(primary)
        } else if let Some(legacy) = data.get("color") {
            rgb(legacy)
        } else {
            old.map_or(0, |r| r.color)
        };
        let role = Role {
            id: id.clone(),
            name: keep("name", old.map(|r| &r.name)),
            position: number(data, "position").unwrap_or_else(|| old.map_or(0, |r| r.position)),
            color,
            hoist: flag("hoist", old.map(|r| r.hoist)),
            mentionable: flag("mentionable", old.map(|r| r.mentionable)),
            icon: keep("icon", old.map(|r| &r.icon)),
            unicode_emoji: keep("unicode_emoji", old.map(|r| &r.unicode_emoji)),
        };
        self.roles.insert(id, role);
    }

    pub fn delete_role(&mut self, id: &str) {
        self.permissions.remove(id);
        self.roles.remove(id);
        self.self_roles.remove(id);
        for entry in self.entries.values_mut() {
            entry
                .rules
                .retain(|rule| !(rule.kind == 0 && &*rule.id == id));
        }
    }

    // Ownership and invites

    /// Ignores an empty id, which partial guild updates send.
    pub fn update_owner(&mut self, owner_id: &str) {
        if !owner_id.is_empty() {
            self.owner = owner_id == &*self.me;
        }
    }
    pub fn is_owner(&self) -> bool {
        self.owner
    }
    pub fn timed_out(&self, now: DateTime<Utc>) -> bool {
        self.timeout.is_some_and(|until| until > now)
    }
    /// Whether invites may be revoked.
    pub fn can_manage_invites(&self, now: DateTime<Utc>) -> bool {
        !self.timed_out(now) && self.base().unwrap_or(0) & bits::MANAGE_GUILD != 0
    }
    /// Whether an invite may be created for this channel. Unknown permissions mean no.
    pub fn can_invite(&self, channel: &str, now: DateTime<Utc>) -> bool {
        const NEEDED: u64 = bits::VIEW_CHANNEL | bits::CREATE_INVITE;
        self.entries.get(channel).is_some_and(|entry| {
            matches!(entry.kind, 0 | 2 | 5 | 13)
                && self.effective(entry, self.base(), now).unwrap_or(0) & NEEDED == NEEDED
        })
    }

    // Channels and threads

    /// Applies a full or partial channel or thread object. Ids must be snowflakes.
    pub fn put(&mut self, item: &Value) {
        let id = item.str_("id");
        if !is_snowflake(id) {
            return;
        }
        let mut entry = self.entries.remove(id).unwrap_or_else(|| Entry {
            id: id.into(),
            kind: -1,
            auto_archive: 1440,
            ..Entry::default()
        });
        entry.kind = number(item, "type").unwrap_or(entry.kind);
        if has(item, "permission_overwrites") {
            entry.rules = item
                .list("permission_overwrites")
                .iter()
                .map(|row| Overwrite {
                    id: row.str_("id").into(),
                    kind: number(row, "type").unwrap_or(0),
                    allow: row.bits("allow").unwrap_or(0),
                    deny: row.bits("deny").unwrap_or(0),
                })
                .collect();
        }
        for (key, target) in [
            ("parent_id", &mut entry.parent),
            ("name", &mut entry.name),
            ("topic", &mut entry.topic),
            ("last_message_id", &mut entry.last),
            ("owner_id", &mut entry.owner_id),
        ] {
            if has(item, key) {
                *target = item.text(key);
            }
        }
        entry.position = number(item, "position").unwrap_or(entry.position);
        let meta = item.field("thread_metadata");
        if meta.is_object() {
            if has(meta, "archived") {
                entry.archived = meta.flag("archived");
            }
            if has(meta, "locked") {
                entry.locked = meta.flag("locked");
            }
            entry.auto_archive = count(meta, "auto_archive_duration").unwrap_or(entry.auto_archive);
            if has(meta, "archive_timestamp") {
                entry.archived_at = parse_time(meta.str_("archive_timestamp"));
            }
        }
        if entry.is_thread()
            && let Some(member) = item.get("thread_member").or_else(|| item.get("member"))
        {
            entry.joined = member.is_object();
        }
        if has(item, "message_count") {
            entry.message_count = count(item, "message_count").unwrap_or(0);
        }
        if has(item, "member_count") {
            entry.member_count = count(item, "member_count").unwrap_or(0);
        }
        if has(item, "applied_tags") {
            entry.applied_tags = strings(item, "applied_tags");
        }
        if entry.is_forum() {
            if has(item, "available_tags") {
                entry.tags = threads::parse_tags(item);
            }
            if has(item, "default_sort_order") {
                entry.sort_order = number(item, "default_sort_order").unwrap_or(0);
            }
            if has(item, "default_forum_layout") {
                entry.forum_layout = number(item, "default_forum_layout").unwrap_or(0);
            }
        }
        self.entries.insert(entry.id.clone(), entry);
    }

    /// Stores a thread obtained over REST (see [`threads::parse_thread`]).
    pub fn put_thread(&mut self, thread: &Channel) {
        let Some(info) = &thread.thread else { return };
        if !is_snowflake(&thread.id) {
            return;
        }
        let old = self.entries.get(&thread.id);
        let parent: Text = thread.parent_id.clone().unwrap_or_else(|| "".into());
        let kind = if info.private {
            12
        } else if let Some(old) = old.filter(|o| o.is_thread()) {
            old.kind
        } else if self.entries.get(&parent).is_some_and(|p| p.kind == 5) {
            10
        } else {
            11
        };
        let entry = Entry {
            id: thread.id.clone(),
            kind,
            parent,
            position: old.map_or(0, |o| o.position),
            name: thread.name.clone(),
            topic: old.map_or_else(|| "".into(), |o| o.topic.clone()),
            last: thread.last_id.clone().unwrap_or_else(|| "".into()),
            rules: old.map(|o| o.rules.clone()).unwrap_or_default(),
            owner_id: info.owner_id.clone(),
            message_count: info.message_count,
            member_count: info.member_count,
            applied_tags: info.applied_tags.clone(),
            archived: info.archived,
            locked: info.locked,
            auto_archive: info.auto_archive_minutes,
            archived_at: info.archived_at,
            joined: info.joined,
            ..Entry::default()
        };
        self.entries.insert(entry.id.clone(), entry);
    }

    /// Removes a channel and any threads under it.
    pub fn remove(&mut self, id: &str) {
        self.entries.remove(id);
        self.entries
            .retain(|_, e| !(e.is_thread() && &*e.parent == id));
    }

    /// `THREAD_LIST_SYNC`: replaces the active threads of the listed parents
    /// (all parents when none are listed). Archived threads stay.
    pub fn sync_threads(&mut self, data: &Value) {
        let synced: HashSet<&str> = data
            .list("channel_ids")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        self.entries.retain(|_, e| {
            !(e.is_thread() && !e.archived && (synced.is_empty() || synced.contains(&*e.parent)))
        });
        for thread in data.list("threads") {
            self.put(thread);
        }
        for member in data.list("members") {
            self.apply_thread_member(member);
        }
    }

    pub fn set_thread_joined(&mut self, id: &str, joined: bool) {
        if let Some(entry) = self.entries.get_mut(id).filter(|e| e.is_thread()) {
            entry.joined = joined;
        }
    }

    /// `THREAD_MEMBERS_UPDATE`.
    pub fn apply_thread_members(&mut self, data: &Value) {
        let id = non_empty(data.str_("id")).unwrap_or(data.str_("thread_id"));
        let me = &*self.me;
        let Some(entry) = self.entries.get_mut(id).filter(|e| e.is_thread()) else {
            return;
        };
        if has(data, "member_count") {
            entry.member_count = count(data, "member_count").unwrap_or(0);
        }
        if data
            .list("removed_member_ids")
            .iter()
            .any(|v| v.as_str() == Some(me))
        {
            entry.joined = false;
        }
        if data
            .list("added_members")
            .iter()
            .any(|v| v.str_("user_id") == me)
        {
            entry.joined = true;
        }
    }

    /// `THREAD_MEMBER_UPDATE`, which concerns the signed-in user.
    pub fn apply_thread_member(&mut self, data: &Value) {
        let id = non_empty(data.str_("id")).unwrap_or(data.str_("thread_id"));
        let user = data.str_("user_id");
        if !user.is_empty() && user != &*self.me {
            return;
        }
        self.set_thread_joined(id, true);
    }

    pub fn contains_channel(&self, id: &str) -> bool {
        self.entries.contains_key(id)
    }
    pub fn is_forum(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(Entry::is_forum)
    }
    pub fn is_thread(&self, id: &str) -> bool {
        self.entries.get(id).is_some_and(Entry::is_thread)
    }
    /// Discord's numeric channel type.
    pub fn discord_type(&self, id: &str) -> Option<i32> {
        self.entries.get(id).map(|e| e.kind)
    }

    // Permissions

    fn base(&self) -> Option<u64> {
        if self.owner {
            return Some(u64::MAX);
        }
        if !self.member_known {
            return None;
        }
        let mut value = *self.permissions.get(&self.guild)?;
        for role in &self.self_roles {
            value |= self.permissions.get(role).copied().unwrap_or(0);
        }
        Some(if value & bits::ADMINISTRATOR != 0 {
            u64::MAX
        } else {
            value
        })
    }

    fn effective(&self, entry: &Entry, base: Option<u64>, now: DateTime<Utc>) -> Option<u64> {
        let mut value = base?;
        if value == u64::MAX {
            return Some(value);
        }
        let (mut role_allow, mut role_deny, mut self_allow, mut self_deny) = (0, 0, 0, 0);
        for rule in &entry.rules {
            if rule.kind == 0 && rule.id == self.guild {
                value = value & !rule.deny | rule.allow;
            } else if rule.kind == 0 && self.self_roles.contains(&rule.id) {
                role_allow |= rule.allow;
                role_deny |= rule.deny;
            } else if rule.kind == 1 && rule.id == self.me {
                self_allow |= rule.allow;
                self_deny |= rule.deny;
            }
        }
        value = (value & !role_deny | role_allow) & !self_deny | self_allow;
        if self.timed_out(now) {
            value &= bits::VIEW_CHANNEL | bits::READ_HISTORY;
        }
        Some(value)
    }

    /// The channel whose overwrites apply: threads inherit from their parent.
    fn root<'a>(&'a self, entry: &'a Entry) -> Option<&'a Entry> {
        if !entry.is_thread() {
            return Some(entry);
        }
        self.entries.get(&entry.parent).filter(|p| !p.is_thread())
    }

    fn access_of(entry: &Entry, effective: Option<u64>) -> Access {
        let can = |bit| effective.is_none_or(|v| v & bit != 0);
        let allowed = |bit| effective.is_some_and(|v| v & bit != 0);
        let forum = entry.is_forum();
        let thread = entry.is_thread();
        let read_only = thread && (entry.archived || entry.locked);
        let join = !forum && allowed(bits::CONNECT);
        let send = !forum
            && if thread {
                can(bits::SEND_IN_THREADS) && !read_only
            } else {
                can(bits::SEND_MESSAGES)
            };
        Access {
            history: !forum && can(bits::READ_HISTORY),
            send,
            attach: send && allowed(bits::ATTACH_FILES),
            memo: send && allowed(bits::SEND_VOICE_MESSAGES),
            react: allowed(bits::ADD_REACTIONS) && !read_only && !forum,
            pin: allowed(bits::PIN_MESSAGES) && !read_only && !forum,
            mention_everyone: allowed(bits::MENTION_EVERYONE) && !forum,
            join,
            speak: join && allowed(bits::SPEAK),
            stream: join && allowed(bits::STREAM),
        }
    }

    /// Access to a channel or thread; `None` when it or its parent is unknown.
    pub fn access(&self, id: &str, now: DateTime<Utc>) -> Option<Access> {
        let entry = self.entries.get(id)?;
        let root = self.root(entry)?;
        Some(Self::access_of(
            entry,
            self.effective(root, self.base(), now),
        ))
    }

    /// Whether the channel (or a thread's parent) is viewable.
    pub fn can_view(&self, id: &str, now: DateTime<Utc>) -> bool {
        self.entries
            .get(id)
            .and_then(|e| self.root(e))
            .is_some_and(|root| {
                self.effective(root, self.base(), now)
                    .is_none_or(|v| v & bits::VIEW_CHANNEL != 0)
            })
    }

    fn may(&self, entry: &Entry, bit: u64, now: DateTime<Utc>) -> bool {
        self.effective(entry, self.base(), now)
            .is_none_or(|v| v & bit != 0)
    }

    /// Whether a new post may be created in this forum.
    pub fn can_post(&self, id: &str, now: DateTime<Utc>) -> bool {
        self.entries
            .get(id)
            .is_some_and(|e| e.is_forum() && self.may(e, bits::SEND_MESSAGES, now))
    }

    pub fn can_create_thread(&self, id: &str, from_message: bool, now: DateTime<Utc>) -> bool {
        let Some(entry) = self.entries.get(id).filter(|e| matches!(e.kind, 0 | 5)) else {
            return false;
        };
        self.may(entry, bits::SEND_MESSAGES, now)
            && (from_message
                || self.may(entry, bits::CREATE_PUBLIC_THREADS, now)
                || (entry.kind != 5 && self.may(entry, bits::CREATE_PRIVATE_THREADS, now)))
    }

    /// The type to request for a standalone thread: 12 (private) only when a
    /// public one is not permitted.
    pub fn new_thread_type(&self, id: &str, now: DateTime<Utc>) -> i32 {
        match self.entries.get(id) {
            Some(entry)
                if entry.kind != 5
                    && !self.may(entry, bits::CREATE_PUBLIC_THREADS, now)
                    && self.may(entry, bits::CREATE_PRIVATE_THREADS, now) =>
            {
                12
            }
            _ => 11,
        }
    }

    pub fn can_send_in_thread(&self, id: &str, now: DateTime<Utc>) -> bool {
        self.entries
            .get(id)
            .filter(|e| e.is_thread() && !e.archived && !e.locked)
            .and_then(|e| self.entries.get(&e.parent))
            .is_some_and(|root| self.may(root, bits::SEND_IN_THREADS, now))
    }

    /// Discord's member-list id for a channel, or `None` when it cannot be known.
    pub fn member_list_id(&self, channel: &str) -> Option<String> {
        let mut entry = self.entries.get(channel)?;
        if entry.is_thread() {
            match self.entries.get(&entry.parent) {
                Some(parent) if parent.kind == 5 => entry = parent,
                _ => return Some(channel.to_owned()),
            }
        }
        let baseline = self.permissions.get(&self.guild);
        if baseline.is_some_and(|p| p & bits::VIEW_CHANNEL != 0)
            && !entry.rules.iter().any(|r| r.deny & bits::VIEW_CHANNEL != 0)
        {
            return Some("everyone".to_owned());
        }
        if entry.rules.is_empty() && baseline.is_none() {
            return None;
        }
        Some(crate::roster::list_id(
            entry
                .rules
                .iter()
                .filter(|r| (r.allow | r.deny) & bits::VIEW_CHANNEL != 0)
                .map(|r| {
                    let verb = if r.allow & bits::VIEW_CHANNEL != 0 {
                        "allow:"
                    } else {
                        "deny:"
                    };
                    format!("{verb}{}", r.id)
                }),
        ))
    }

    // Snapshots for the UI

    fn build(&self, entry: &Entry, base: Option<u64>, now: DateTime<Utc>) -> Option<Channel> {
        let kind = entry.room_kind()?;
        let thread = entry.is_thread();
        let root = self.root(entry);
        let category = root.and_then(|r| self.entries.get(&r.parent));
        let effective = root.and_then(|r| self.effective(r, base, now));
        let mut channel = Channel::new(entry.id.clone(), entry.name.clone(), kind);
        channel.guild_id = Some(self.guild.clone());
        channel.access = match root {
            Some(_) => Self::access_of(entry, effective),
            None => threads::default_access(entry.archived || entry.locked),
        };
        channel.last_id = non_empty(&entry.last).map(Into::into);
        match root {
            Some(root) if thread && root.is_forum() => {
                channel.category = Some(root.name.clone());
                channel.category_id = Some(root.id.clone());
            }
            _ => {
                channel.category = category.map(|c| c.name.clone());
                channel.category_id = category.map(|c| c.id.clone());
            }
        }
        if thread {
            channel.parent_id = non_empty(&entry.parent).map(Into::into);
            channel.topic = match root {
                Some(root) if root.is_forum() => format!("Post in #{}", root.name).into(),
                Some(root) => format!("Thread in #{}", root.name).into(),
                None => "Thread".into(),
            };
            channel.thread = Some(entry.thread_info());
        } else {
            channel.topic = entry.topic.clone();
        }
        if entry.is_forum() {
            channel.forum = Some(ForumInfo {
                tags: entry.tags.clone(),
                default_sort: entry.sort_order,
                default_layout: entry.forum_layout,
                can_post: effective.is_none_or(|v| v & bits::SEND_MESSAGES != 0),
            });
        }
        Some(channel)
    }

    /// One channel or thread, whether or not it is viewable.
    pub fn channel(&self, id: &str, now: DateTime<Utc>) -> Option<Channel> {
        self.build(self.entries.get(id)?, self.base(), now)
    }

    pub fn forum(&self, id: &str, now: DateTime<Utc>) -> Option<ForumInfo> {
        self.channel(id, now)?.forum
    }

    /// Threads of one channel, most recently active first.
    pub fn threads_for(&self, parent: &str, now: DateTime<Utc>) -> Vec<Channel> {
        let base = self.base();
        let mut result: Vec<Channel> = self
            .entries
            .values()
            .filter(|e| e.is_thread() && &*e.parent == parent)
            .filter_map(|e| self.build(e, base, now))
            .collect();
        result.sort_by(|a, b| {
            threads::last_activity(b)
                .cmp(&threads::last_activity(a))
                .then_with(|| compare_ids(&a.id, &b.id))
        });
        result
    }

    /// The channel list in sidebar order: viewable text, voice and forum channels
    /// and their threads. Categories appear as `category` on their channels.
    pub fn visible(&self, now: DateTime<Utc>) -> Vec<Channel> {
        let base = self.base();
        let mut rows = Vec::with_capacity(self.entries.len());
        for entry in self.entries.values() {
            if entry.room_kind().is_none() || entry.name.is_empty() {
                continue;
            }
            if entry.is_thread() && entry.parent.is_empty() {
                continue;
            }
            let Some(root) = self.root(entry) else {
                continue;
            };
            if self
                .effective(root, base, now)
                .is_some_and(|v| v & bits::VIEW_CHANNEL == 0)
            {
                continue;
            }
            let order = self.entries.get(&root.parent).map_or(-1, |c| c.position);
            if let Some(channel) = self.build(entry, base, now) {
                rows.push((order, root, entry.is_thread(), channel));
            }
        }
        rows.sort_by(
            |(order_a, root_a, thread_a, a), (order_b, root_b, thread_b, b)| {
                order_a
                    .cmp(order_b)
                    .then_with(|| a.category_id.cmp(&b.category_id))
                    .then_with(|| is_voice(root_a).cmp(&is_voice(root_b)))
                    .then_with(|| root_a.position.cmp(&root_b.position))
                    .then_with(|| root_a.id.cmp(&root_b.id))
                    .then_with(|| thread_a.cmp(thread_b))
                    .then_with(|| name_order(&a.name, &b.name))
                    .then_with(|| compare_ids(&a.id, &b.id))
            },
        );
        rows.into_iter().map(|row| row.3).collect()
    }
}

fn is_voice(entry: &Entry) -> bool {
    matches!(entry.kind, 2 | 13)
}

/// Close to .NET's default culture order: letters ignore case, lowercase first on ties.
fn name_order(a: &str, b: &str) -> Ordering {
    a.to_lowercase()
        .cmp(&b.to_lowercase())
        .then_with(|| b.cmp(a))
}
