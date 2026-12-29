//! Friends, blocks and requests.

use crate::presence::Status;
use crate::ready::UserCache;
use crate::util::{cmp_ignore_case, non_empty, number, parse_time};
use aaacord_types::json::Json;
use aaacord_types::{Id, Relationship, RelationshipKind, Text, User};
use serde_json::Value;

/// Reads a public user object.
pub fn parse_user(data: &Value) -> User {
    let identity = data.field("primary_guild");
    User {
        id: data.str_("id").into(),
        name: data.display_name().into(),
        handle: data.text("username"),
        avatar: data.text("avatar"),
        banner: data.text("banner"),
        bio: data.text("bio"),
        pronouns: data.text("pronouns"),
        accent: number(data, "accent_color").and_then(|n| u32::try_from(n).ok()),
        bot: data.flag("bot"),
        flags: data.bits("public_flags").unwrap_or(0),
        tag: if identity.flag("identity_enabled") {
            identity.text("tag")
        } else {
            "".into()
        },
        tag_guild_id: identity.text("identity_guild_id"),
        tag_badge: identity.text("badge"),
    }
}

pub fn kind(value: i32) -> RelationshipKind {
    match value {
        1 => RelationshipKind::Friend,
        2 => RelationshipKind::Blocked,
        3 => RelationshipKind::Incoming,
        4 => RelationshipKind::Outgoing,
        other => RelationshipKind::Other(other),
    }
}

/// Reads a relationship. READY may omit `user` and give only `user_id`; the
/// cached account is used then. The relationship id is the user id.
pub fn parse_relationship(data: &Value, users: &UserCache) -> Option<Relationship> {
    let mut user = parse_user(data.field("user"));
    let id: Id = non_empty(data.str_("id"))
        .or_else(|| non_empty(data.str_("user_id")))
        .or_else(|| non_empty(&user.id))?
        .into();
    if user.name.is_empty()
        && let Some(cached) = users.get(&id)
    {
        user.name = cached.name.clone();
        user.handle = cached.handle.clone();
        user.avatar = cached.avatar.clone();
        user.bot = cached.bot;
    }
    user.id = id;
    Some(Relationship {
        user,
        kind: kind(number(data, "type").unwrap_or(0)),
        nickname: data.text("nickname"),
        note: data.text("note"),
        spam: data.flag("is_spam_request"),
        stranger: data.flag("stranger_request"),
        since: parse_time(data.str_("since")),
    })
}

/// Name shown in friend lists: display name, else username, else id.
pub fn name(relationship: &Relationship) -> &Text {
    let user = &relationship.user;
    if !user.name.is_empty() {
        &user.name
    } else if !user.handle.is_empty() {
        &user.handle
    } else {
        &user.id
    }
}

#[derive(Debug, Default)]
pub struct Relationships {
    list: Vec<Relationship>,
}

impl Relationships {
    pub fn all(&self) -> &[Relationship] {
        &self.list
    }
    pub fn get(&self, user: &str) -> Option<&Relationship> {
        self.list.iter().find(|r| &*r.user.id == user)
    }
    pub fn clear(&mut self) {
        self.list.clear();
    }

    /// Replaces the list from `READY.relationships` or `users/@me/relationships`.
    pub fn replace(&mut self, rows: &[Value], users: &UserCache) {
        self.list = rows
            .iter()
            .filter_map(|row| parse_relationship(row, users))
            .collect();
    }

    /// `RELATIONSHIP_ADD`, `_UPDATE` and `_REMOVE`. Returns whether the list changed.
    /// An update without a `user` object keeps the account already known.
    pub fn apply(&mut self, event: &str, data: &Value, users: &UserCache) -> bool {
        let Some(mut item) = parse_relationship(data, users) else {
            return false;
        };
        let index = self.list.iter().position(|r| r.user.id == item.user.id);
        match (event, index) {
            ("RELATIONSHIP_REMOVE", Some(index)) => {
                self.list.remove(index);
            }
            ("RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE", Some(index)) => {
                if !data.field("user").is_object() && !self.list[index].user.name.is_empty() {
                    item.user = self.list[index].user.clone();
                }
                self.list[index] = item;
            }
            ("RELATIONSHIP_ADD" | "RELATIONSHIP_UPDATE", None) => self.list.push(item),
            _ => return false,
        }
        true
    }

    fn of_kind(&self, kind: RelationshipKind) -> Vec<&Relationship> {
        let mut result: Vec<&Relationship> = self.list.iter().filter(|r| r.kind == kind).collect();
        result.sort_by(|a, b| cmp_ignore_case(name(a), name(b)));
        result
    }

    /// Friends by status, then name.
    pub fn friends(&self, status: impl Fn(&str) -> Status) -> Vec<&Relationship> {
        let mut result = self.of_kind(RelationshipKind::Friend);
        result.sort_by_key(|r| status(&r.user.id).rank());
        result
    }
    pub fn online_friends(&self, status: impl Fn(&str) -> Status) -> Vec<&Relationship> {
        let mut result = self.friends(&status);
        result.retain(|r| status(&r.user.id).is_online());
        result
    }
    pub fn incoming(&self) -> Vec<&Relationship> {
        self.of_kind(RelationshipKind::Incoming)
    }
    pub fn outgoing(&self) -> Vec<&Relationship> {
        self.of_kind(RelationshipKind::Outgoing)
    }
    pub fn blocked(&self) -> Vec<&Relationship> {
        self.of_kind(RelationshipKind::Blocked)
    }
    pub fn pending_count(&self) -> usize {
        self.list
            .iter()
            .filter(|r| r.kind == RelationshipKind::Incoming)
            .count()
    }
}
