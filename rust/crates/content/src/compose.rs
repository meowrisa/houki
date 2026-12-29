//! What the composer needs: `allowed_mentions` for outgoing text, and `@`, `#`
//! and `:` completion.

use crate::emoji::{EmojiEntry, common_entries, custom_entries};
use crate::text::{contains_ignore_case, utf16_len};
use aaacord_types::{Channel, CustomEmoji, Id, Member, Role, RoomKind, is_snowflake};
use serde_json::{Value, json};
use std::collections::HashMap;

/// The `allowed_mentions` object: only what the text visibly names may ping, and
/// a reply never pings its author.
pub fn allowed_mentions(text: &str) -> Value {
    let mut parse = Vec::new();
    if text
        .match_indices("<@")
        .any(|(at, _)| !text[at + 2..].starts_with('&'))
    {
        parse.push("users");
    }
    if text.contains("<@&") {
        parse.push("roles");
    }
    if text.contains("@here") || text.contains("@everyone") {
        parse.push("everyone");
    }
    json!({ "parse": parse, "replied_user": false })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// `@`
    Mention,
    /// `#`
    Channel,
    /// `:`, once two characters follow it.
    Emoji,
}

/// The token being typed. `start..end` covers the trigger and the query.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Completion {
    pub start: usize,
    pub end: usize,
    pub trigger: Trigger,
    pub query: String,
}

/// Finds a completion token ending at the caret, a byte offset. None while text
/// is selected or inside inline code.
pub fn completion_at(text: &str, caret: usize, has_selection: bool) -> Option<Completion> {
    let before = text.get(..caret).filter(|_| !has_selection)?;
    let start = before.rfind(['@', '#', ':'])?;
    let query = &before[start + 1..];
    let trigger = match before.as_bytes()[start] {
        b'@' => Trigger::Mention,
        b'#' => Trigger::Channel,
        _ if utf16_len(query) >= 2 => Trigger::Emoji,
        _ => return None,
    };
    let opens = before[..start]
        .chars()
        .next_back()
        .is_none_or(|c| c.is_whitespace() || c == '(' || c == '[');
    let broken = query
        .chars()
        .any(|c| c.is_whitespace() || c == '<' || c == '>');
    if !opens || broken || before[..start].matches('`').count() % 2 != 0 {
        return None;
    }
    Some(Completion {
        start,
        end: caret,
        trigger,
        query: query.to_owned(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CandidateKind {
    Channel,
    Emoji,
    User,
    Role,
    /// `@here` and `@everyone`.
    Special,
    /// Inserts the current time as a timestamp token.
    Time,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub label: String,
    pub detail: String,
    /// What replaces the token. See [`Candidate::insert_text`].
    pub insert: String,
    pub kind: CandidateKind,
    /// Set for roles, to draw the icon.
    pub role: Option<Id>,
}

impl Candidate {
    pub fn insert_text(&self, now_unix: i64) -> String {
        if self.kind == CandidateKind::Time {
            format!("<t:{now_unix}:f>")
        } else {
            self.insert.clone()
        }
    }
}

/// What may be suggested in the active room. The caller decides which members
/// can see the room.
#[derive(Clone, Copy, Debug)]
pub struct CompletionSources<'a> {
    /// The guild's channels; empty in direct messages.
    pub channels: &'a [&'a Channel],
    pub members: &'a [&'a Member],
    pub roles: &'a [&'a Role],
    /// Guild `(id, name)`; `None` in direct messages.
    pub guild: Option<(&'a str, &'a str)>,
    pub custom_emoji: &'a [CustomEmoji],
    pub emoji_usage: Option<&'a HashMap<String, u32>>,
    pub self_id: &'a str,
    /// Also allows roles that are not mentionable.
    pub mention_everyone: bool,
    pub nicknames: bool,
}

fn matches(value: &str, query: &str) -> bool {
    query.is_empty() || contains_ignore_case(value, &query.to_lowercase())
}

fn starts(value: &str, query: &str) -> bool {
    value.to_lowercase().starts_with(&query.to_lowercase())
}

/// `<@id>` for a real id, plain text for a synthetic one.
fn reference(sigil: &str, id: &str, plain: &str, name: &str) -> String {
    if is_snowflake(id) {
        format!("<{sigil}{id}>")
    } else {
        format!("{plain}{name}")
    }
}

fn candidate(kind: CandidateKind, label: &str, detail: &str, insert: String) -> Candidate {
    Candidate {
        label: label.to_owned(),
        detail: detail.to_owned(),
        insert,
        kind,
        role: None,
    }
}

