//! What a thread must hold open while it uses the system's media services.

#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::*;

/// Nothing to start on Linux: GStreamer initialises itself once.
#[cfg(target_os = "linux")]
pub(crate) struct Apartment;

#[cfg(target_os = "linux")]
impl Apartment {
    pub fn com() -> Result<Self, aaacord_types::media::MediaError> {
        Ok(Self)
    }
    pub fn media() -> Result<Self, aaacord_types::media::MediaError> {
        Ok(Self)
    }
}
