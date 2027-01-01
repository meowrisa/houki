//! Gateway-to-workspace reducer: owns [`Directory`], [`MemberPanel`], [`Typing`], and
//! notifications/activity state, applying every Discord gateway dispatch into
//! `&mut Workspace` + `&mut Layout` and returning typed [`SessionUpdate`] diffs.
//!
//! `THREAD_MEMBERS_UPDATE` is routed to **both** [`Directory::apply`] and [`MemberPanel::apply`].

use aaacord_content::parse::{
    ModalRequest, apply_reaction_event, merge_post, parse_modal, parse_post,
};
use aaacord_content::plain::{invite_preview, safe_preview};
use aaacord_directory::dms;
use aaacord_directory::roster::{MemberPanel, RosterChange};
use aaacord_directory::typing::{Typing, typing_name};
use aaacord_directory::updates::{Change, Directory};
use aaacord_net::api::{CustomStatus, FrecencySettings, decode_custom_status};
use aaacord_state::alerts::{AlertContext, Ping, should_alert};
use aaacord_state::settings::FollowNew;
use aaacord_state::workspace::{DM_GROUP_ID, Group};
use aaacord_state::{Layout, Settings, Workspace};
use aaacord_types::json::Json;
use aaacord_types::{Id, Post, Text, compare_ids};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant;

pub const MAX_NOTIFICATIONS: usize = 250;
pub const MAX_ACTIVITY: usize = 100;

/// One item in the Notifications / Mentions panel.
#[derive(Clone, Debug, PartialEq)]
pub struct NotificationItem {
    pub channel_id: Id,
    pub guild_id: Id,
    pub message_id: Id,
    pub author: Text,
    pub user_id: Id,
    pub avatar: Option<Text>,
    pub preview: Text,
    pub at: DateTime<Utc>,
    pub ping: Ping,
    pub reply: bool,
}

impl NotificationItem {
    pub fn key(&self) -> String {
        format!("{}:{}", self.channel_id, self.message_id)
    }

    pub fn from_post(channel_id: Id, guild_id: Id, post: &Post, ping: Ping) -> Self {
        let preview = if post.text.contains("||") {
            "Contains a spoiler   ·   Jump to reveal in chat".to_owned()
        } else if post.text.is_empty() {
            if let Some(invite) = &post.invite {
                invite_preview(invite)
            } else {
                post.attachments
                    .iter()
                    .map(|a| &*a.name)
                    .collect::<Vec<_>>()
                    .join(", ")
            }
        } else {
            safe_preview(&post.text)
        };
        Self {
            channel_id,
            guild_id,
            message_id: post.id.clone(),
            author: post.author.clone(),
            user_id: post.user_id.clone(),
            avatar: post.avatar.clone(),
            preview: preview.into(),
            at: post.at,
            ping,
            reply: post.reply_to.is_some(),
        }
    }
}

/// The lists of the Notifications page that the session keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlertList {
    /// Mentions of and replies to the user.
    Personal,
    /// `@everyone`, `@here` and role mentions.
    Broad,
    Activity,
}

impl AlertList {
    /// The list a mention belongs to.
    pub fn of(ping: Ping) -> Self {
        match ping {
            Ping::You => Self::Personal,
            Ping::Role | Ping::Everyone => Self::Broad,
        }
    }
}

/// One recent DM or mention hit kept for the Activity list.
#[derive(Clone, Debug, PartialEq)]
pub struct ActivityHit {
    pub channel_id: Id,
    pub guild_id: Id,
    pub message_id: Id,
    pub author: Text,
    pub preview: Text,
    pub at: DateTime<Utc>,
}

/// Typed interaction dispatch forwarded to the slash command / modal UI.
#[derive(Clone, Debug, PartialEq)]
pub enum InteractionUpdate {
    Create {
        nonce: Id,
        channel_id: Option<Id>,
    },
    Success {
        nonce: Id,
        id: Id,
    },
    Failure {
        nonce: Id,
        reason_code: Option<i64>,
    },
    ModalCreate {
        nonce: Id,
        modal: Box<ModalRequest>,
    },
    AutocompleteResponse {
        nonce: Id,
        choices: Vec<(Text, Value)>,
    },
}

/// Context passed into [`SessionReducer::apply`].
#[derive(Clone, Copy, Debug)]
pub struct DispatchContext<'a> {
    pub settings: &'a Settings,
    pub now: DateTime<Utc>,
    pub monotonic: Instant,
    pub app_focused: bool,
    pub search_active: bool,
    /// `true` when the active chat scroll view is within 12 px of the bottom.
    pub at_bottom: bool,
}