fn channels(query: &str, sources: &CompletionSources<'_>) -> Vec<Candidate> {
    let mut found: Vec<&Channel> = sources
        .channels
        .iter()
        .copied()
        .filter(|c| !c.kind.is_dm() && c.kind != RoomKind::Page && matches(&c.name, query))
        .collect();
    found.sort_by_cached_key(|c| (!starts(&c.name, query), c.name.to_uppercase()));
    found
        .into_iter()
        .take(8)
        .map(|c| {
            let detail = match c.kind {
                RoomKind::Thread => "Thread",
                kind if kind.is_voice() => "Voice",
                _ => c.category.as_deref().unwrap_or(""),
            };
            let insert = reference("#", &c.id, "#", &c.name);
            candidate(CandidateKind::Channel, &c.name, detail, insert)
        })
        .collect()
}

fn emoji(query: &str, sources: &CompletionSources<'_>) -> Vec<Candidate> {
    let spaced = query.replace('_', " ");
    let guild = sources.guild.map(|(_, name)| name);
    let custom = guild.map_or_else(Vec::new, |_| custom_entries(sources.custom_emoji));
    let mut found: Vec<EmojiEntry> = custom
        .into_iter()
        .chain(common_entries())
        .filter(|e| matches(&e.name, query) || matches(&e.name, &spaced))
        .collect();
    found.sort_by_cached_key(|e| {
        let used = sources
            .emoji_usage
            .and_then(|usage| usage.get(&e.token))
            .copied()
            .unwrap_or(0);
        (
            e.name.to_lowercase() != spaced.to_lowercase(),
            e.custom.is_none(),
            !starts(&e.name, &spaced),
            std::cmp::Reverse(used),
        )
    });
    found
        .into_iter()
        .take(8)
        .map(|e| {
            let detail = e.custom.as_ref().and(guild).unwrap_or("");
            let label = e.shortcode();
            candidate(CandidateKind::Emoji, &label, detail, e.token)
        })
        .collect()
}

fn mentions(query: &str, sources: &CompletionSources<'_>) -> Vec<Candidate> {
    let mut people: Vec<&Member> = sources
        .members
        .iter()
        .copied()
        .filter(|m| {
            &*m.id != sources.self_id
                && !m.display().is_empty()
                && [m.display(), &m.name, &m.handle]
                    .iter()
                    .any(|value| matches(value, query))
        })
        .collect();
    people.sort_by_cached_key(|m| (!starts(m.display(), query), m.display().to_uppercase()));
    let mut list: Vec<Candidate> = people
        .into_iter()
        .take(8)
        .map(|m| {
            let label = if sources.nicknames {
                m.display()
            } else {
                &m.name
            };
            let detail = if m.handle.is_empty() {
                String::new()
            } else {
                format!("@{}", m.handle)
            };
            let insert = reference("@", &m.id, "@", label);
            candidate(CandidateKind::User, label, &detail, insert)
        })
        .collect();

    if let Some((guild_id, _)) = sources.guild {
        let everyone = sources.mention_everyone;
        let mut roles: Vec<&Role> = sources
            .roles
            .iter()
            .copied()
            .filter(|r| {
                &*r.id != guild_id
                    && !r.name.is_empty()
                    && (everyone || r.mentionable)
                    && matches(&r.name, query)
            })
            .collect();
        roles.sort_by_cached_key(|r| (!starts(&r.name, query), std::cmp::Reverse(r.position)));
        list.extend(roles.into_iter().take(3).map(|r| Candidate {
            role: Some(r.id.clone()),
            ..candidate(
                CandidateKind::Role,
                &r.name,
                "Role",
                reference("@&", &r.id, "@", &r.name),
            )
        }));
        for (word, detail) in [("here", "Online members"), ("everyone", "All members")] {
            if everyone && matches(word, query) {
                let insert = format!("@{word}");
                list.push(candidate(CandidateKind::Special, word, detail, insert));
            }
        }
    }
    if matches("time", query) {
        let insert = "@time".to_owned();
        list.push(candidate(
            CandidateKind::Time,
            "time",
            "Insert a timestamp",
            insert,
        ));
    }
    list
}

/// Ranked suggestions for a completion token.
pub fn candidates(completion: &Completion, sources: &CompletionSources<'_>) -> Vec<Candidate> {
    let query = &completion.query;
    match completion.trigger {
        Trigger::Channel => channels(query, sources),
        Trigger::Emoji => emoji(query, sources),
        Trigger::Mention => mentions(query, sources),
    }
}

/// Replaces the token with `insert` and a following space. Returns the new text
/// and caret, or `None` if the result would exceed `max_length` UTF-16 units or
/// the completion no longer fits the text.
pub fn apply_completion(
    text: &str,
    completion: &Completion,
    insert: &str,
    max_length: usize,
) -> Option<(String, usize)> {
    let head = text.get(..completion.start)?;
    text.get(completion.start..completion.end)?;
    let tail = &text[completion.end..];
    let space = if tail.starts_with(char::is_whitespace) {
        ""
    } else {
        " "
    };
    let result = format!("{head}{insert}{space}{tail}");
    let caret = head.len() + insert.len() + space.len();
    (utf16_len(&result) <= max_length).then_some((result, caret))
}
