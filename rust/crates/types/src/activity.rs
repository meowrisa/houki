//! What this account shares about itself, and invitations to join someone.

use crate::{Id, Text};

/// Activity type numbers.
pub mod kind {
    pub const PLAYING: i32 = 0;
    pub const LISTENING: i32 = 2;
    pub const WATCHING: i32 = 3;
    pub const CUSTOM: i32 = 4;
    pub const COMPETING: i32 = 5;
}

/// Activity flag bits.
pub mod flag {
    pub const INSTANCE: u64 = 1;
    pub const JOIN: u64 = 1 << 1;
    pub const SYNC: u64 = 1 << 4;
    pub const PLAY: u64 = 1 << 5;
}

/// A button under an activity. Discord shows at most two.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActivityButton {
    pub label: Text,
    pub url: Text,
}

/// Something running on this computer, before Discord's application data is looked up.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct OwnActivity {
    pub app_id: Option<Id>,
    /// Empty when only Discord knows what the application is called.
    pub name: Text,
    pub kind: i32,
    pub details: Text,
    pub details_url: Text,
    pub state: Text,
    pub state_url: Text,
    /// Milliseconds since the Unix epoch.
    pub start: Option<i64>,
    pub end: Option<i64>,
    /// An asset name or id of the application, an HTTPS address, or `spotify:<image>`.
    pub large_image: Text,
    pub large_text: Text,
    pub small_image: Text,
    pub small_text: Text,
    pub party_id: Text,
    /// Current and maximum size.
    pub party_size: Option<(u32, u32)>,
    /// Lets whoever has it into the game. Only ever sent to Discord.
    pub join_secret: Text,
    pub buttons: Vec<ActivityButton>,
    pub instance: bool,
    pub status_display: Option<i32>,
    /// The Spotify track.
    pub sync_id: Text,
    /// The Spotify album.
    pub album_id: Text,
}

impl OwnActivity {
    /// Whether friends can be invited to it.
    pub fn joinable(&self) -> bool {
        !self.join_secret.is_empty() && !self.party_id.is_empty()
    }
    pub fn is_spotify(&self) -> bool {
        self.kind == kind::LISTENING && !self.sync_id.is_empty()
    }
}

/// Leaves the join secret out.
impl std::fmt::Debug for OwnActivity {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OwnActivity")
            .field("app_id", &self.app_id)
            .field("name", &self.name)
            .field("kind", &self.kind)
            .field("joinable", &self.joinable())
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteKind {
    /// The author invites others into their game.
    Join,
    /// The author invites others to hear what they hear.
    Listen,
    /// The author asks to be let into the reader's game.
    Request,
}

/// The invitation carried by a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityInvite {
    pub kind: InviteKind,
    pub party_id: Text,
    /// Missing for Spotify.
    pub app_id: Option<Id>,
    /// The game, or empty when Discord did not say.
    pub name: Text,
    /// Icon hash of the application, not a URL.
    pub icon: Text,
}