impl<'a> DispatchContext<'a> {
    pub fn new(settings: &'a Settings, now: DateTime<Utc>, monotonic: Instant) -> Self {
        Self {
            settings,
            now,
            monotonic,
            app_focused: true,
            search_active: false,
            at_bottom: true,
        }
    }
}

/// Typed diff produced by [`SessionReducer::apply`].
#[derive(Clone, Debug, PartialEq)]
pub enum SessionUpdate {
    Ready {
        self_id: Id,
    },
    Resumed,
    Reconnecting {
        seconds: u64,
    },
    ServerAdded(Id),
    ServerRemoved {
        guild: Id,
        unavailable: bool,
    },
    ServerInfo(Id),
    Emojis(Id),
    Stickers(Id),
    ChannelsUpdated {
        guild: Id,
        removed: Vec<Id>,
    },
    MembersUpdated(Id),
    MemberRemoved {
        guild: Id,
        user: Id,
    },
    MemberListUpdated {
        visible: bool,
    },
    VoiceUpdated(Option<Id>),
    PresenceUpdated(Id),
    /// This account's custom status, as saved in its settings.
    CustomStatus(CustomStatus),
    FrecencySettings(FrecencySettings),
    DirectRoomsUpdated,
    DirectPromoted(Vec<Id>),
    DirectRemoved(Id),
    FriendsUpdated,
    ReadStatesUpdated,
    PinsUpdated(Id),
    MessageAdded {
        channel: Id,
        message_id: Id,
        follow: bool,
        notify: bool,
        mention: bool,
    },
    /// A message the settings let through. The window still has to leave out what the reader
    /// is looking at. It carries the message, which a room that was never opened does not keep.
    Alert {
        channel: Id,
        post: Arc<Post>,
        ping: Option<Ping>,
    },
    MessageUpdated {
        channel: Id,
        message_id: Id,
    },
    MessageDeleted {
        channel: Id,
        message_id: Id,
        logged: bool,
    },
    MessageAck {
        channel: Id,
        message_id: Id,
    },
    TypingUpdated {
        channel: Id,
    },
    Interaction(InteractionUpdate),
    NotificationsUpdated,
}

/// Owns the non-workspace gateway state and reduces every dispatch into workspace diffs.
#[derive(Debug, Default)]
pub struct SessionReducer {
    pub directory: Directory,
    pub members: MemberPanel,
    pub typing: Typing,
    notifications: Vec<NotificationItem>,
    activity: Vec<ActivityHit>,
}

impl SessionReducer {
    pub fn new(self_id: impl Into<Id>) -> Self {
        Self {
            directory: Directory::new(self_id),
            members: MemberPanel::new(),
            typing: Typing::default(),
            notifications: Vec::new(),
            activity: Vec::new(),
        }
    }

    pub fn notifications(&self) -> &[NotificationItem] {
        &self.notifications
    }

    pub fn notification_count(&self) -> usize {
        self.notifications.len()
    }

    pub fn activity(&self) -> &[ActivityHit] {
        &self.activity
    }

    pub fn reset(&mut self, self_id: impl Into<Id>) {
        *self = Self::new(self_id);
    }

    /// Drops an alert by its channel and message, or with `None` the whole list. The other
    /// list is left alone.
    pub fn forget_alerts(&mut self, list: AlertList, message: Option<&(Id, Id)>) {
        let kept = |channel: &Id, id: &Id| {
            message.is_some_and(|(room, message)| channel != room || id != message)
        };
        match list {
            AlertList::Personal | AlertList::Broad => self
                .notifications
                .retain(|n| AlertList::of(n.ping) != list || kept(&n.channel_id, &n.message_id)),
            AlertList::Activity => self
                .activity
                .retain(|hit| kept(&hit.channel_id, &hit.message_id)),
        }
    }

    pub fn clear_notifications(&mut self) {
        self.notifications.clear();
        self.activity.clear();
    }

    /// Adds the recent mentions Discord knows of to those that came in live, newest first and
    /// without what has been read.
    pub fn merge_notifications(&mut self, items: Vec<NotificationItem>) {
        for item in items {
            let known = self
                .notifications
                .iter()
                .any(|n| n.channel_id == item.channel_id && n.message_id == item.message_id);
            if !known {
                self.notifications.push(item);
            }
        }
        self.notifications
            .sort_by(|a, b| compare_ids(&b.message_id, &a.message_id));
        self.prune_read_notifications();
        self.notifications.truncate(MAX_NOTIFICATIONS);
    }

    /// Removes notifications already read according to [`Directory::read_state`].
    pub fn prune_read_notifications(&mut self) {
        self.notifications.retain(|item| {
            let Some(state) = self.directory.read_state(&item.channel_id) else {
                return true;
            };
            state.last_message_id.is_empty()
                || compare_ids(&item.message_id, &state.last_message_id).is_gt()
        });
    }

