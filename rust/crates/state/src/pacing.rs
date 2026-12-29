//! Send pacing and unconfirmed-send protection. Pure: the caller
//! supplies `now`.

use aaacord_types::Id;
use chrono::{DateTime, TimeDelta, Utc};
use std::collections::HashMap;
use std::time::Duration;

pub const GAP: TimeDelta = TimeDelta::seconds(1);
pub const REPEAT_WINDOW: TimeDelta = TimeDelta::seconds(5);
pub const BURST_WINDOW: TimeDelta = TimeDelta::seconds(10);
pub const BURST_LIMIT: usize = 4;
pub const MINUTE_WINDOW: TimeDelta = TimeDelta::seconds(60);
pub const MINUTE_LIMIT: usize = 15;
pub const UNCONFIRMED_RETRY: TimeDelta = TimeDelta::seconds(2);
pub const UNCONFIRMED_WINDOW: TimeDelta = TimeDelta::seconds(60);
/// Entries of send history kept.
const HISTORY_LIMIT: usize = 100;

/// The room's previous send: when, and what text.
pub type Last<'a> = Option<(DateTime<Utc>, &'a str)>;

/// How long to hold a message so it lands outside every pacing window.
/// `history` holds recent send times across all rooms.
pub fn send_delay(
    last: Last<'_>,
    now: DateTime<Utc>,
    text: &str,
    history: &[DateTime<Utc>],
) -> Duration {
    let mut delay = TimeDelta::zero();
    if let Some((at, previous)) = last {
        if !previous.is_empty() && text == previous {
            delay = delay.max(REPEAT_WINDOW - (now - at));
        }
        delay = delay.max(GAP - (now - at));
    }
    let mut recent: Vec<_> = history
        .iter()
        .copied()
        .filter(|&at| at <= now && now - at < MINUTE_WINDOW)
        .collect();
    recent.sort_unstable();
    let burst = recent.partition_point(|&at| now - at >= BURST_WINDOW);
    if recent.len() - burst >= BURST_LIMIT {
        delay = delay.max(recent[recent.len() - BURST_LIMIT] + BURST_WINDOW - now);
    }
    if recent.len() >= MINUTE_LIMIT {
        delay = delay.max(recent[recent.len() - MINUTE_LIMIT] + MINUTE_WINDOW - now);
    }
    delay.to_std().unwrap_or_default()
}

/// Why sending now would break a pacing rule.
pub fn send_pause(
    last: Last<'_>,
    now: DateTime<Utc>,
    text: &str,
    history: &[DateTime<Utc>],
) -> Option<&'static str> {
    if let Some((at, previous)) = last {
        if !previous.is_empty() && text == previous && now - at < REPEAT_WINDOW {
            return Some("Repeated message. Wait 5 seconds.");
        }
        if now - at < GAP {
            return Some("Slow down. Try again in a second.");
        }
    }
    let within = |window: TimeDelta| {
        history
            .iter()
            .filter(|&&at| now >= at && now - at < window)
            .count()
    };
    if within(BURST_WINDOW) >= BURST_LIMIT {
        return Some("Too many messages. Try again shortly.");
    }
    (within(MINUTE_WINDOW) >= MINUTE_LIMIT).then_some("Wait a minute before sending again.")
}

/// Refuses an immediate retry of a send whose delivery is unknown.
pub fn retry_pause(failed_at: DateTime<Utc>, now: DateTime<Utc>) -> Option<&'static str> {
    (now - failed_at < UNCONFIRMED_RETRY)
        .then_some("Previous send is unconfirmed. Check the channel before retrying.")
}

