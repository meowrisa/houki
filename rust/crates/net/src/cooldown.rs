//! Cooldowns after a rate limit or challenge on the sign-in routes, with strike doubling.

use crate::rest::lock;
use crate::transport::HttpResponse;
use aaacord_types::json::Json;
use sha2::{Digest, Sha256};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;
use tokio::time::Instant;

pub const DEFAULT_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(30);
pub const CHALLENGE_COOLDOWN: Duration = Duration::from_secs(60);
pub const MAX_COOLDOWN: Duration = Duration::from_secs(15 * 60);
const MIN_COOLDOWN: Duration = Duration::from_secs(1);
const CAPACITY: usize = 64;

#[derive(Clone, Debug)]
pub struct Cooldown {
    pub message: String,
    pub captcha: bool,
    pub rate_limited: bool,
    until: Instant,
}

impl Cooldown {
    pub fn remaining(&self) -> Duration {
        self.until.saturating_duration_since(Instant::now())
    }

    /// The message plus how long to wait.
    pub fn describe(&self) -> String {
        match self.remaining().as_secs_f64().ceil() as u64 {
            0 => self.message.clone(),
            seconds => format!("{} Wait {seconds} s before trying again.", self.message),
        }
    }
}

/// Keys are hashed, so logins and MFA tickets are not retained.
type Key = [u8; 32];

#[derive(Default)]
struct State {
    active: HashMap<Key, Cooldown>,
    strikes: HashMap<Key, u32>,
}

#[derive(Default)]
pub struct Cooldowns(Mutex<State>);

fn hash(key: &str) -> Key {
    Sha256::digest(key.as_bytes()).into()
}

impl Cooldowns {
    pub fn new() -> Self {
        Self::default()
    }

    /// The process-wide table, so a new sign-in window cannot skip a wait.
    pub fn shared() -> Arc<Self> {
        static SHARED: OnceLock<Arc<Cooldowns>> = OnceLock::new();
        SHARED.get_or_init(Arc::default).clone()
    }

    pub fn get(&self, key: &str) -> Option<Cooldown> {
        let key = hash(key);
        let mut state = lock(&self.0);
        match state.active.get(&key) {
            Some(entry) if Instant::now() < entry.until => Some(entry.clone()),
            _ => {
                state.active.remove(&key);
                None
            }
        }
    }

    pub fn record(
        &self,
        key: &str,
        message: &str,
        captcha: bool,
        rate_limited: bool,
        base: Duration,
    ) {
        let key = hash(key);
        let mut state = lock(&self.0);
        let now = Instant::now();
        if state.active.len() >= CAPACITY && !state.active.contains_key(&key) {
            state.active.retain(|_, e| e.until > now);
            if state.active.len() >= CAPACITY
                && let Some(soonest) = state
                    .active
                    .iter()
                    .min_by_key(|(_, e)| e.until)
                    .map(|(k, _)| *k)
            {
                state.active.remove(&soonest);
            }
        }
        if state.strikes.len() >= CAPACITY && !state.strikes.contains_key(&key) {
            let active: Vec<Key> = state.active.keys().copied().collect();
            state.strikes.retain(|k, _| active.contains(k));
        }
        let strikes = state.strikes.entry(key).or_insert(0);
        *strikes = strikes.saturating_add(1);
        let factor = 1u32 << (*strikes - 1).min(4);
        let wait =
            (base.clamp(MIN_COOLDOWN, MAX_COOLDOWN) * factor).clamp(MIN_COOLDOWN, MAX_COOLDOWN);
        state.active.insert(
            key,
            Cooldown {
                message: message.to_owned(),
                captcha,
                rate_limited,
                until: now + wait,
            },
        );
    }

    pub fn clear(&self, key: &str) {
        let key = hash(key);
        let mut state = lock(&self.0);
        state.active.remove(&key);
        state.strikes.remove(&key);
    }

    pub fn reset_strikes(&self, key: &str) {
        lock(&self.0).strikes.remove(&hash(key));
    }
}

/// `retry_after` in the body, else the `Retry-After` or reset-after header.
pub(crate) fn retry_after(response: &HttpResponse) -> Option<Duration> {
    let capped = |seconds: f64| {
        (seconds.is_finite() && seconds > 0.0)
            .then(|| Duration::from_secs_f64(seconds.min(MAX_COOLDOWN.as_secs_f64())))
    };
    response
        .json()
        .and_then(|json| json.field("retry_after").as_f64())
        .and_then(capped)
        .or_else(|| crate::rate_limit::retry_after_header(&response.headers))
        .or_else(|| {
            response
                .headers
                .get("X-RateLimit-Reset-After")?
                .trim()
                .parse()
                .ok()
                .and_then(capped)
        })
}
