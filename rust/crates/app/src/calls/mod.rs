//! Call controls: status strip, stage, mixer, ringing, voice memos and voice preferences.
//!
//! Every view is built from the [`Store`](crate::store::Store) and the [`CallCenter`],
//! reads the center's snapshot and sends [`CallCmd`]s only for an explicit click or key.
//! [`actions`] holds the same actions for menus, shortcuts and the sidebar footer.
//!
//! [`CallCmd`]: aaacord_session::calls::contract::CallCmd

pub mod actions;
pub mod center;
mod lease;
pub mod memo;
pub mod mixer;
pub mod model;
pub mod preferences;
pub mod ring;
pub mod stage;
pub mod strip;
pub mod talk_key;
pub(crate) mod widgets;

#[cfg(test)]
mod tests;

pub use center::{CallCenter, CallCenterEvent};
pub use memo::{MemoEvent, MemoPanel};
pub use mixer::{Mixer, MixerEvent};
pub use preferences::VoicePreferences;
pub use ring::RingBar;
pub use stage::{StageEvent, VoiceStage, start_call_button};
pub use strip::{ConnectedStrip, StripEvent};
