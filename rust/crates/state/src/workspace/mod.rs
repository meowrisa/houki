//! The open account: groups, rooms addressed by id, tabs, navigation history, the
//! recent-room cache and local read state.
//!
//! The account's [`Layout`] stays in [`crate::Settings::profiles`]; methods that depend
//! on it take it as an argument, so there is one copy.

mod room;

pub use room::{
    MESSAGE_LIMIT, QueuedSend, Room, UPLOAD_LIMIT, UPLOAD_MAX_FILE, UPLOAD_MAX_TOTAL, Upload,
    UploadSource,
};

use crate::settings::Layout;
use aaacord_types::{
    Channel, CustomEmoji, DEMO_ID, FRIENDS_ID, Id, Member, NOTIFICATIONS_ID, Role, Text,
    compare_ids,
};
use indexmap::IndexSet;
use std::collections::{HashMap, VecDeque};

/// Rooms whose messages stay loaded.
pub const RECENT_ROOMS: usize = 12;
const NAVIGATION_LIMIT: usize = 100;
/// Group id of direct messages.
pub const DM_GROUP_ID: &str = "dm";
/// Sidebar section id of favorites.
pub const FAVORITES_ID: &str = "stars";

/// A server, or the direct-message list (id [`DM_GROUP_ID`]).
#[derive(Clone, Debug)]
pub struct Group {
    pub id: Id,
    pub name: Text,
    /// Icon hash.
    pub icon: Text,
    pub system_channel_flags: i32,
    /// Channel ids in Discord's order.
    pub rooms: Vec<Id>,
    pub emojis: Vec<CustomEmoji>,
    pub members: Vec<Member>,
    pub roles: Vec<Role>,
    pub loaded: bool,
    pub loading: bool,
}

impl Group {
    pub fn new(id: impl Into<Id>, name: impl Into<Text>) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            icon: "".into(),
            system_channel_flags: -1,
            rooms: Vec::new(),
            emojis: Vec::new(),
            members: Vec::new(),
            roles: Vec::new(),
            loaded: true,
            loading: false,
        }
    }

    pub fn member(&self, id: &str) -> Option<&Member> {
        self.members.iter().find(|m| &*m.id == id)
    }
}

#[derive(Debug)]
pub struct Workspace {
    id: Id,
    pub user: Text,
    groups: Vec<Group>,
    rooms: HashMap<Id, Room>,
    friends: Room,
    notifications: Room,
    tabs: Vec<Id>,
    current: Option<Id>,
    /// Most recent first.
    recent: VecDeque<Id>,
    closed: Vec<Id>,
    history: Vec<Id>,
    /// Index of the current entry in `history`.
    location: Option<usize>,
}

impl Workspace {
    pub fn new(id: impl Into<Id>, user: impl Into<Text>) -> Self {
        Self {
            id: id.into(),
            user: user.into(),
            groups: Vec::new(),
            rooms: HashMap::new(),
            friends: Room::page(FRIENDS_ID, "Friends"),
            notifications: Room::page(NOTIFICATIONS_ID, "Notifications"),
            tabs: Vec::new(),
            current: None,
            recent: VecDeque::new(),
            closed: Vec::new(),
            history: Vec::new(),
            location: None,
        }
    }

    /// The account id, `"demo"` for the local demo. Also the settings profile key.
    pub fn id(&self) -> &Id {
        &self.id
    }

    /// Names the account once Discord has said who signed in.
    pub fn set_id(&mut self, id: impl Into<Id>) {
        self.id = id.into();
    }

    pub fn is_demo(&self) -> bool {
        &*self.id == DEMO_ID
    }

    // Groups and rooms.

    pub fn groups(&self) -> &[Group] {
        &self.groups
    }

    pub fn group(&self, id: &str) -> Option<&Group> {
        self.groups.iter().find(|g| &*g.id == id)
    }

    pub fn group_mut(&mut self, id: &str) -> Option<&mut Group> {
        self.groups.iter_mut().find(|g| &*g.id == id)
    }

    /// Adds a group at the end, or replaces the details of an existing one. Returns its index.
    pub fn put_group(&mut self, mut group: Group) -> usize {
        if let Some(index) = self.groups.iter().position(|g| g.id == group.id) {
            group.rooms = std::mem::take(&mut self.groups[index].rooms);
            for id in &group.rooms {
                if let Some(room) = self.rooms.get_mut(id) {
                    room.group_name = group.name.clone();
                }
            }
            self.groups[index] = group;
            return index;
        }
        group.rooms.clear();
        self.groups.push(group);
        self.groups.len() - 1
    }

