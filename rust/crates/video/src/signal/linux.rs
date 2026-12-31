//! A condition variable: its timed waits already have sub-millisecond precision.

use std::sync::{Condvar, Mutex, PoisonError};
use std::time::Duration;

pub(crate) struct Signal {
    set: Mutex<bool>,
    changed: Condvar,
}

impl Signal {
    pub fn new() -> Option<Self> {
        Some(Self {
            set: Mutex::new(false),
            changed: Condvar::new(),
        })
    }

    pub fn set(&self) {
        *self.set.lock().unwrap_or_else(PoisonError::into_inner) = true;
        self.changed.notify_one();
    }

    /// Waits until set, or until `limit` passes. `None` waits for a set alone.
    pub fn wait(&self, limit: Option<Duration>) -> bool {
        let set = self.set.lock().unwrap_or_else(PoisonError::into_inner);
        let mut set = match limit {
            None => self
                .changed
                .wait_while(set, |set| !*set)
                .unwrap_or_else(PoisonError::into_inner),
            Some(limit) => {
                self.changed
                    .wait_timeout_while(set, limit, |set| !*set)
                    .unwrap_or_else(PoisonError::into_inner)
                    .0
            }
        };
        std::mem::take(&mut *set)
    }
}
