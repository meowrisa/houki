//! Screen capture, H.264 codecs, system sound and the media player.
//!
//! - [`WindowsCapture`] implements `ScreenCapture` over Windows.Graphics.Capture and
//!   process-excluding loopback. Building one touches nothing.
//! - [`MediaFoundationCodecs`] implements `VideoCodecs`.
//! - [`Player`] plays a local file or an in-memory video and feeds a [`SoundOutput`].
//! - `FakeCapture` (feature `fake`) is a synthetic picture and tone for other crates' tests.
//!
//! Everything that touches Windows runs on threads this crate owns, or on the thread that
//! made the codec. Nothing polls while idle and nothing is logged.

#![cfg(windows)]

mod capture;
mod codec;
mod com;
mod h264;
#[cfg(test)]
mod measure;
mod pixels;
mod player;
mod signal;
#[cfg(test)]
mod testing;

pub use capture::WindowsCapture;
#[cfg(any(test, feature = "fake"))]
pub use capture::fake::FakeCapture;
pub use codec::{EncoderPreference, MediaFoundationCodecs, encoded_size, hardware_encoder_present};
pub use h264::{contains_unit, unit_types};
pub use pixels::{fit, share_size};
pub use player::{
    MediaSource, Player, PlayerOptions, PlayerStatus, SoundOutput, is_supported_video,
};

use aaacord_types::media::MediaError;

pub(crate) fn fail(text: &'static str) -> MediaError {
    MediaError(text.into())
}

/// Windows error codes are safe to show; their messages can name files.
#[cfg(windows)]
pub(crate) fn os_error(text: &'static str, error: &windows::core::Error) -> MediaError {
    MediaError(format!("{text} (0x{:08X})", error.code().0).into())
}
