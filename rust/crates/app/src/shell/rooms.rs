//! The message list and composer of each recently shown room, kept so that switching back
//! costs nothing. Bounded like the workspace's own message cache.

use aaacord_state::workspace::RECENT_ROOMS;
use aaacord_types::Id;

/// A least-recently-used list keyed by room.
pub struct Recent<T> {
    /// Oldest first.
    entries: Vec<(Id, T)>,
    limit: usize,
}

impl<T> Default for Recent<T> {
    fn default() -> Self {
        Self::new(RECENT_ROOMS)
    }
}

impl<T> Recent<T> {
    pub fn new(limit: usize) -> Self {
        Self {
            entries: Vec::new(),
            limit: limit.max(1),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn get(&self, id: &str) -> Option<&T> {
        self.entries
            .iter()
            .find(|(key, _)| &**key == id)
            .map(|(_, value)| value)
    }

    /// Makes `id` the most recent entry, building it if missing and dropping the oldest
    /// beyond the limit.
    pub fn show(&mut self, id: &Id, build: impl FnOnce() -> T) -> &T {
        match self.entries.iter().position(|(key, _)| key == id) {
            Some(at) => {
                let entry = self.entries.remove(at);
                self.entries.push(entry);
            }
            None => {
                self.entries.push((id.clone(), build()));
                if self.entries.len() > self.limit {
                    self.entries.remove(0);
                }
            }
        }
        &self.entries[self.entries.len() - 1].1
    }

    /// Drops rooms that no longer exist.
    pub fn retain(&mut self, exists: impl Fn(&Id) -> bool) {
        self.entries.retain(|(id, _)| exists(id));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_least_recent_room_is_dropped_and_shown_ones_are_reused() {
        let mut recent = Recent::new(3);
        let mut built = 0;
        let mut show = |recent: &mut Recent<usize>, id: &str| {
            *recent.show(&Id::from(id), || {
                built += 1;
                built
            })
        };
        assert_eq!(show(&mut recent, "a"), 1);
        assert_eq!(show(&mut recent, "b"), 2);
        assert_eq!(show(&mut recent, "c"), 3);
        assert_eq!(show(&mut recent, "a"), 1);
        assert_eq!(show(&mut recent, "d"), 4);
        assert!(recent.get("b").is_none());
        assert_eq!(recent.get("a"), Some(&1));
        assert_eq!(recent.len(), 3);
        recent.retain(|id| &**id != "a");
        assert!(recent.get("a").is_none());
        assert_eq!(Recent::<u8>::default().limit, RECENT_ROOMS);
    }
}
