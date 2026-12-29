//! The bounded, socket-ordered queue between the gateway task and its one consumer.
//!
//! Nothing is dropped: a full queue stops the gateway from reading. The one exception is
//! `PRESENCE_UPDATE`, where a newer update for a user replaces an unread older one.

use aaacord_types::GatewayEvent;
use aaacord_types::json::Json;
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

struct Queue {
    items: VecDeque<GatewayEvent>,
    closed_by_sender: bool,
    closed_by_receiver: bool,
}

struct Shared {
    queue: Mutex<Queue>,
    capacity: usize,
    readable: Notify,
    writable: Notify,
}

/// Held by [`crate::rest::Session::listen`]; dropping it ends the stream.
pub struct EventSender(Arc<Shared>);
pub struct EventReceiver(Arc<Shared>);

/// Creates the queue. `capacity` is at least 1.
pub fn event_channel(capacity: usize) -> (EventSender, EventReceiver) {
    let shared = Arc::new(Shared {
        queue: Mutex::new(Queue {
            items: VecDeque::new(),
            closed_by_sender: false,
            closed_by_receiver: false,
        }),
        capacity: capacity.max(1),
        readable: Notify::new(),
        writable: Notify::new(),
    });
    (EventSender(shared.clone()), EventReceiver(shared))
}

fn presence_key(event: &GatewayEvent) -> Option<(&str, &str)> {
    if &*event.kind != "PRESENCE_UPDATE" {
        return None;
    }
    let user = event.data.field("user").str_("id");
    (!user.is_empty()).then(|| (event.data.str_("guild_id"), user))
}

/// The newer presence wins; profile fields only the older `user` object had are kept.
fn merge_presence(older: &Value, newer: &mut GatewayEvent) {
    let Some(old_user) = older.field("user").as_object() else {
        return;
    };
    let mut data = (*newer.data).clone();
    if let Some(user) = data.get_mut("user").and_then(Value::as_object_mut) {
        for (key, value) in old_user {
            user.entry(key.clone()).or_insert_with(|| value.clone());
        }
        newer.data = Arc::new(data);
    }
}

pub(crate) enum Push {
    Done,
    Full,
    Closed,
}

impl EventSender {
    /// Moves the event out of `slot` if it fits.
    pub(crate) fn try_push(&self, slot: &mut Option<GatewayEvent>) -> Push {
        let mut queue = crate::rest::lock(&self.0.queue);
        if queue.closed_by_receiver {
            return Push::Closed;
        }
        let Some(mut event) = slot.take() else {
            return Push::Done;
        };
        if let Some(key) = presence_key(&event)
            && let Some(index) = queue
                .items
                .iter()
                .position(|old| presence_key(old) == Some(key))
            && let Some(older) = queue.items.remove(index)
        {
            merge_presence(&older.data, &mut event);
        }
        if queue.items.len() >= self.0.capacity {
            *slot = Some(event);
            return Push::Full;
        }
        queue.items.push_back(event);
        drop(queue);
        self.0.readable.notify_one();
        Push::Done
    }

    /// Waits for room. Cancel safe: the event stays in `slot` until it is queued.
    /// Returns `false` once the receiver is gone.
    pub(crate) async fn push(&self, slot: &mut Option<GatewayEvent>) -> bool {
        loop {
            match self.try_push(slot) {
                Push::Done => return true,
                Push::Closed => return false,
                Push::Full => self.0.writable.notified().await,
            }
        }
    }
}

impl Drop for EventSender {
    fn drop(&mut self) {
        crate::rest::lock(&self.0.queue).closed_by_sender = true;
        self.0.readable.notify_one();
    }
}

impl EventReceiver {
    pub fn try_recv(&mut self) -> Option<GatewayEvent> {
        let event = crate::rest::lock(&self.0.queue).items.pop_front();
        if event.is_some() {
            self.0.writable.notify_one();
        }
        event
    }

    /// `None` once the sender is gone and the queue is drained. Cancel safe.
    pub async fn recv(&mut self) -> Option<GatewayEvent> {
        loop {
            if let Some(event) = self.try_recv() {
                return Some(event);
            }
            if crate::rest::lock(&self.0.queue).closed_by_sender {
                return None;
            }
            self.0.readable.notified().await;
        }
    }
}

impl Drop for EventReceiver {
    fn drop(&mut self) {
        let mut queue = crate::rest::lock(&self.0.queue);
        queue.closed_by_receiver = true;
        queue.items.clear();
        drop(queue);
        self.0.writable.notify_one();
    }
}