    /// Adds a room to a group. A known channel keeps its state and takes the new details.
    /// Returns `false` for an unknown group or a page id.
    pub fn add_room(&mut self, group: &str, room: Room) -> bool {
        let id = room.channel.id.clone();
        if matches!(&*id, FRIENDS_ID | NOTIFICATIONS_ID) {
            return false;
        }
        let Some(index) = self.groups.iter().position(|g| &*g.id == group) else {
            return false;
        };
        let (group_id, group_name) = (
            self.groups[index].id.clone(),
            self.groups[index].name.clone(),
        );
        match self.rooms.get_mut(&id) {
            Some(existing) => {
                if existing.group_id != group_id {
                    if let Some(old) = self.groups.iter_mut().find(|g| g.id == existing.group_id) {
                        old.rooms.retain(|r| *r != id);
                    }
                    self.groups[index].rooms.push(id);
                }
                existing.channel = room.channel;
                existing.group_id = group_id;
                existing.group_name = group_name;
            }
            None => {
                let mut room = room;
                room.group_id = group_id;
                room.group_name = group_name;
                self.groups[index].rooms.push(id.clone());
                self.rooms.insert(id, room);
            }
        }
        true
    }

    pub fn add_channel(&mut self, group: &str, channel: Channel) -> bool {
        self.add_room(group, Room::new(channel))
    }

    /// Forgets a room and takes it out of its group.
    pub fn remove_room(&mut self, id: &str) -> Option<Room> {
        self.forget(id);
        let room = self.rooms.remove(id)?;
        for group in &mut self.groups {
            group.rooms.retain(|r| &**r != id);
        }
        Some(room)
    }

    /// Removes a group and all of its rooms.
    pub fn remove_group(&mut self, id: &str) -> Option<Group> {
        let index = self.groups.iter().position(|g| &*g.id == id)?;
        for room in self.groups[index].rooms.clone() {
            self.remove_room(&room);
        }
        Some(self.groups.remove(index))
    }

    /// A channel room. Pages are not channels; see [`Workspace::tab`].
    pub fn room(&self, id: &str) -> Option<&Room> {
        self.rooms.get(id)
    }

    pub fn room_mut(&mut self, id: &str) -> Option<&mut Room> {
        self.rooms.get_mut(id)
    }

    /// Channel rooms in group order.
    pub fn rooms(&self) -> impl Iterator<Item = &Room> {
        self.groups
            .iter()
            .flat_map(|g| g.rooms.iter())
            .filter_map(|id| self.rooms.get(id))
    }

    /// A room or local page, as shown in a tab.
    pub fn tab(&self, id: &str) -> Option<&Room> {
        match id {
            FRIENDS_ID => Some(&self.friends),
            NOTIFICATIONS_ID => Some(&self.notifications),
            _ => self.rooms.get(id),
        }
    }

    // Tabs and navigation.

    pub fn tabs(&self) -> &[Id] {
        &self.tabs
    }

    pub fn current_id(&self) -> Option<&Id> {
        self.current.as_ref()
    }

    pub fn current(&self) -> Option<&Room> {
        self.current.as_deref().and_then(|id| self.tab(id))
    }

    /// The current channel; `None` while a page or nothing is shown.
    pub fn active_mut(&mut self) -> Option<&mut Room> {
        let id = self.current.as_deref()?;
        self.rooms.get_mut(id)
    }

    /// Shows a room or page in its tab, opening one if needed. `false` for an unknown id.
    pub fn open(&mut self, id: &str, layout: &Layout) -> bool {
        let Some(id) = self.tab(id).map(|r| r.channel.id.clone()) else {
            return false;
        };
        if self.location.is_none_or(|at| self.history[at] != id) {
            self.history.truncate(self.location.map_or(0, |at| at + 1));
            self.history.push(id.clone());
            if self.history.len() > NAVIGATION_LIMIT {
                self.history.remove(0);
            }
            self.location = Some(self.history.len() - 1);
        }
        if !self.tabs.contains(&id) {
            self.tabs.push(id.clone());
        }
        self.current = Some(id.clone());
        self.cache(&id, layout);
        true
    }

