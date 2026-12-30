//! The call engine can run audio without platform screen capture or H.264.
use aaacord_types::media::*;

pub struct Unavailable;

fn unavailable() -> MediaError {
    MediaError("Go Live is unavailable on this platform.".into())
}

impl VideoCodecs for Unavailable {
    fn encoder(&self, _: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
        Err(unavailable())
    }
    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError> {
        Err(unavailable())
    }
}

impl ScreenCapture for Unavailable {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        Err(unavailable())
    }
    fn thumbnail(&self, _: &CaptureSource, _: (u32, u32)) -> Option<Picture> {
        None
    }
    fn start(
        &self,
        _: &CaptureSource,
        _: CaptureOptions,
        _: PictureSink,
        _: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        Err(unavailable())
    }
    fn sound(&self, _: SoundSink, _: CaptureEnded) -> Result<Box<dyn Capture>, MediaError> {
        Err(unavailable())
    }
}
