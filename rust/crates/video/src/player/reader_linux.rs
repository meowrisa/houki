//! Decoded frames and sound of one file or buffer, through GStreamer.
use super::MediaSource;
use crate::fail;
use aaacord_types::media::{MediaError, Picture};
use std::time::Duration;

pub(crate) struct Frame {
    pub at: Duration,
    pub length: Duration,
}

pub(crate) struct Reader {
    pub duration: Option<Duration>,
    pub has_audio: bool,
}

impl Reader {
    pub fn open(_: &MediaSource, _: bool) -> Result<Self, MediaError> {
        Err(fail("Video unavailable."))
    }
    pub fn video(&mut self) -> Result<Option<Frame>, MediaError> {
        Ok(None)
    }
    pub fn picture(&mut self, _: &Frame, _: u32) -> Result<Picture, MediaError> {
        Err(fail("Video unavailable."))
    }
    /// Lets go of what a paused or hidden player does not need.
    pub fn release(&mut self) {}
    pub fn audio(&mut self, _: &mut Vec<i16>) -> Result<Option<Duration>, MediaError> {
        Ok(None)
    }
    pub fn seek(&mut self, _: Duration) -> Result<(), MediaError> {
        Ok(())
    }
}
