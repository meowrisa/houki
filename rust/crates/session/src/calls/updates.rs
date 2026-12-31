//! The engine's updates to the UI: a queue in which each screen holds only its newest
//! picture, so a UI that falls behind never piles up frames.

use super::contract::CallUpdate;
use aaacord_types::{Id, media::Picture};
use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::Notify;
use tokio::sync::mpsc::error::TryRecvError;

#[derive(Clone, PartialEq, Eq, Hash)]
pub(super) enum Screen {
    /// Our own share, or the preview before it.
    Shared,
    /// The stream of this owner.
    Watched(Id),
}

enum Item {
    Update(CallUpdate),
    /// Stands for the picture held for this screen.
    Picture(Screen),
}

#[derive(Default)]
struct Queue {
    items: VecDeque<Item>,
    pictures: HashMap<Screen, Picture>,
    /// The only epoch each screen takes pictures from, so those of a source that went
    /// away are refused. Numbers are never reused.
    epochs: HashMap<Screen, u64>,
    epoch: u64,
    closed: bool,
    unheard: bool,
}

impl Queue {
    fn forget(&mut self, screen: &Screen) {
        if self.pictures.remove(screen).is_some() {
            self.items
                .retain(|item| !matches!(item, Item::Picture(held) if held == screen));
        }
    }

    fn pop(&mut self) -> Option<CallUpdate> {
        while let Some(item) = self.items.pop_front() {
            match item {
                Item::Update(update) => return Some(update),
                Item::Picture(screen) => {
                    if let Some(picture) = self.pictures.remove(&screen) {
                        return Some(match screen {
                            Screen::Shared => CallUpdate::SharedPicture(picture),
                            Screen::Watched(owner) => CallUpdate::WatchedPicture { owner, picture },
                        });
                    }
                }
            }
        }
        None
    }
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    ready: Notify,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, Queue> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What a capture or decoder thread sends pictures through.
#[derive(Clone)]
pub(super) struct Pictures(Arc<Shared>);

impl Pictures {
    /// Replaces the picture still waiting for this screen. Refused after
    /// [`Updates::renew`] or [`Updates::renew`] or [`Updates::retire`] moved past `epoch`.
    pub fn offer(&self, screen: &Screen, epoch: u64, picture: Picture) {
        {
            let mut queue = self.0.lock();
            if queue.unheard || queue.epochs.get(screen) != Some(&epoch) {
                return;
            }
            // Re-queued at the back, so it never overtakes a newer snapshot.
            queue.forget(screen);
            queue.pictures.insert(screen.clone(), picture);
            queue.items.push_back(Item::Picture(screen.clone()));
        }
        self.0.ready.notify_one();
    }
}

/// The engine's end. Dropping it closes the queue.
pub(super) struct Updates(Arc<Shared>);

impl Updates {
    pub fn send(&self, update: CallUpdate) {
        {
            let mut queue = self.0.lock();
            if queue.unheard {
                return;
            }
            queue.items.push_back(Item::Update(update));
        }
        self.0.ready.notify_one();
    }

    pub fn pictures(&self) -> Pictures {
        Pictures(self.0.clone())
    }

    /// Discards the screen's pending picture and returns the epoch for its next source.
    pub fn renew(&self, screen: Screen) -> u64 {
        let mut queue = self.0.lock();
        queue.forget(&screen);
        queue.epoch += 1;
        let epoch = queue.epoch;
        queue.epochs.insert(screen, epoch);
        epoch
    }

    /// Discards the screen's pending picture and refuses any that are still to come.
    pub fn retire(&self, screen: &Screen) {
        let mut queue = self.0.lock();
        queue.forget(screen);
        queue.epochs.remove(screen);
    }
}

impl Drop for Updates {
    fn drop(&mut self) {
        self.0.lock().closed = true;
        self.0.ready.notify_one();
    }
}

/// Where [`super::CallEngine`] reports. Everything arrives in order, except that a newer
/// picture replaces one that has not been taken yet.
pub struct CallUpdates(Arc<Shared>);

impl CallUpdates {
    pub(super) fn channel() -> (Updates, Self) {
        let shared = Arc::new(Shared::default());
        (Updates(shared.clone()), Self(shared))
    }

    /// `None` once the engine is gone and everything was taken. Cancel safe.
    pub async fn recv(&mut self) -> Option<CallUpdate> {
        loop {
            match self.try_recv() {
                Ok(update) => return Some(update),
                Err(TryRecvError::Disconnected) => return None,
                // A send since the check left its permit, so none is missed.
                Err(TryRecvError::Empty) => self.0.ready.notified().await,
            }
        }
    }

    pub fn try_recv(&mut self) -> Result<CallUpdate, TryRecvError> {
        let mut queue = self.0.lock();
        match queue.pop() {
            Some(update) => Ok(update),
            None if queue.closed => Err(TryRecvError::Disconnected),
            None => Err(TryRecvError::Empty),
        }
    }
}

impl Drop for CallUpdates {
    fn drop(&mut self) {
        let mut queue = self.0.lock();
        queue.unheard = true;
        queue.items.clear();
        queue.pictures.clear();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_watched_stream_keeps_its_own_newest_picture() {
        let (updates, mut heard) = CallUpdates::channel();
        let pictures = updates.pictures();
        let picture = |shade: u8| Picture::new(1, 1, vec![shade; 4]).expect("one pixel");
        let screen = |owner: &str| Screen::Watched(owner.into());
        let (a, b) = (updates.renew(screen("a")), updates.renew(screen("b")));
        pictures.offer(&screen("a"), a, picture(1));
        pictures.offer(&screen("b"), b, picture(2));
        pictures.offer(&screen("a"), a, picture(3));
        let mut next = || match heard.try_recv() {
            Ok(CallUpdate::WatchedPicture { owner, picture }) => {
                Some((owner.to_string(), picture.bgra()[0]))
            }
            _ => None,
        };
        assert_eq!(next(), Some(("b".into(), 2)));
        assert_eq!(next(), Some(("a".into(), 3)));
        assert_eq!(next(), None);

        // A stream that went away shows nothing more, even once it is watched again.
        pictures.offer(&screen("a"), a, picture(4));
        updates.retire(&screen("a"));
        pictures.offer(&screen("a"), a, picture(5));
        assert_eq!(next(), None);
        let again = updates.renew(screen("a"));
        assert_ne!(again, a);
        pictures.offer(&screen("a"), a, picture(6));
        pictures.offer(&screen("b"), b, picture(7));
        assert_eq!(next(), Some(("b".into(), 7)));
        assert_eq!(next(), None);
    }
}
