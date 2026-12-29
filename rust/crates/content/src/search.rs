//! The local filter over loaded messages: words, `"quoted phrases"` and
//! `from:`, `in:`, `mentions:`, `has:`, `is:`, `before:`, `after:`, `on:`.

use crate::text::contains_ignore_case;
use aaacord_types::{Id, Post};
use chrono::{NaiveDate, TimeZone};

/// The room a message is in, as the filter sees it.
#[derive(Clone, Copy, Debug)]
pub struct SearchRoom<'a> {
    pub id: &'a str,
    /// `#general` or a person's name.
    pub label: &'a str,
    /// Server or section name.
    pub group: &'a str,
    pub dm: bool,
}

/// Splits on whitespace, keeping quoted text together and dropping the quotes. A
/// quote without a partner separates words.
fn terms(query: &str) -> Vec<String> {
    let mut terms = Vec::new();
    let mut term = String::new();
    let mut rest = query;
    while let Some(c) = rest.chars().next() {
        rest = &rest[c.len_utf8()..];
        if c == '"'
            && let Some(close) = rest.find('"')
        {
            term.push_str(&rest[..close]);
            rest = &rest[close + 1..];
        } else if c == '"' || c.is_whitespace() {
            if !term.is_empty() {
                terms.push(std::mem::take(&mut term));
            }
        } else {
            term.push(c);
        }
    }
    if !term.is_empty() {
        terms.push(term);
    }
    terms
}

fn date(value: &str) -> Option<NaiveDate> {
    (value.len() == 10)
        .then(|| NaiveDate::parse_from_str(value, "%Y-%m-%d").ok())
        .flatten()
}

/// A parsed query. Every term must match.
#[derive(Clone, Debug)]
pub struct MessageFilter {
    terms: Vec<String>,
    self_id: Id,
}

impl MessageFilter {
    pub fn new(query: &str, self_id: impl Into<Id>) -> Self {
        Self {
            terms: terms(query),
            self_id: self_id.into(),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.terms.is_empty()
    }

    /// `zone` decides which day `before:`, `after:` and `on:` mean.
    pub fn matches<Tz: TimeZone>(&self, room: SearchRoom<'_>, post: &Post, zone: &Tz) -> bool {
        self.terms
            .iter()
            .all(|term| self.term_matches(term, room, post, zone))
    }

    fn term_matches<Tz: TimeZone>(
        &self,
        term: &str,
        room: SearchRoom<'_>,
        post: &Post,
        zone: &Tz,
    ) -> bool {
        let (key, value) = match term.split_once(':') {
            Some((key, value)) if !key.is_empty() => (key.to_lowercase(), value),
            _ => (String::new(), term),
        };
        let needle = value.to_lowercase();
        let has = |field: &str| contains_ignore_case(field, &needle);
        let me_or = |value| if value == "me" { &*self.self_id } else { value };
        match key.as_str() {
            "from" if value == "me" => post.user_id == self.self_id,
            "from" => {
                &*post.user_id == value
                    || has(&post.author)
                    || has(&post.handle)
                    || post.nickname.as_deref().is_some_and(has)
            }
            "in" => has(room.label) || has(room.group) || room.id == value,
            "mentions" => {
                let id = me_or(value);
                post.mentioned_everyone || post.mentions.iter().any(|(known, _)| &**known == id)
            }
            "has" => match needle.as_str() {
                "file" => !post.attachments.is_empty() || post.landscape,
                "image" => post.landscape || post.attachments.iter().any(|a| a.is_image()),
                "link" => {
                    let text = post.text.to_lowercase();
                    text.contains("https://") || text.contains("http://")
                }
                "embed" => !post.embeds.is_empty(),
                "reaction" => !post.reactions.is_empty(),
                "reply" => post.quote.is_some(),
                _ => false,
            },
            "is" => match value {
                "pinned" => post.pinned,
                "edited" => post.edited,
                "dm" => room.dm,
                _ => false,
            },
            "before" | "after" | "on" => date(value).is_some_and(|wanted| {
                let day = post.at.with_timezone(zone).date_naive();
                match key.as_str() {
                    "before" => day < wanted,
                    "after" => day > wanted,
                    _ => day == wanted,
                }
            }),
            _ => {
                let needle = term.to_lowercase();
                let has = |field: &str| contains_ignore_case(field, &needle);
                has(&post.author)
                    || has(&post.text)
                    || post.nickname.as_deref().is_some_and(has)
                    || post.quote.as_deref().is_some_and(has)
                    || post.attachments.iter().any(|a| has(&a.name))
            }
        }
    }
}