    /// Applies one gateway dispatch (including synthetic `RECONNECTING` and `RESUMED`).
    pub fn apply(
        &mut self,
        kind: &str,
        data: &Value,
        workspace: &mut Workspace,
        layout: &mut Layout,
        ctx: DispatchContext<'_>,
    ) -> Vec<SessionUpdate> {
        let mut updates = Vec::new();
        match kind {
            "RECONNECTING" => {
                self.members.pause();
                self.nobody_types(&mut updates);
                let seconds = data.int("seconds").unwrap_or(0).max(0) as u64;
                updates.push(SessionUpdate::Reconnecting { seconds });
                return updates;
            }
            "RESUMED" => {
                updates.push(SessionUpdate::Resumed);
                return updates;
            }
            "INTERACTION_CREATE"
            | "INTERACTION_SUCCESS"
            | "INTERACTION_FAILURE"
            | "INTERACTION_MODAL_CREATE"
            | "APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE" => {
                if let Some(update) = parse_interaction(kind, data) {
                    updates.push(SessionUpdate::Interaction(update));
                }
                return updates;
            }
            "GUILD_MEMBER_LIST_UPDATE" | "THREAD_MEMBER_LIST_UPDATE" | "THREAD_MEMBERS_UPDATE" => {
                // Route member list payloads to MemberPanel first.
                if let Some(change) = self.apply_member_panel(kind, data) {
                    updates.push(SessionUpdate::MemberListUpdated {
                        visible: change.visible,
                    });
                    if let Some(guild_id) = self.members.subscribed_guild().cloned()
                        && self.sync_voice_participants(
                            Some(&guild_id),
                            workspace,
                            ctx.settings.nicknames,
                        )
                    {
                        updates.push(SessionUpdate::VoiceUpdated(Some(guild_id)));
                    }
                }
                // CRITICAL carry-over: THREAD_MEMBERS_UPDATE goes to BOTH MemberPanel AND Directory!
                if kind == "THREAD_MEMBERS_UPDATE" {
                    let changes = self.directory.apply(kind, data);
                    self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
                }
                return updates;
            }
            "READY" => {
                self.nobody_types(&mut updates);
                self.members.pause();
                // Who is in voice is rebuilt from this READY and what follows it. A server
                // it describes without voice states must not keep the old ones.
                let rooms: Vec<Id> = workspace.rooms().map(|r| r.channel.id.clone()).collect();
                for id in rooms {
                    if let Some(room) = workspace.room_mut(&id) {
                        room.listeners.clear();
                        room.has_call = false;
                    }
                }
                let changes = self.directory.apply(kind, data);
                let name = data.field("user").display_name().trim();
                if !name.is_empty() {
                    workspace.user = name.into();
                }
                self.ensure_dm_group(workspace);
                self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
                updates.extend(custom_status(data.str_("user_settings_proto")));
                updates.push(SessionUpdate::Ready {
                    self_id: self.directory.self_id().clone(),
                });
                return updates;
            }
            "USER_SETTINGS_PROTO_UPDATE" => {
                let settings = data.field("settings");
                let proto = settings.str_("proto");
                match settings.int("type") {
                    Some(1) => updates.extend(custom_status(proto)),
                    Some(2) => {
                        let decoded = FrecencySettings::from_base64(proto);
                        if !decoded.is_empty() {
                            updates.push(SessionUpdate::FrecencySettings(decoded));
                        }
                    }
                    _ => {}
                }
                return updates;
            }
            "READY_SUPPLEMENTAL" => {
                let changes = self.directory.apply(kind, data);
                self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
                return updates;
            }
            "PASSIVE_UPDATE_V1" | "PASSIVE_UPDATE_V2" => {
                let changes = self.directory.apply(kind, data);
                self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
                return updates;
            }
            "PRESENCE_UPDATE"
            | "VOICE_STATE_UPDATE"
            | "CALL_CREATE"
            | "CALL_UPDATE"
            | "CALL_DELETE"
            | "CHANNEL_PINS_UPDATE" => {
                let changes = self.directory.apply(kind, data);
                self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
                // A private call exists from its CALL_CREATE to its CALL_DELETE.
                if kind.starts_with("CALL_")
                    && let Some(room) = data.id("channel_id").and_then(|id| workspace.room_mut(&id))
                {
                    room.has_call = kind != "CALL_DELETE";
                }
                return updates;
            }
            _ if kind.starts_with("RELATIONSHIP_") => {
                let changes = self.directory.apply(kind, data);
                self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
                return updates;
            }
            _ if kind.starts_with("GUILD_")
                || kind.starts_with("CHANNEL_")
                || kind.starts_with("THREAD_") =>
            {
                let changes = self.directory.apply(kind, data);
                self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
                return updates;
            }
            _ => {}
        }

        // Message & typing events.
        if kind == "MESSAGE_CREATE" {
            let changes = self.directory.apply(kind, data);
            self.sync_directory_changes(changes, workspace, layout, ctx, &mut updates);
        }
        let channel_id = data.str_("channel_id");
        if channel_id.is_empty() {
            return updates;
        }
        match kind {
            "TYPING_START" => self.handle_typing(channel_id, data, workspace, ctx, &mut updates),
            "MESSAGE_ACK" => self.handle_ack(channel_id, data, workspace, layout, &mut updates),
            "MESSAGE_REACTION_ADD"
            | "MESSAGE_REACTION_REMOVE"
            | "MESSAGE_REACTION_REMOVE_ALL"
            | "MESSAGE_REACTION_REMOVE_EMOJI" => {
                self.handle_reaction(channel_id, kind, data, workspace, &mut updates);
            }
            "MESSAGE_DELETE_BULK" => {
                for item in data.list("ids") {
                    if let Some(id) = item.as_str() {
                        self.handle_delete(channel_id, id, workspace, ctx.settings, &mut updates);
                    }
                }
            }
            "MESSAGE_DELETE" => {
                if let Some(id) = data.id("id") {
                    self.handle_delete(channel_id, &id, workspace, ctx.settings, &mut updates);
                }
            }
            "MESSAGE_CREATE" => {
                self.handle_message_create(channel_id, data, workspace, layout, ctx, &mut updates);
            }
            "MESSAGE_UPDATE" => {
                self.handle_message_update(channel_id, data, workspace, ctx.settings, &mut updates);
            }
            _ => {}
        }
        updates
    }

