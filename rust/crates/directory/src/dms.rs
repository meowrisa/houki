//! Direct and group direct messages: titles, recipients and list order.

use crate::ready::{CachedUser, UserCache};
use crate::util::{has, non_empty, number};
use aaacord_types::json::Json;
use aaacord_types::{Access, Channel, Id, Member, RoomKind, Text, compare_ids};
use serde_json::Value;
use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};

/// A private conversation. `channel.recipients` excludes the signed-in user.
#[derive(Clone, Debug, PartialEq)]
pub struct DirectRoom {
    pub channel: Channel,
    /// The group's explicit name, empty when it is named after its people.
    pub title: Text,
}

impl DirectRoom {
    fn new(id: &str) -> Self {
        let mut channel = Channel::new(id, "", RoomKind::Dm);
        channel.access = Access {
            stream: true,
            ..Access::DEFAULT
        };
        Self {
            channel,
            title: "".into(),
        }
    }

    pub fn is_group(&self) -> bool {
        self.channel.kind == RoomKind::GroupDm
    }

    /// The other person of a one-to-one conversation.
    pub fn peer(&self) -> Option<&Member> {
        self.channel.recipients.first().filter(|_| !self.is_group())
    }

    fn recipient(&self, id: &str) -> Option<&Member> {
        self.channel.recipients.iter().find(|m| &*m.id == id)
    }

    /// Reads a channel object over an existing room; absent fields keep old values.
    fn read(mut self, data: &Value, me: &str, users: &UserCache) -> Self {
        let group = number(data, "type").unwrap_or(if self.is_group() { 3 } else { 1 }) == 3;
        self.channel.kind = if group {
            RoomKind::GroupDm
        } else {
            RoomKind::Dm
        };
        if has(data, "name") {
            self.title = data.text("name");
        }
        if let Some(last) = non_empty(data.str_("last_message_id")) {
            self.advance(last);
        }
        let listed = data.field("recipients").is_array() || data.field("recipient_ids").is_array();
        let rows = || {
            data.list("recipients")
                .iter()
                .chain(data.list("recipient_ids"))
        };
        let row_id = |row: &Value| match row {
            Value::String(id) => id.clone(),
            _ => row.str_("id").to_owned(),
        };
        if listed {
            let mut seen = HashSet::new();
            let mut people = Vec::new();
            for row in rows() {
                let id = row_id(row);
                if id.is_empty() || id == me || !seen.insert(id.clone()) {
                    continue;
                }
                let known = users.get(id.as_str());
                people.push(recipient(row, &id, known, self.recipient(&id), None));
            }
            self.channel.recipients = people;
        }
        if data.field("nicks").is_array() {
            let nicks: HashMap<&str, &str> = data
                .list("nicks")
                .iter()
                .filter_map(|row| Some((non_empty(row.str_("id"))?, row.str_("nick"))))
                .collect();
            for person in &mut self.channel.recipients {
                person.nick = nicks.get(&*person.id).copied().unwrap_or("").into();
            }
        }
        self.retitle();
        if !group && self.channel.recipients.is_empty() {
            let label = data
                .list("recipients")
                .iter()
                .map(Json::display_name)
                .find(|n| !n.is_empty())
                .map(Text::from)
                .or_else(|| {
                    data.list("recipient_ids")
                        .iter()
                        .filter_map(|row| users.get(row_id(row).as_str()))
                        .map(|u| u.name.clone())
                        .find(|n| !n.is_empty())
                });
            if let Some(label) = label {
                self.channel.name = label;
            }
        }
        self
    }

    /// Applies `CHANNEL_RECIPIENT_ADD` or `_REMOVE` to a group. Returns false when
    /// the signed-in user left, so the room should be removed.
    pub fn change_recipient(&mut self, user: &Value, me: &str, added: bool, nick: &str) -> bool {
        let id = user.str_("id");
        if id.is_empty() || !self.is_group() {
            return true;
        }
        if id == me {
            return added;
        }
        let at = self.channel.recipients.iter().position(|m| &*m.id == id);
        if added {
            let person = recipient(user, id, None, self.recipient(id), non_empty(nick));
            match at {
                Some(at) => self.channel.recipients[at] = person,
                None => self.channel.recipients.push(person),
            }
        } else if let Some(at) = at {
            self.channel.recipients.remove(at);
        }
        self.retitle();
        true
    }

