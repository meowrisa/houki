//! Capture on Linux.
use aaacord_types::media::{
    Capture, CaptureEnded, CaptureOptions, CaptureSource, MediaError, Picture, PictureSink,
    ScreenCapture, SoundSink,
};

#[derive(Default)]
pub struct LinuxCapture;

impl LinuxCapture {
    pub fn new() -> Self {
        Self
    }
}

impl ScreenCapture for LinuxCapture {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        Err(crate::fail("Screen capture is unavailable."))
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
        Err(crate::fail("Screen capture is unavailable."))
    }
    fn sound(&self, _: SoundSink, _: CaptureEnded) -> Result<Box<dyn Capture>, MediaError> {
        Err(crate::fail("System sound is unavailable."))
    }
}