    fn apply_member_panel(&mut self, kind: &str, data: &Value) -> Option<RosterChange> {
        let guild_id = self.members.subscribed_guild()?.clone();
        // O(1) pointer swap so `Directory::guild_mut` does not conflict with `users`/`presence`.
        let users = std::mem::take(&mut self.directory.users);
        let mut presence = std::mem::take(&mut self.directory.presence);
        let result = self.directory.guild_mut(&guild_id).and_then(|server_dir| {
            self.members
                .apply(kind, data, server_dir, &users, &mut presence)
        });
        self.directory.users = users;
        self.directory.presence = presence;
        result
    }

    fn ensure_dm_group(&self, workspace: &mut Workspace) {
        if workspace.group(DM_GROUP_ID).is_none() {
            workspace.put_group(Group::new(DM_GROUP_ID, "Direct messages"));
        }
    }

    fn sync_directory_changes(
        &mut self,
        changes: Vec<Change>,
        workspace: &mut Workspace,
        layout: &mut Layout,
        ctx: DispatchContext<'_>,
        updates: &mut Vec<SessionUpdate>,
    ) {
        for change in changes {
            match change {
                Change::ServerAdded(guild) => {
                    if let Some(server) = self.directory.server(&guild) {
                        let mut group = Group::new(server.id.clone(), server.name.clone());
                        group.icon = server.icon.clone();
                        group.system_channel_flags = server.system_channel_flags;
                        group.emojis = server.emojis.clone();
                        group.loaded = server.channels.is_some();
                        workspace.put_group(group);
                    }
                    updates.push(SessionUpdate::ServerAdded(guild));
                }
                Change::ServerRemoved { guild, unavailable } => {
                    if unavailable {
                        if let Some(group) = workspace.group_mut(&guild) {
                            group.loaded = false;
                            let rooms = group.rooms.clone();
                            for id in rooms {
                                workspace.remove_room(&id);
                            }
                        }
                    } else {
                        self.purge_server_layout(&guild, workspace, layout);
                        workspace.remove_group(&guild);
                    }
                    updates.push(SessionUpdate::ServerRemoved { guild, unavailable });
                }
                Change::ServerInfo(guild) => {
                    if let (Some(server), Some(group)) =
                        (self.directory.server(&guild), workspace.group_mut(&guild))
                    {
                        group.name = server.name.clone();
                        group.icon = server.icon.clone();
                        group.system_channel_flags = server.system_channel_flags;
                        let name = server.name.clone();
                        let room_ids = group.rooms.clone();
                        for id in room_ids {
                            if let Some(room) = workspace.room_mut(&id) {
                                room.group_name = name.clone();
                            }
                        }
                    }
                    updates.push(SessionUpdate::ServerInfo(guild));
                }
                Change::Emojis(guild) => {
                    if let (Some(server), Some(group)) =
                        (self.directory.server(&guild), workspace.group_mut(&guild))
                    {
                        group.emojis = server.emojis.clone();
                    }
                    updates.push(SessionUpdate::Emojis(guild));
                }
                Change::Stickers(guild) => {
                    updates.push(SessionUpdate::Stickers(guild));
                }
                Change::Channels(guild) => {
                    let removed = self.sync_guild_channels(&guild, workspace, layout, ctx);
                    self.sync_voice_participants(Some(&guild), workspace, ctx.settings.nicknames);
                    updates.push(SessionUpdate::ChannelsUpdated { guild, removed });
                }
                Change::Members(guild) => {
                    if let (Some(dir), Some(group)) =
                        (self.directory.guild(&guild), workspace.group_mut(&guild))
                    {
                        group.members = dir.members().cloned().collect();
                    }
                    updates.push(SessionUpdate::MembersUpdated(guild.clone()));
                    if self.sync_voice_participants(Some(&guild), workspace, ctx.settings.nicknames)
                    {
                        updates.push(SessionUpdate::VoiceUpdated(Some(guild)));
                    }
                }
                Change::MemberRemoved { guild, user } => {
                    self.members.remove_member(&guild, &user);
                    if let Some(group) = workspace.group_mut(&guild) {
                        group.members.retain(|m| m.id != user);
                    }
                    updates.push(SessionUpdate::MemberRemoved { guild, user });
                }
                Change::Voice(guild) => {
                    self.sync_voice_participants(
                        guild.as_deref(),
                        workspace,
                        ctx.settings.nicknames,
                    );
                    updates.push(SessionUpdate::VoiceUpdated(guild));
                }
                Change::Presence(user) => {
                    updates.push(SessionUpdate::PresenceUpdated(user));
                }
                Change::DirectRooms => {
                    self.sync_direct_rooms(workspace, layout, ctx.settings.remember_read);
                    updates.push(SessionUpdate::DirectRoomsUpdated);
                }
                Change::DirectPromoted(ids) => {
                    dms::promote(&mut layout.dm_order, self.directory.direct.all(), &ids);
                    updates.push(SessionUpdate::DirectPromoted(ids));
                }
                Change::DirectRemoved(id) => {
                    workspace.remove_room(&id);
                    updates.push(SessionUpdate::DirectRemoved(id));
                }
                Change::Friends => {
                    updates.push(SessionUpdate::FriendsUpdated);
                }
                Change::ReadStates => {
                    self.prune_read_notifications();
                    updates.push(SessionUpdate::ReadStatesUpdated);
                }
                Change::Pins(channel) => {
                    updates.push(SessionUpdate::PinsUpdated(channel));
                }
            }
        }
    }

