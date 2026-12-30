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

#[cfg(not(windows))]
mod unavailable;
#[cfg(not(windows))]
pub use unavailable::Unavailable;

#[cfg(windows)]
mod capture;
#[cfg(windows)]
mod codec;
#[cfg(windows)]
mod com;
#[cfg(windows)]
mod h264;
#[cfg(test)]
#[cfg(windows)]
mod measure;
#[cfg(windows)]
mod pixels;
#[cfg(windows)]
mod player;
#[cfg(windows)]
mod signal;
#[cfg(test)]
#[cfg(windows)]
mod testing;

#[cfg(windows)]
pub use capture::WindowsCapture;
#[cfg(any(test, feature = "fake"))]
#[cfg(windows)]
pub use capture::fake::FakeCapture;
#[cfg(windows)]
pub use codec::{EncoderPreference, MediaFoundationCodecs, encoded_size, hardware_encoder_present};
#[cfg(windows)]
pub use h264::{contains_unit, unit_types};
#[cfg(windows)]
pub use pixels::{fit, share_size};
#[cfg(windows)]
pub use player::{
    MediaSource, Player, PlayerOptions, PlayerStatus, SoundOutput, is_supported_video,
};

#[cfg(windows)]
use aaacord_types::media::MediaError;

#[cfg(windows)]
pub(crate) fn fail(text: &'static str) -> MediaError {
    MediaError(text.into())
}

/// Windows error codes are safe to show; their messages can name files.
#[cfg(windows)]
pub(crate) fn os_error(text: &'static str, error: &windows::core::Error) -> MediaError {
    MediaError(format!("{text} (0x{:08X})", error.code().0).into())
}
