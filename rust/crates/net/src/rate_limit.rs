//! Route keys, cooldown maps and the parsing of Discord's rate-limit headers.

use crate::transport::{Headers, HttpResponse};
use aaacord_types::json::Json;
use std::collections::HashMap;
use std::time::Duration;
use tokio::time::Instant;

const CAPACITY: usize = 256;
const DAY: f64 = 86_400.0;
const DEFAULT_WAIT: Duration = Duration::from_secs(10);

/// Verb plus path template. Channel, guild and webhook ids stay, other ids collapse.
pub(crate) fn route_key(verb: &str, path: &str) -> String {
    let path = path.split('?').next().unwrap_or("");
    let mut parts: Vec<&str> = path.split('/').collect();
    if let ["invites", _] = parts[..] {
        return format!("{verb} invites/:code");
    }
    for i in 0..parts.len() {
        let part = parts[i];
        if (1..=20).contains(&part.len()) && part.bytes().all(|b| b.is_ascii_digit()) {
            let previous = if i > 0 { parts[i - 1] } else { "" };
            if !matches!(previous, "channels" | "guilds" | "webhooks") {
                parts[i] = ":id";
            }
        }
    }
    format!("{verb} {}", parts.join("/"))
}

#[derive(Default)]
pub(crate) struct RateLimits {
    global: Option<Instant>,
    /// Route or `bucket:<id>` to the end of its cooldown.
    blocked: HashMap<String, Instant>,
    /// Route to bucket id.
    buckets: HashMap<String, String>,
}

fn later(map: &mut HashMap<String, Instant>, key: String, until: Instant) {
    let slot = map.entry(key).or_insert(until);
    *slot = (*slot).max(until);
}

impl RateLimits {
    /// Time left on whichever cooldown covers this route.
    pub fn remaining(&self, route: &str) -> Option<Duration> {
        let now = Instant::now();
        let bucket = self
            .buckets
            .get(route)
            .and_then(|b| self.blocked.get(&format!("bucket:{b}")));
        [self.global.as_ref(), self.blocked.get(route), bucket]
            .into_iter()
            .flatten()
            .filter(|until| **until > now)
            .max()
            .map(|until| *until - now)
    }

    pub fn block_global(&mut self, wait: Duration) {
        self.global = Some(Instant::now() + wait);
    }

    pub fn block(&mut self, route: &str, wait: Duration, bucket: Option<&str>) {
        let now = Instant::now();
        let until = now + wait;
        if self.blocked.len() >= CAPACITY - 1 {
            self.blocked.retain(|_, end| *end > now);
            while self.blocked.len() >= CAPACITY - 1 {
                let Some(soonest) = self
                    .blocked
                    .iter()
                    .min_by_key(|(_, end)| **end)
                    .map(|(key, _)| key.clone())
                else {
                    break;
                };
                self.blocked.remove(&soonest);
            }
        }
        later(&mut self.blocked, route.to_owned(), until);
        let Some(bucket) = bucket.filter(|b| !b.is_empty() && b.len() <= 128) else {
            return;
        };
        if self.buckets.len() >= CAPACITY {
            let blocked = &self.blocked;
            self.buckets.retain(|_, b| {
                blocked
                    .get(&format!("bucket:{b}"))
                    .is_some_and(|end| *end > now)
            });
            if self.buckets.len() >= CAPACITY
                && let Some(key) = self.buckets.keys().next().cloned()
            {
                self.buckets.remove(&key);
            }
        }
        self.buckets.insert(route.to_owned(), bucket.to_owned());
        later(&mut self.blocked, format!("bucket:{bucket}"), until);
    }

    #[cfg(test)]
    pub fn sizes(&self) -> (usize, usize) {
        (self.blocked.len(), self.buckets.len())
    }

    #[cfg(test)]
    pub fn bucket_remaining(&self, bucket: &str) -> Option<Duration> {
        self.blocked
            .get(&format!("bucket:{bucket}"))
            .map(|end| end.saturating_duration_since(Instant::now()))
    }
}

fn seconds(value: f64) -> Option<Duration> {
    (value > 0.0 && value < DAY).then(|| Duration::from_secs_f64(value))
}

pub(crate) fn reset_after(headers: &Headers) -> Option<Duration> {
    seconds(
        headers
            .get("X-RateLimit-Reset-After")?
            .trim()
            .parse()
            .ok()?,
    )
}

/// `Retry-After` as whole seconds or an HTTP date, capped at a day.
pub(crate) fn retry_after_header(headers: &Headers) -> Option<Duration> {
    let value = headers.get("Retry-After")?.trim();
    if let Ok(delta) = value.parse::<u64>() {
        return (delta > 0).then(|| Duration::from_secs(delta.min(DAY as u64)));
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let wait = (date.with_timezone(&chrono::Utc) - chrono::Utc::now())
        .to_std()
        .ok()?;
    (!wait.is_zero()).then(|| wait.min(Duration::from_secs(DAY as u64)))
}

/// How long a 429 lasts and whether it covers every route.
pub(crate) fn parse_429(response: &HttpResponse) -> (Duration, bool) {
    let headers = &response.headers;
    let mut wait = retry_after_header(headers).unwrap_or(DEFAULT_WAIT);
    if let Some(reset) = reset_after(headers) {
        wait = reset;
    }
    let mut global = headers
        .get("X-RateLimit-Global")
        .is_some_and(|v| !v.eq_ignore_ascii_case("false"))
        || headers
            .get("X-RateLimit-Scope")
            .is_some_and(|v| v.eq_ignore_ascii_case("global"));
    if let Some(body) = response.json() {
        if let Some(retry) = body.field("retry_after").as_f64().and_then(seconds) {
            wait = retry;
        }
        global |= body.flag("global");
    }
    (wait, global)
}