    fn sync_guild_channels(
        &self,
        guild: &Id,
        workspace: &mut Workspace,
        layout: &Layout,
        ctx: DispatchContext<'_>,
    ) -> Vec<Id> {
        let Some(server) = self.directory.server(guild) else {
            return Vec::new();
        };
        if workspace.group(guild).is_none() {
            let mut group = Group::new(server.id.clone(), server.name.clone());
            group.icon = server.icon.clone();
            group.system_channel_flags = server.system_channel_flags;
            group.emojis = server.emojis.clone();
            workspace.put_group(group);
        }
        let Some(dir) = &server.channels else {
            return Vec::new();
        };
        let visible = dir.visible(ctx.now);
        let order: Vec<Id> = visible.iter().map(|c| c.id.clone()).collect();
        let kept: HashSet<Id> = order.iter().cloned().collect();
        let existing_ids = workspace
            .group(guild)
            .map(|g| g.rooms.clone())
            .unwrap_or_default();
        let mut removed = Vec::new();
        for id in existing_ids {
            if !kept.contains(&id) {
                workspace.remove_room(&id);
                removed.push(id);
            }
        }
        for channel in visible {
            let id = channel.id.clone();
            workspace.add_channel(guild, channel);
            workspace.restore_unread(&id, layout, ctx.settings.remember_read);
        }
        if let Some(group) = workspace.group_mut(guild) {
            group.roles = dir.roles().cloned().collect();
            group.members = dir.members().cloned().collect();
            group.loaded = true;
            group.loading = false;
            group.rooms = order;
        }
        removed
    }

    fn sync_direct_rooms(&self, workspace: &mut Workspace, layout: &Layout, remember_read: bool) {
        self.ensure_dm_group(workspace);
        let rooms = self.directory.direct.all();
        let ordered = dms::ordered(rooms, &layout.dm_order);
        let kept: HashSet<Id> = ordered.iter().map(|r| r.channel.id.clone()).collect();
        let existing = workspace
            .group(DM_GROUP_ID)
            .map(|g| g.rooms.clone())
            .unwrap_or_default();
        for id in existing {
            if !kept.contains(&id) {
                workspace.remove_room(&id);
            }
        }
        for dm in &ordered {
            let id = dm.channel.id.clone();
            workspace.add_channel(DM_GROUP_ID, dm.channel.clone());
            workspace.restore_unread(&id, layout, remember_read);
        }
        if let Some(group) = workspace.group_mut(DM_GROUP_ID) {
            group.rooms = ordered.iter().map(|r| r.channel.id.clone()).collect();
            group.loaded = true;
            group.loading = false;
        }
    }

