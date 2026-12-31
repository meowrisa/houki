//! `VideoCodecs` through GStreamer.
use aaacord_types::media::{EncoderSettings, MediaError, VideoCodecs, VideoDecoder, VideoEncoder};

#[derive(Clone, Copy, Debug, Default)]
pub struct GStreamerCodecs;

impl VideoCodecs for GStreamerCodecs {
    fn encoder(&self, _: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
        Err(crate::fail("The H.264 encoder is unavailable."))
    }
    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError> {
        Err(crate::fail("The H.264 decoder is unavailable."))
    }
}