    /// Goes back (`-1`) or forward (`1`) through visited rooms.
    pub fn navigate(&mut self, direction: isize, layout: &Layout) -> bool {
        let target = self.location.map_or(-1, |at| at as isize) + direction;
        let Some(target) = usize::try_from(target)
            .ok()
            .filter(|&t| t < self.history.len())
        else {
            return false;
        };
        self.location = Some(target);
        let id = self.history[target].clone();
        self.open(&id, layout)
    }

    /// Marks a room as recently shown, also for a split pane. Beyond [`RECENT_ROOMS`], the
    /// least recent room that is neither current nor split loses its messages. The demo
    /// keeps everything.
    pub fn cache(&mut self, id: &str, layout: &Layout) {
        let Some(id) = self.rooms.get(id).map(|r| r.channel.id.clone()) else {
            return;
        };
        if let Some(at) = self.recent.iter().position(|r| *r == id) {
            self.recent.remove(at);
        }
        self.recent.push_front(id);
        if self.recent.len() <= RECENT_ROOMS || self.is_demo() {
            return;
        }
        let victim = self
            .recent
            .iter()
            .rposition(|id| self.current.as_ref() != Some(id) && !layout.is_split(id));
        if let Some(room) = victim.and_then(|at| self.recent.remove(at))
            && let Some(room) = self.rooms.get_mut(&room)
        {
            room.evict();
        }
    }

    pub fn is_cached(&self, id: &str) -> bool {
        self.recent.iter().any(|r| &**r == id)
    }

    /// Closes a tab, moving to the one that takes its place.
    pub fn close(&mut self, id: &str, layout: &Layout) -> bool {
        let Some(index) = self.tabs.iter().position(|t| &**t == id) else {
            return false;
        };
        let id = self.tabs.remove(index);
        let was_current = self.current.as_ref() == Some(&id);
        self.closed.push(id);
        if was_current {
            self.current = None;
            if let Some(next) = self
                .tabs
                .get(index.min(self.tabs.len().saturating_sub(1)))
                .cloned()
            {
                self.open(&next, layout);
            }
        }
        true
    }

    pub fn close_others(&mut self, keep: &str, layout: &Layout) {
        if !self.open(keep, layout) {
            return;
        }
        for id in self.tabs.clone() {
            if &*id != keep {
                self.close(&id, layout);
            }
        }
    }

    pub fn close_to_right(&mut self, id: &str, layout: &Layout) {
        let Some(index) = self.tabs.iter().position(|t| &**t == id) else {
            return;
        };
        let right = self.tabs[index + 1..].to_vec();
        for id in right.iter().rev() {
            self.close(id, layout);
        }
    }

    /// Reopens the most recently closed tab that still exists.
    pub fn reopen(&mut self, layout: &Layout) -> bool {
        while let Some(id) = self.closed.pop() {
            if self.open(&id, layout) {
                return true;
            }
        }
        false
    }

    /// Moves a tab left or right, stopping at the ends.
    pub fn move_tab(&mut self, id: &str, step: isize) -> bool {
        let Some(index) = self.tabs.iter().position(|t| &**t == id) else {
            return false;
        };
        let next = index.saturating_add_signed(step).min(self.tabs.len() - 1);
        let tab = self.tabs.remove(index);
        self.tabs.insert(next, tab);
        next != index
    }

    /// The tab `direction` places from the current one, wrapping around.
    pub fn cycle(&mut self, direction: isize, layout: &Layout) -> bool {
        let Some(index) = self
            .current
            .as_ref()
            .and_then(|c| self.tabs.iter().position(|t| t == c))
        else {
            return false;
        };
        let next = (index as isize + direction).rem_euclid(self.tabs.len() as isize) as usize;
        let id = self.tabs[next].clone();
        self.open(&id, layout)
    }

    /// Reopens the saved tabs and selects the saved room, or the first tab or room.
    pub fn restore(&mut self, enabled: bool, layout: &Layout) {
        let (tabs, selected) = if enabled {
            (layout.tabs.clone(), layout.current.clone())
        } else {
            (Vec::new(), None)
        };
        self.restore_tabs(&tabs, selected.as_deref(), false, layout);
    }