    fn sync_voice_participants(
        &self,
        guild: Option<&str>,
        workspace: &mut Workspace,
        nicknames: bool,
    ) -> bool {
        let group_id = guild.unwrap_or(DM_GROUP_ID);
        let room_ids = workspace
            .group(group_id)
            .map(|g| g.rooms.clone())
            .unwrap_or_default();
        let mut changed = false;
        for id in room_ids {
            let members = self.directory.voice_members(guild, &id, nicknames);
            if let Some(room) = workspace.room_mut(&id) {
                let occupied = !room.listeners.is_empty();
                let next = members.into_iter().map(|m| (m.id.clone(), m)).collect();
                if room.listeners != next {
                    room.listeners = next;
                    changed = true;
                }
                // A private call also shows as soon as someone is in it, and ends with
                // the last one to leave.
                if guild.is_none() && (occupied || !room.listeners.is_empty()) {
                    let has_call = !room.listeners.is_empty();
                    if room.has_call != has_call {
                        room.has_call = has_call;
                        changed = true;
                    }
                }
            }
        }
        changed
    }

    /// Removes a permanently deleted/left server from `Layout`.
    fn purge_server_layout(&self, guild: &Id, workspace: &Workspace, layout: &mut Layout) {
        let mut ids: HashSet<Id> = workspace
            .group(guild)
            .map(|g| g.rooms.iter().cloned().collect())
            .unwrap_or_default();
        if let Some(order) = layout.channel_order.shift_remove(guild) {
            ids.extend(order);
        }
        for id in &ids {
            if let Some(cat) = workspace
                .room(id)
                .and_then(|r| r.channel.category_id.as_ref())
            {
                layout.folded.shift_remove(cat);
            }
            layout.stars.shift_remove(id);
            layout.muted.shift_remove(id);
            layout.read_through.shift_remove(id);
        }
        layout.tabs.retain(|t| !ids.contains(t));
        if layout.current.as_ref().is_some_and(|c| ids.contains(c)) {
            layout.current = None;
        }
        if layout
            .split_room_id
            .as_ref()
            .is_some_and(|c| ids.contains(c))
        {
            layout.split_room_id = None;
        }
        if layout
            .split_room_id2
            .as_ref()
            .is_some_and(|c| ids.contains(c))
        {
            layout.split_room_id2 = None;
        }
        layout.bookmarks.retain(|b| !ids.contains(&b.channel));
        layout.folded.shift_remove(guild);
        layout.muted.shift_remove(guild);
        layout.servers.shift_remove(guild);
        layout.favorite_servers.shift_remove(guild);
        layout.server_order.retain(|g| g != guild);
    }

    /// How a message in `guild` calls for the user, if it does.
    pub fn ping(&self, guild: Option<&str>, post: &Post) -> Option<Ping> {
        let me = self.directory.self_id();
        if post.mentions.iter().any(|(id, _)| id == me) {
            return Some(Ping::You);
        }
        let roles = guild.and_then(|guild| self.directory.guild(guild));
        if roles.is_some_and(|dir| post.role_mentions.iter().any(|r| dir.has_self_role(r))) {
            return Some(Ping::Role);
        }
        post.mentioned_everyone.then_some(Ping::Everyone)
    }

    /// What was missed while away may have been the end of it.
    fn nobody_types(&mut self, updates: &mut Vec<SessionUpdate>) {
        updates.extend(
            self.typing
                .clear()
                .into_iter()
                .map(|channel| SessionUpdate::TypingUpdated { channel }),
        );
    }

    fn handle_typing(
        &mut self,
        channel_id: &str,
        data: &Value,
        workspace: &Workspace,
        ctx: DispatchContext<'_>,
        updates: &mut Vec<SessionUpdate>,
    ) {
        if !ctx.settings.show_typing {
            return;
        }
        let user_id = data.str_("user_id");
        if user_id.is_empty() || user_id == &**self.directory.self_id() {
            return;
        }
        if !workspace.tabs().iter().any(|t| &**t == channel_id) {
            return;
        }
        let Some(room) = workspace.room(channel_id) else {
            return;
        };
        let name = typing_name(data, ctx.settings.nicknames)
            .or_else(|| {
                room.messages
                    .iter()
                    .rev()
                    .find(|p| &*p.user_id == user_id)
                    .map(|p| p.author.clone())
            })
            .unwrap_or_else(|| {
                if room.channel.kind.is_dm() {
                    room.channel.name.clone()
                } else {
                    "Someone".into()
                }
            });
        self.typing.start(channel_id, user_id, name, ctx.monotonic);
        updates.push(SessionUpdate::TypingUpdated {
            channel: channel_id.into(),
        });
    }

