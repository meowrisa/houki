//! Per-account layout: tabs, favorites, folding, sidebar order, local read state.

use super::wire::{MapValue, plain_value, stored};
use aaacord_types::{Id, MAX_VOLUME};
use indexmap::{IndexMap, IndexSet};

stored! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct SavedMessage {
        "Channel" => pub channel: Id = "".into(),
        "Message" => pub message: Id = "".into(),
    }
}

impl SavedMessage {
    pub fn new(channel: impl Into<Id>, message: impl Into<Id>) -> Self {
        Self {
            channel: channel.into(),
            message: message.into(),
            extra: Default::default(),
        }
    }
}

stored! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct Layout {
        "SplitRoomId" => pub split_room_id: Option<Id> = None,
        "SplitRoomId2" => pub split_room_id2: Option<Id> = None,
        "SplitBelow" => pub split_below: bool = false,
        "SplitBelow2" => pub split_below2: bool = false,
        "SplitFraction" => pub split_fraction: f64 = 0.4,
        "SplitFraction2" => pub split_fraction2: f64 = 0.3,
        "MixerPlacement" => pub mixer_placement: String = "Window".into(),
        "StreamPlacement" => pub stream_placement: String = "Window".into(),
        "MixerView" => pub mixer_view: String = "Mixer".into(),
        "Tabs" => pub tabs: Vec<Id> = Vec::new(),
        "Current" => pub current: Option<Id> = None,
        "Stars" => pub stars: IndexSet<Id> = IndexSet::new(),
        "Folded" => pub folded: IndexSet<Id> = IndexSet::new(),
        "Servers" => pub servers: IndexSet<Id> = IndexSet::new(),
        "FavoriteServers" => pub favorite_servers: IndexSet<Id> = IndexSet::new(),
        "ServerOrder" => pub server_order: Vec<Id> = Vec::new(),
        "DmOrder" => pub dm_order: Vec<Id> = Vec::new(),
        "ChannelOrder" => pub channel_order: IndexMap<Id, Vec<Id>> = IndexMap::new(),
        "Volumes" => pub volumes: IndexMap<Id, i32> = IndexMap::new(),
        "Muted" => pub muted: IndexSet<Id> = IndexSet::new(),
        "ReadThrough" => pub read_through: IndexMap<Id, Id> = IndexMap::new(),
        "Bookmarks" => pub bookmarks: Vec<SavedMessage> = Vec::new(),
    }
}

impl MapValue for Layout {
    type Stored = Layout;
    fn from_stored(stored: Option<Layout>) -> Option<Layout> {
        Some(stored.unwrap_or_default())
    }
}

/// A `null` channel order is an empty one.
impl MapValue for Vec<Id> {
    type Stored = Vec<Option<Id>>;
    fn from_stored(stored: Option<Self::Stored>) -> Option<Self> {
        Some(stored.unwrap_or_default().into_iter().flatten().collect())
    }
}

impl Layout {
    /// Places a tool window may dock.
    pub const PLACEMENTS: [&'static str; 6] =
        ["Window", "Tab", "Right", "Below", "Right2", "Below2"];

    pub fn normalize(&mut self) {
        for placement in [&mut self.mixer_placement, &mut self.stream_placement] {
            if !Self::PLACEMENTS.contains(&placement.as_str()) {
                *placement = "Window".into();
            }
        }
        if !matches!(self.mixer_view.as_str(), "Mixer" | "Stream") {
            self.mixer_view = "Mixer".into();
        }
        let fraction = |value: f64, fallback: f64| {
            if value.is_finite() {
                value.clamp(0.15, 0.75)
            } else {
                fallback
            }
        };
        self.split_fraction = fraction(self.split_fraction, 0.4);
        self.split_fraction2 = fraction(self.split_fraction2, 0.3);
        self.bookmarks
            .retain(|b| !b.channel.is_empty() && !b.message.is_empty());
        for volume in self.volumes.values_mut() {
            *volume = (*volume).clamp(0, MAX_VOLUME);
        }
    }

    /// Takes another instance's copy of this account's layout. Like `LayoutCopy.Into`,
    /// the mixer view stays as it is here.
    pub(crate) fn take_from(&mut self, source: &Layout) {
        let mixer_view = std::mem::take(&mut self.mixer_view);
        let mut extra = std::mem::take(&mut self.extra);
        extra.extend(source.extra.clone());
        *self = Layout {
            mixer_view,
            extra,
            ..source.clone()
        };
    }

    pub fn is_split(&self, room: &str) -> bool {
        self.split_room_id.as_deref() == Some(room) || self.split_room_id2.as_deref() == Some(room)
    }

    /// Adds or removes a favorite; adding also unfolds the Favorites section.
    /// Returns whether the room is now a favorite.
    pub fn toggle_star(&mut self, room: &Id) -> bool {
        if self.stars.shift_remove(room) {
            return false;
        }
        self.stars.insert(room.clone());
        self.folded.shift_remove("stars");
        true
    }

    /// Folds or unfolds a sidebar section or category. Returns whether it is now folded.
    pub fn toggle_folded(&mut self, id: &Id) -> bool {
        if self.folded.shift_remove(id) {
            return false;
        }
        self.folded.insert(id.clone())
    }
}

stored! {
    /// Saved tabs of one account, applied at its next app login.
    #[derive(Clone, Debug, PartialEq)]
    pub struct AccountTabs {
        "Tabs" => pub tabs: Vec<Id> = Vec::new(),
        "Current" => pub current: Option<Id> = None,
    }
}

plain_value!(AccountTabs);