    /// With `waiting`, a selected room that has not arrived yet is not replaced.
    pub fn restore_tabs(
        &mut self,
        tabs: &[Id],
        selected: Option<&str>,
        waiting: bool,
        layout: &Layout,
    ) {
        let unique: IndexSet<&Id> = tabs.iter().collect();
        self.tabs = unique
            .into_iter()
            .filter(|id| self.tab(id).is_some())
            .cloned()
            .collect();
        let current = self.tabs.iter().find(|t| Some(&***t) == selected).cloned();
        if waiting && current.is_none() && selected.is_some() {
            return;
        }
        let room = current
            .or_else(|| self.tabs.first().cloned())
            .or_else(|| self.rooms().next().map(|r| r.channel.id.clone()));
        if let Some(room) = room
            && self.current.as_ref() != Some(&room)
        {
            self.open(&room, layout);
        }
    }

    /// Clears a room's content and drops it from tabs, history and the cache.
    pub fn forget(&mut self, id: &str) {
        self.recent.retain(|r| &**r != id);
        if let Some(room) = self.rooms.get_mut(id) {
            room.clear();
        }
        self.tabs.retain(|t| &**t != id);
        if self.current.as_deref() == Some(id) {
            self.current = None;
        }
        self.history.retain(|r| &**r != id);
        self.location = self
            .current
            .as_ref()
            .and_then(|c| self.history.iter().rposition(|r| r == c));
        self.closed.retain(|r| &**r != id);
    }

    /// Writes the tabs and the servers worth loading at startup into the layout.
    pub fn remember(&self, restore: bool, layout: &mut Layout) {
        layout.tabs = if restore {
            self.tabs.clone()
        } else {
            Vec::new()
        };
        layout.current = self.current.clone().filter(|_| restore);
        let mut wanted: std::collections::HashSet<&str> =
            layout.tabs.iter().map(|id| &**id).collect();
        wanted.extend(layout.stars.iter().map(|id| &**id));
        wanted.extend(layout.bookmarks.iter().map(|b| &*b.channel));
        let servers = self
            .groups
            .iter()
            .filter(|g| &*g.id != DM_GROUP_ID && g.rooms.iter().any(|r| wanted.contains(&**r)))
            .map(|g| g.id.clone())
            .collect();
        layout.servers = servers;
    }

    // Local read state.

    /// Marks a room unread on load when it has moved past what was read here.
    pub fn restore_unread(&mut self, id: &str, layout: &Layout, remember_read: bool) {
        let Some(room) = self.rooms.get_mut(id) else {
            return;
        };
        if remember_read
            && let Some(last) = room.channel.last_id.as_deref().filter(|l| !l.is_empty())
            && let Some(saved) = layout.read_through.get(id).filter(|s| !s.is_empty())
            && compare_ids(last, saved).is_gt()
            && room.unread == 0
        {
            room.unread = 1;
        }
    }

    /// Marks a room read. `explicit` is a user action, which also covers messages not loaded.
    /// `persist` is `remember_read` on a live account. Returns the newest id read.
    pub fn mark_read(
        &mut self,
        id: &str,
        layout: &mut Layout,
        explicit: bool,
        persist: bool,
    ) -> Option<Id> {
        let room = self.rooms.get_mut(id)?;
        if !room.at_latest && !explicit {
            return None;
        }
        let newest = room.channel.last_id.clone().filter(|l| !l.is_empty());
        let mut last = room
            .messages
            .last()
            .map(|p| p.id.clone())
            .or_else(|| newest.clone());
        if explicit {
            last = newest.or(last);
        }
        room.unread = 0;
        let last = last.filter(|l| !l.is_empty())?;
        if persist
            && layout
                .read_through
                .get(id)
                .is_none_or(|previous| previous.is_empty() || compare_ids(&last, previous).is_gt())
        {
            layout
                .read_through
                .insert(room.channel.id.clone(), last.clone());
        }
        Some(last)
    }

    /// Marks a room unread from a message.
    pub fn mark_unread(
        &mut self,
        id: &str,
        message: &str,
        layout: &mut Layout,
        persist: bool,
    ) -> bool {
        let Some(room) = self.rooms.get_mut(id) else {
            return false;
        };
        let Some(index) = room.position(message) else {
            return false;
        };
        room.unread = room.unread.max((room.messages.len() - index) as u32);
        if persist {
            let before = if index == 0 {
                "0".into()
            } else {
                room.messages[index - 1].id.clone()
            };
            layout.read_through.insert(room.channel.id.clone(), before);
        }
        true
    }
}