    fn handle_ack(
        &mut self,
        channel_id: &str,
        data: &Value,
        workspace: &mut Workspace,
        layout: &mut Layout,
        updates: &mut Vec<SessionUpdate>,
    ) {
        let message_id = data.str_("message_id");
        if message_id.is_empty() {
            return;
        }
        let Some(room) = workspace.room(channel_id) else {
            return;
        };
        if let Some(last) = room.channel.last_id.as_deref()
            && compare_ids(message_id, last).is_ge()
        {
            workspace.mark_read(channel_id, layout, true, true);
            self.directory.set_read(channel_id, message_id);
            self.prune_read_notifications();
            updates.push(SessionUpdate::MessageAck {
                channel: channel_id.into(),
                message_id: message_id.into(),
            });
        }
    }

    fn handle_reaction(
        &self,
        channel_id: &str,
        kind: &str,
        data: &Value,
        workspace: &mut Workspace,
        updates: &mut Vec<SessionUpdate>,
    ) {
        let message_id = data.str_("message_id");
        if message_id.is_empty() {
            return;
        }
        let self_id = self.directory.self_id();
        let Some(room) = workspace.room_mut(channel_id) else {
            return;
        };
        let Some(index) = room.position(message_id) else {
            return;
        };
        let post = Arc::make_mut(&mut room.messages[index]);
        if apply_reaction_event(post, kind, data, self_id) {
            updates.push(SessionUpdate::MessageUpdated {
                channel: channel_id.into(),
                message_id: message_id.into(),
            });
        }
    }

    fn handle_delete(
        &self,
        channel_id: &str,
        message_id: &str,
        workspace: &mut Workspace,
        settings: &Settings,
        updates: &mut Vec<SessionUpdate>,
    ) {
        let Some(room) = workspace.room_mut(channel_id) else {
            return;
        };
        let self_id = self.directory.self_id();
        let keep_deleted = settings.message_log
            && settings.log_deletes
            && room.message(message_id).is_some_and(|p| {
                (settings.log_bots || !p.bot)
                    && (settings.log_own_messages || p.user_id != *self_id)
            });
        let changed = if keep_deleted {
            room.mark_deleted(message_id)
        } else {
            room.remove(message_id).is_some()
        };
        if changed {
            updates.push(SessionUpdate::MessageDeleted {
                channel: channel_id.into(),
                message_id: message_id.into(),
                logged: keep_deleted,
            });
        }
    }

    fn handle_message_create(
        &mut self,
        channel_id: &str,
        data: &Value,
        workspace: &mut Workspace,
        layout: &mut Layout,
        ctx: DispatchContext<'_>,
        updates: &mut Vec<SessionUpdate>,
    ) {
        let Ok(post) = parse_post(data) else {
            return;
        };
        // Also for a message that is here already, loaded with the history just before.
        if self.typing.end(channel_id, &post.user_id) {
            updates.push(SessionUpdate::TypingUpdated {
                channel: channel_id.into(),
            });
        }
        if workspace
            .room(channel_id)
            .is_some_and(|r| r.position(&post.id).is_some())
        {
            return;
        }
        let Some(room_snapshot) = workspace.room(channel_id) else {
            return;
        };
        let is_self = post.user_id == *self.directory.self_id();
        let ping = self.ping(room_snapshot.channel.guild_id.as_deref(), &post);
        let mention = ping.is_some();
        let is_active = workspace.current_id().is_some_and(|c| &**c == channel_id);
        let alert = |app_focused, room_active| {
            should_alert(
                ctx.settings,
                layout,
                room_snapshot,
                &post,
                AlertContext {
                    self_id: self.directory.self_id(),
                    app_focused,
                    room_active,
                    ping,
                },
            )
        };
        let notify = alert(ctx.app_focused, is_active);
        // Only the window knows whether it has the focus.
        if alert(false, false) {
            updates.push(SessionUpdate::Alert {
                channel: channel_id.into(),
                post: Arc::new(post.clone()),
                ping,
            });
        }
        let mut lists_changed = false;
        if (room_snapshot.channel.kind.is_dm() || mention) && !is_self {
            self.activity.insert(
                0,
                ActivityHit {
                    channel_id: channel_id.into(),
                    guild_id: room_snapshot
                        .channel
                        .guild_id
                        .clone()
                        .unwrap_or_else(|| "".into()),
                    message_id: post.id.clone(),
                    author: post.author.clone(),
                    preview: activity_preview(&post),
                    at: post.at,
                },
            );
            self.activity.truncate(MAX_ACTIVITY);
            lists_changed = true;
        }
        let follow = is_active
            && ctx.settings.follow != FollowNew::Manual
            && !ctx.search_active
            && (ctx.settings.follow == FollowNew::Always || ctx.at_bottom)
            && room_snapshot.at_latest;
        let cached = workspace.is_cached(channel_id);
        let message_id = post.id.clone();

        let mut notification_candidate = None;

        if let Some(room) = workspace.room_mut(channel_id) {
            room.channel.last_id = Some(message_id.clone());
            if (room.loaded || room.loading || cached) && room.at_latest {
                room.add(post.clone());
            }
            if (!follow || !ctx.app_focused) && !is_self {
                room.unread = room.unread.saturating_add(1);
                if let (Some(guild), Some(ping)) = (&room.channel.guild_id, ping) {
                    notification_candidate = Some(NotificationItem::from_post(
                        channel_id.into(),
                        guild.clone(),
                        &post,
                        ping,
                    ));
                }
            }
        }
        if follow && ctx.app_focused {
            workspace.mark_read(channel_id, layout, false, ctx.settings.remember_read);
        }
        if let Some(item) = notification_candidate {
            let key = item.key();
            if !self
                .notifications
                .iter()
                .any(|existing| existing.key() == key)
            {
                self.notifications.insert(0, item);
                self.notifications.truncate(MAX_NOTIFICATIONS);
                lists_changed = true;
            }
        }
        updates.push(SessionUpdate::MessageAdded {
            channel: channel_id.into(),
            message_id,
            follow,
            notify,
            mention,
        });
        if lists_changed {
            updates.push(SessionUpdate::NotificationsUpdated);
        }
    }

