//! Who is typing, with expiry. The caller sets one timer for [`Typing::next_expiry`].

use crate::util::non_empty;
use aaacord_types::json::Json;
use aaacord_types::{Id, Text};
use serde_json::Value;
use std::time::{Duration, Instant};

pub const TYPING_TTL: Duration = Duration::from_secs(10);

/// The name a `TYPING_START` carries: the server nickname (when nicknames are
/// shown) or the account's display name. `None` when the payload has no member.
pub fn typing_name(data: &Value, nicknames: bool) -> Option<Text> {
    let member = data.field("member");
    let nick = if nicknames { member.str_("nick") } else { "" };
    non_empty(nick)
        .or_else(|| non_empty(member.field("user").display_name()))
        .map(Into::into)
}

#[derive(Debug)]
struct Typist {
    channel: Id,
    user: Id,
    name: Text,
    until: Instant,
}

fn channels(gone: impl Iterator<Item = Typist>) -> Vec<Id> {
    let mut found = Vec::new();
    for typist in gone {
        if !found.contains(&typist.channel) {
            found.push(typist.channel);
        }
    }
    found
}

#[derive(Debug, Default)]
pub struct Typing {
    typists: Vec<Typist>,
}

impl Typing {
    pub fn start(&mut self, channel: &str, user: &str, name: Text, now: Instant) {
        let until = now + TYPING_TTL;
        match self
            .typists
            .iter_mut()
            .find(|t| &*t.channel == channel && &*t.user == user)
        {
            Some(typist) => {
                typist.name = name;
                typist.until = until;
            }
            None => self.typists.push(Typist {
                channel: channel.into(),
                user: user.into(),
                name,
                until,
            }),
        }
    }

    /// The user sent a message. Returns whether an indicator went away.
    pub fn end(&mut self, channel: &str, user: &str) -> bool {
        let before = self.typists.len();
        self.typists
            .retain(|t| !(&*t.channel == channel && &*t.user == user));
        before != self.typists.len()
    }

    /// Forgets everyone. Returns the channels that showed someone.
    #[must_use = "these channels show a line that has to go"]
    pub fn clear(&mut self) -> Vec<Id> {
        channels(self.typists.drain(..))
    }

    /// Drops expired entries and those in channels no longer open. Returns the channels
    /// whose line changed, which need not be the one in front.
    #[must_use = "these channels show a line that has to change"]
    pub fn sweep(&mut self, now: Instant, open: impl Fn(&str) -> bool) -> Vec<Id> {
        channels(
            self.typists
                .extract_if(.., |t| t.until <= now || !open(&t.channel)),
        )
    }

    /// When the last person in a channel stops being shown.
    pub fn until(&self, channel: &str) -> Option<Instant> {
        self.typists
            .iter()
            .filter(|t| &*t.channel == channel)
            .map(|t| t.until)
            .max()
    }

    pub fn next_expiry(&self) -> Option<Instant> {
        self.typists.iter().map(|t| t.until).min()
    }

    pub fn names<'a>(&'a self, channel: &'a str, now: Instant) -> impl Iterator<Item = &'a Text> {
        self.typists
            .iter()
            .filter(move |t| &*t.channel == channel && t.until > now)
            .map(|t| &t.name)
    }

    /// The indicator line, or `None` when nobody is typing.
    pub fn line(&self, channel: &str, now: Instant) -> Option<String> {
        let names: Vec<&Text> = self.names(channel, now).take(3).collect();
        match names.as_slice() {
            [] => None,
            [one] => Some(format!("{one} is typing…")),
            [one, two] => Some(format!("{one} and {two} are typing…")),
            _ => Some("Several people are typing…".into()),
        }
    }
}