    fn retitle(&mut self) {
        let group = self.is_group();
        let name: Text = if !self.title.is_empty() {
            self.title.clone()
        } else {
            self.channel
                .recipients
                .iter()
                .map(|m| &**m.display())
                .collect::<Vec<_>>()
                .join(", ")
                .into()
        };
        self.channel.name = match () {
            () if !name.is_empty() => name,
            () if group => "Group DM".into(),
            () => self.channel.id.clone(),
        };
        self.channel.topic = if group {
            format!("{} members", self.channel.recipients.len() + 1).into()
        } else {
            "".into()
        };
    }

    fn advance(&mut self, message: &str) {
        if self
            .channel
            .last_id
            .as_deref()
            .is_none_or(|last| compare_ids(message, last) == Ordering::Greater)
        {
            self.channel.last_id = Some(message.into());
        }
    }
}

fn recipient(
    user: &Value,
    id: &str,
    known: Option<&CachedUser>,
    old: Option<&Member>,
    nick: Option<&str>,
) -> Member {
    let pick = |new: &str, known: Option<&Text>, old: Option<&Text>| -> Option<Text> {
        non_empty(new)
            .map(Into::into)
            .or_else(|| known.cloned())
            .or_else(|| old.cloned())
    };
    let handle = pick(
        user.str_("username"),
        known.map(|k| &k.handle),
        old.map(|o| &o.handle),
    )
    .unwrap_or_else(|| "".into());
    let name = pick(
        user.display_name(),
        known.map(|k| &k.name),
        old.map(|o| &o.name),
    )
    .unwrap_or_else(|| handle.clone());
    Member {
        id: id.into(),
        name: if name.is_empty() {
            "Unknown user".into()
        } else {
            name
        },
        handle,
        avatar: if has(user, "avatar") {
            user.text("avatar")
        } else {
            known
                .map(|k| k.avatar.clone())
                .or_else(|| old.map(|o| o.avatar.clone()))
                .unwrap_or_else(|| "".into())
        },
        nick: nick
            .map(Into::into)
            .or_else(|| old.map(|o| o.nick.clone()))
            .unwrap_or_else(|| "".into()),
        guild_avatar: "".into(),
        roles: Vec::new(),
        bot: if has(user, "bot") {
            user.flag("bot")
        } else {
            known
                .map(|k| k.bot)
                .or_else(|| old.map(|o| o.bot))
                .unwrap_or(false)
        },
    }
}

/// What a private channel event did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum DirectChange {
    Created(Id),
    Updated(Id),
    Removed(Id),
}

#[derive(Debug, Default)]
pub struct DirectRooms {
    /// Arrival order; new conversations from events go to the front.
    rooms: Vec<DirectRoom>,
}

impl DirectRooms {
    pub fn all(&self) -> &[DirectRoom] {
        &self.rooms
    }
    pub fn get(&self, id: &str) -> Option<&DirectRoom> {
        self.rooms.iter().find(|r| &*r.channel.id == id)
    }
    fn position(&self, id: &str) -> Option<usize> {
        self.rooms.iter().position(|r| &*r.channel.id == id)
    }
    pub fn clear(&mut self) {
        self.rooms.clear();
    }

    /// Adds or refreshes private channels from `READY`, lazy channels or REST,
    /// appending unknown ones. Returns the ids added.
    pub fn merge(&mut self, channels: &[Value], me: &str, users: &UserCache) -> Vec<Id> {
        let mut index: HashMap<Id, usize> = self
            .rooms
            .iter()
            .enumerate()
            .map(|(i, r)| (r.channel.id.clone(), i))
            .collect();
        let mut added = Vec::new();
        for data in channels {
            if !matches!(number(data, "type"), Some(1 | 3)) {
                continue;
            }
            let Some(id) = data.id("id") else { continue };
            match index.get(&id) {
                Some(&at) => {
                    let room = std::mem::replace(&mut self.rooms[at], DirectRoom::new(""));
                    self.rooms[at] = room.read(data, me, users);
                }
                None => {
                    index.insert(id.clone(), self.rooms.len());
                    self.rooms.push(DirectRoom::new(&id).read(data, me, users));
                    added.push(id);
                }
            }
        }
        added
    }

