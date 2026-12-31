//! What converting one room's messages needs to know: who and what the ids name, and how
//! times are written.

use super::locale::DateLocale;
use crate::store::LiveState;
use aaacord_content::times::TimestampStyle;
use aaacord_state::{Group, Room, Settings, Workspace};
use aaacord_types::{Id, Post, Role, Text};
use chrono::{DateTime, Local, NaiveDateTime, Utc};
use gpui::SharedString;
use std::collections::HashMap;

pub struct Context<'a> {
    pub workspace: &'a Workspace,
    pub settings: &'a Settings,
    pub room: &'a Room,
    pub live: &'a LiveState,
    /// Temporary button labels for invite cards that were just clicked.
    pub pending_invites: &'a HashMap<Id, SharedString>,
    pub now: DateTime<Utc>,
    pub locale: &'a DateLocale,
    /// Device pixels per logical pixel, for pictures decoded at their drawn size.
    pub scale: f32,
    /// Writes times in UTC instead of the system zone, so tests read the same anywhere.
    pub utc: bool,
}

impl Context<'_> {
    pub fn local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        if self.utc {
            at.naive_utc()
        } else {
            at.with_timezone(&Local).naive_local()
        }
    }

    fn group(&self) -> Option<&Group> {
        self.workspace.group(&self.room.group_id)
    }

    /// The name a message is signed with.
    pub fn author(&self, post: &Post) -> Text {
        match &post.nickname {
            Some(nick) if self.settings.nicknames && !nick.trim().is_empty() => nick.clone(),
            _ => post.author.clone(),
        }
    }

    /// The name a mention of `id` shows.
    pub fn user_name(&self, post: &Post, id: &str) -> Text {
        if id == &**self.workspace.id() {
            return self.workspace.user.clone();
        }
        if let Some((_, name)) = post.mentions.iter().find(|(user, _)| &**user == id) {
            return name.clone();
        }
        match self.group().and_then(|group| group.member(id)) {
            Some(member) if self.settings.nicknames => member.display().clone(),
            Some(member) => member.name.clone(),
            None => id.into(),
        }
    }

    pub fn role(&self, id: &str) -> Option<&Role> {
        self.group()
            .into_iter()
            .chain(self.workspace.groups())
            .find_map(|group| group.roles.iter().find(|role| &*role.id == id))
    }

    /// A `<t:…>` token as text.
    pub fn timestamp(&self, unix: i64, style: TimestampStyle) -> String {
        let Some(at) = DateTime::from_timestamp(unix, 0) else {
            return "<t:invalid>".to_string();
        };
        self.locale
            .timestamp(self.local(at), style, self.settings.clock24, at, self.now)
    }
}
