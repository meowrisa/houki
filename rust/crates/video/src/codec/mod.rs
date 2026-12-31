//! `VideoCodecs` through Media Foundation on Windows and GStreamer on Linux.

#[cfg(windows)]
pub(crate) mod decoder;
#[cfg(windows)]
pub(crate) mod encoder;
#[cfg(target_os = "linux")]
mod gstreamer;
#[cfg(windows)]
pub(crate) mod mf;
#[cfg(test)]
#[cfg(windows)]
mod tests;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
pub use gstreamer::GStreamerCodecs;
#[cfg(windows)]
pub use windows::{EncoderPreference, MediaFoundationCodecs, hardware_encoder_present};

use crate::h264;

pub(crate) const MIN_BITRATE: u32 = 64_000;
pub(crate) const MAX_BITRATE: u32 = 20_000_000;
const MIN_SIDE: u32 = 34;

/// The size an encoder made for `width x height` produces: even, rounded down. `None` when
/// the encoder would refuse it.
pub fn encoded_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let (w, h) = (width & !1, height & !1);
    let fits = (MIN_SIDE..=h264::MAX_SIDE).contains(&w)
        && (MIN_SIDE..=h264::MAX_SIDE).contains(&h)
        && u64::from(w) * u64::from(h) <= h264::MAX_AREA;
    fits.then_some((w, h))
}