    pub fn retain(&mut self, keep: impl Fn(&str) -> bool) -> Vec<Id> {
        let mut removed = Vec::new();
        self.rooms.retain(|r| {
            let kept = keep(&r.channel.id);
            if !kept {
                removed.push(r.channel.id.clone());
            }
            kept
        });
        removed
    }

    /// `CHANNEL_CREATE`, `_UPDATE`, `_DELETE` and `_RECIPIENT_*` without a guild.
    pub fn apply(
        &mut self,
        event: &str,
        data: &Value,
        me: &str,
        users: &UserCache,
    ) -> Option<DirectChange> {
        let recipient_event = matches!(event, "CHANNEL_RECIPIENT_ADD" | "CHANNEL_RECIPIENT_REMOVE");
        let id = data.str_(if recipient_event { "channel_id" } else { "id" });
        if id.is_empty() {
            return None;
        }
        let at = self.position(id);
        if event == "CHANNEL_DELETE" {
            let room = self.rooms.remove(at?);
            return Some(DirectChange::Removed(room.channel.id));
        }
        if recipient_event {
            let at = at?;
            let added = event == "CHANNEL_RECIPIENT_ADD";
            let nick = if added { data.str_("nick") } else { "" };
            let room = &mut self.rooms[at];
            return Some(
                if room.change_recipient(data.field("user"), me, added, nick) {
                    DirectChange::Updated(room.channel.id.clone())
                } else {
                    DirectChange::Removed(self.rooms.remove(at).channel.id)
                },
            );
        }
        let private = matches!(number(data, "type"), Some(1 | 3));
        match at {
            Some(at) if private || event == "CHANNEL_UPDATE" => {
                let room = std::mem::replace(&mut self.rooms[at], DirectRoom::new(""));
                self.rooms[at] = room.read(data, me, users);
                Some(DirectChange::Updated(self.rooms[at].channel.id.clone()))
            }
            None if private => {
                let room = DirectRoom::new(id).read(data, me, users);
                let id = room.channel.id.clone();
                self.rooms.insert(0, room);
                Some(DirectChange::Created(id))
            }
            _ => None,
        }
    }

    /// Records a new message. Returns false for an unknown conversation.
    pub fn note_message(&mut self, channel: &str, message: &str) -> bool {
        let Some(at) = self.position(channel) else {
            return false;
        };
        self.rooms[at].advance(message);
        true
    }
}

/// Conversations in the saved order; ones it does not list follow in their own order.
pub fn ordered<'a>(rooms: &'a [DirectRoom], saved: &[Id]) -> Vec<&'a DirectRoom> {
    let rank: HashMap<&str, usize> = saved
        .iter()
        .enumerate()
        .rev()
        .map(|(i, id)| (&**id, i))
        .collect();
    let mut result: Vec<&DirectRoom> = rooms.iter().collect();
    result.sort_by_key(|r| rank.get(&*r.channel.id).copied().unwrap_or(usize::MAX));
    result
}

/// Moves `fresh` conversations to the top of the saved order, keeping their order.
/// Returns false when nothing needs saving.
pub fn promote(saved: &mut Vec<Id>, rooms: &[DirectRoom], fresh: &[Id]) -> bool {
    let known: HashSet<&str> = rooms.iter().map(|r| &*r.channel.id).collect();
    let fresh: Vec<&Id> = fresh.iter().filter(|id| known.contains(&***id)).collect();
    if fresh.is_empty() {
        return false;
    }
    let order: Vec<Id> = ordered(rooms, saved)
        .into_iter()
        .map(|r| r.channel.id.clone())
        .collect();
    if order.iter().take(fresh.len()).eq(fresh.iter().copied()) {
        return false;
    }
    let moved: HashSet<&str> = fresh.iter().map(|id| &***id).collect();
    *saved = fresh
        .iter()
        .map(|&id| id.clone())
        .chain(order.iter().filter(|id| !moved.contains(&***id)).cloned())
        .collect();
    true
}
