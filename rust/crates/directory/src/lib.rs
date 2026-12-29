//! Guild directories, permissions, READY parsing, member rosters, threads and
//! relationships. Pure: no I/O, no async, and the time is passed in.
//!
//! [`Directory`] is the reducer for gateway dispatches and owns the guilds,
//! private conversations, voice index, presence store and friends.
//!
//! Three things stay with the caller because they depend on what is on screen:
//! - [`roster::MemberPanel`] handles `GUILD_MEMBER_LIST_UPDATE`,
//!   `THREAD_MEMBER_LIST_UPDATE` and `THREAD_MEMBERS_UPDATE` (give the last one
//!   to [`Directory::apply`] as well).
//! - [`typing::Typing`] is fed from `TYPING_START` for open tabs, skipping the
//!   signed-in user, and ended by that user's next message.
//! - The saved conversation order; see [`dms::promote`].

pub mod dms;
pub mod guild;
pub mod presence;
pub mod ready;
pub mod relationships;
pub mod roster;
pub mod threads;
pub mod typing;
pub mod updates;
mod util;
pub mod voice;

pub use dms::{DirectRoom, DirectRooms};
pub use guild::GuildDirectory;
pub use presence::{PresenceStore, Status};
pub use ready::UserCache;
pub use relationships::Relationships;
pub use roster::{MemberPanel, MemberRoster};
pub use updates::{Change, Directory, Server};