    fn handle_message_update(
        &mut self,
        channel_id: &str,
        data: &Value,
        workspace: &mut Workspace,
        settings: &Settings,
        updates: &mut Vec<SessionUpdate>,
    ) {
        let Some(message_id) = data.id("id") else {
            return;
        };
        let self_id = self.directory.self_id().clone();
        let Some(room) = workspace.room_mut(channel_id) else {
            return;
        };
        let Some(index) = room.position(&message_id) else {
            return;
        };
        let before_text = room.messages[index].text.clone();
        let mut updated = (*room.messages[index]).clone();
        merge_post(&mut updated, data);
        if settings.message_log
            && settings.log_edits
            && updated.text != before_text
            && (settings.log_bots || !updated.bot)
            && (settings.log_own_messages || updated.user_id != self_id)
        {
            updated.history.push(before_text);
        }
        let preview: Text = activity_preview(&updated);
        room.messages[index] = Arc::new(updated);
        if let Some(hit) = self
            .activity
            .iter_mut()
            .find(|h| &*h.channel_id == channel_id && h.message_id == message_id)
        {
            hit.preview = preview;
        }
        updates.push(SessionUpdate::MessageUpdated {
            channel: channel_id.into(),
            message_id,
        });
    }
}

fn activity_preview(post: &Post) -> Text {
    if !post.text.is_empty() {
        safe_preview(&post.text).into()
    } else if let Some(invite) = &post.invite {
        invite_preview(invite).into()
    } else {
        "".into()
    }
}

fn custom_status(settings: &str) -> Option<SessionUpdate> {
    let now = u64::try_from(Utc::now().timestamp_millis()).unwrap_or(0);
    decode_custom_status(settings, now).map(SessionUpdate::CustomStatus)
}

fn parse_interaction(kind: &str, data: &Value) -> Option<InteractionUpdate> {
    let nonce: Id = data.str_("nonce").into();
    match kind {
        "INTERACTION_CREATE" => Some(InteractionUpdate::Create {
            nonce,
            channel_id: data.id("channel_id"),
        }),
        "INTERACTION_SUCCESS" => Some(InteractionUpdate::Success {
            nonce,
            id: data.str_("id").into(),
        }),
        "INTERACTION_FAILURE" => Some(InteractionUpdate::Failure {
            nonce,
            reason_code: data.int("reason_code"),
        }),
        "INTERACTION_MODAL_CREATE" => {
            parse_modal(data).map(|modal| InteractionUpdate::ModalCreate {
                nonce,
                modal: Box::new(modal),
            })
        }
        "APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE" => {
            let choices = data
                .list("choices")
                .iter()
                .take(25)
                .map(|c| (c.text("name"), c.field("value").clone()))
                .collect();
            Some(InteractionUpdate::AutocompleteResponse { nonce, choices })
        }
        _ => None,
    }
}
