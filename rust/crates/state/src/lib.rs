//! Offline application state for Houki: settings, the open workspace, the sidebar,
//! palettes, shortcuts, send pacing and the demo workspace.
//!
//! No UI types, no network, no async. The only I/O is reading and writing the
//! settings file in [`settings`].

pub mod alerts;
pub mod pacing;
pub mod palette;
pub mod sample;
pub mod settings;
pub mod shortcuts;
pub mod sidebar;
pub mod workspace;

pub use indexmap::{IndexMap, IndexSet};
pub use settings::{Layout, Settings};
pub use workspace::{Group, Room, Workspace};
