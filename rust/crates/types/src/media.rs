//! Pictures, encoded video and capture sources shared by `voice`, `video`, `session` and `app`.
//!
//! `voice` packs and unpacks H.264; `video` captures, encodes, decodes and plays. Neither
//! depends on the other: they meet at these types and traits.

use crate::Text;
use std::sync::Arc;

/// Larger pictures are refused before any allocation.
pub const MAX_PIXELS: u64 = 36_000_000;

/// One uncompressed picture, tightly packed BGRA with the origin at the top left.
#[derive(Clone)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    pixels: Arc<[u8]>,
}

impl Picture {
    /// `None` when the size is zero, too large or does not match the data.
    pub fn new(width: u32, height: u32, bgra: impl Into<Arc<[u8]>>) -> Option<Self> {
        let count = u64::from(width) * u64::from(height);
        let pixels = bgra.into();
        ((1..=MAX_PIXELS).contains(&count) && pixels.len() as u64 == count * 4).then_some(Self {
            width,
            height,
            pixels,
        })
    }
    pub fn bgra(&self) -> &Arc<[u8]> {
        &self.pixels
    }
}

impl std::fmt::Debug for Picture {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Picture({}x{})", self.width, self.height)
    }
}

/// One H.264 access unit in Annex B form.
#[derive(Clone, Default)]
pub struct AccessUnit {
    pub data: Vec<u8>,
    pub key: bool,
}

impl std::fmt::Debug for AccessUnit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "AccessUnit({} bytes, key: {})",
            self.data.len(),
            self.key
        )
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncoderSettings {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

/// A failure that ends a stream or player. The text is safe to show and to log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MediaError(pub Text);

impl std::fmt::Display for MediaError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for MediaError {}

/// Created, used and dropped on one thread, so implementations may hold COM objects.
pub trait VideoEncoder {
    /// Encodes one picture into `out`; `false` when the encoder needs more input first.
    fn encode(
        &mut self,
        picture: &Picture,
        key: bool,
        out: &mut AccessUnit,
    ) -> Result<bool, MediaError>;
    fn set_bitrate(&mut self, bitrate: u32) -> Result<(), MediaError>;
}

/// Created, used and dropped on one thread, so implementations may hold COM objects.
pub trait VideoDecoder {
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, MediaError>;
}

/// Makes codecs on the calling thread.
pub trait VideoCodecs: Send + Sync {
    fn encoder(&self, settings: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError>;
    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum CaptureKind {
    Monitor,
    Window,
}

/// Something that can be shared. `handle` is an HMONITOR or HWND, valid only in this session;
/// `process` guards against a window handle that was reused after the list was made.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct CaptureSource {
    pub kind: CaptureKind,
    pub handle: isize,
    pub process: u32,
    pub title: Text,
    /// Application name, or the display's resolution.
    pub detail: Text,
}

impl CaptureSource {
    /// `process` of a source that stands for the system's own chooser: what is shared is
    /// picked in its dialog once the capture starts. `detail` names what it offers.
    pub const CHOOSER: u32 = u32::MAX;

    pub fn is_chooser(&self) -> bool {
        self.process == Self::CHOOSER
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CaptureOptions {
    /// Tallest picture to deliver; the aspect ratio is kept.
    pub max_height: u32,
    pub fps: u32,
    pub cursor: bool,
}

pub type PictureSink = Box<dyn FnMut(Picture) + Send>;
/// Interleaved 48 kHz stereo.
pub type SoundSink = Box<dyn FnMut(&[i16]) + Send>;
/// Called once when capture stops by itself: the window closed, the display went away.
pub type CaptureEnded = Box<dyn FnOnce(MediaError) + Send>;

/// Capture runs until this is dropped. Dropping blocks only briefly.
pub trait Capture: Send {
    /// For a capture still waiting on the user: keeps `then`, runs it once pictures can flow
    /// and returns true. A refusal arrives through [`CaptureEnded`] instead. False, the
    /// usual answer, means it is already under way.
    fn when_ready(&mut self, _then: Box<dyn FnOnce() + Send>) -> bool {
        false
    }
}

/// The seam between screen capture and everything that uses it. Tests use a fake.
pub trait ScreenCapture: Send + Sync {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError>;
    /// A small still for the picker.
    fn thumbnail(&self, source: &CaptureSource, max: (u32, u32)) -> Option<Picture>;
    /// Never falls back from a window to the display behind it.
    fn start(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        sink: PictureSink,
        ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError>;
    /// System sound for a share, without this process's own output.
    fn sound(&self, sink: SoundSink, ended: CaptureEnded) -> Result<Box<dyn Capture>, MediaError>;
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pictures_must_match_their_size() {
        assert!(Picture::new(2, 1, vec![0; 8]).is_some());
        assert!(Picture::new(2, 1, vec![0; 7]).is_none());
        assert!(Picture::new(0, 1, vec![]).is_none());
        assert!(Picture::new(u32::MAX, u32::MAX, vec![0; 4]).is_none());
    }
}
