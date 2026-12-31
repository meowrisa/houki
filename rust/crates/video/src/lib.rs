//! Screen capture, H.264 codecs, system sound and the media player.
//!
//! - [`SystemCapture`] implements `ScreenCapture`: Windows.Graphics.Capture and
//!   process-excluding loopback on Windows, X11 or the desktop portal and PulseAudio on
//!   Linux. Building one touches nothing.
//! - [`SystemCodecs`] implements `VideoCodecs` with Media Foundation or GStreamer.
//! - [`Player`] plays a local file or an in-memory video and feeds a [`SoundOutput`].
//! - `FakeCapture` (feature `fake`) is a synthetic picture and tone for other crates' tests.
//!
//! Everything that touches the system runs on threads this crate owns, or on the thread that
//! made the codec. Nothing polls while idle and nothing is logged.

mod capture;
mod codec;
mod com;
#[cfg(target_os = "linux")]
mod gst;
mod h264;
#[cfg(test)]
#[cfg(windows)]
mod measure;
mod pixels;
mod player;
mod signal;
#[cfg(test)]
#[cfg_attr(target_os = "linux", allow(dead_code))]
mod testing;

#[cfg(target_os = "linux")]
pub use capture::LinuxCapture as SystemCapture;
#[cfg(windows)]
pub use capture::WindowsCapture as SystemCapture;
#[cfg(any(test, feature = "fake"))]
pub use capture::fake::FakeCapture;
#[cfg(target_os = "linux")]
pub use codec::GStreamerCodecs as SystemCodecs;
pub use codec::encoded_size;
#[cfg(windows)]
pub use codec::{
    EncoderPreference, MediaFoundationCodecs as SystemCodecs, hardware_encoder_present,
};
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