/// Identifies "the same message again" for nonce reuse. `uploads` are
/// `(name, size, description, spoiler, memo seconds)`.
pub fn send_signature<'a>(
    text: &str,
    reply_to: Option<&str>,
    sticker: Option<&str>,
    uploads: impl IntoIterator<Item = (&'a str, u64, &'a str, bool, Option<f64>)>,
) -> String {
    let files: Vec<String> = uploads
        .into_iter()
        .map(|(name, size, description, spoiler, memo)| {
            format!(
                "{name}\u{1d}{size}\u{1d}{description}\u{1d}{spoiler}\u{1d}{}",
                memo.unwrap_or(-1.0)
            )
        })
        .collect();
    format!(
        "{text}\u{1f}{}\u{1f}{}\u{1f}{}",
        reply_to.unwrap_or(""),
        sticker.unwrap_or(""),
        files.join("\u{1e}")
    )
}

/// Confirmation shown before the first live send of a session.
pub fn first_send_prompt(account: &str, room_label: &str) -> String {
    format!(
        "Send to {room_label} as {account}?\n\nDiscord may restrict accounts using unofficial clients. If your \
         account is already limited, cancel and review your account standing in Discord."
    )
}

/// What to do about a send that matches an unconfirmed one.
#[derive(Clone, Debug, PartialEq)]
pub enum Retry {
    /// Nothing unconfirmed matches; use a new nonce.
    Fresh,
    /// Too soon; show the message and do not send.
    Wait(&'static str),
    /// Send with the earlier nonce so Discord can de-duplicate it.
    Reuse(Id),
}

struct Unconfirmed {
    at: DateTime<Utc>,
    signature: String,
    nonce: Id,
}

/// One account session's pacing state. [`SendPacer::reset`] on every account change.
#[derive(Default)]
pub struct SendPacer {
    recent: HashMap<Id, (DateTime<Utc>, String)>,
    history: Vec<DateTime<Utc>>,
    unconfirmed: HashMap<Id, Unconfirmed>,
    first_send_confirmed: bool,
}

impl SendPacer {
    fn last(&self, room: &str) -> Last<'_> {
        self.recent.get(room).map(|(at, text)| (*at, text.as_str()))
    }

    pub fn delay(&self, room: &str, now: DateTime<Utc>, text: &str) -> Duration {
        send_delay(self.last(room), now, text, &self.history)
    }

    pub fn pause(&self, room: &str, now: DateTime<Utc>, text: &str) -> Option<&'static str> {
        send_pause(self.last(room), now, text, &self.history)
    }

    /// Records a delivered message.
    pub fn record(&mut self, room: &Id, now: DateTime<Utc>, text: &str) {
        self.recent.insert(room.clone(), (now, text.to_string()));
        self.history.push(now);
        self.history.retain(|&at| now - at <= MINUTE_WINDOW);
        if self.history.len() > HISTORY_LIMIT {
            self.history.drain(..self.history.len() - HISTORY_LIMIT);
        }
        self.unconfirmed.remove(room);
    }

    /// Records a send that may or may not have been delivered.
    pub fn record_unconfirmed(
        &mut self,
        room: &Id,
        now: DateTime<Utc>,
        signature: String,
        nonce: Id,
    ) {
        self.unconfirmed.insert(
            room.clone(),
            Unconfirmed {
                at: now,
                signature,
                nonce,
            },
        );
    }

    /// Checks a new send against the room's unconfirmed one, forgetting it once stale or different.
    pub fn retry(&mut self, room: &str, now: DateTime<Utc>, signature: &str) -> Retry {
        let Some(pending) = self.unconfirmed.get(room) else {
            return Retry::Fresh;
        };
        if pending.signature != signature || now - pending.at >= UNCONFIRMED_WINDOW {
            self.unconfirmed.remove(room);
            return Retry::Fresh;
        }
        retry_pause(pending.at, now)
            .map_or_else(|| Retry::Reuse(pending.nonce.clone()), Retry::Wait)
    }

    pub fn needs_first_confirmation(&self) -> bool {
        !self.first_send_confirmed
    }

    pub fn confirm_first_send(&mut self) {
        self.first_send_confirmed = true;
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }
}
