//! Screen, window and system-sound capture. The system calls sit behind [`Platform`] so
//! that filtering, pacing, scaling, verification and lifetime are tested with fakes.

mod engine;
#[cfg(any(test, feature = "fake"))]
pub(crate) mod fake;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod linux_sound;
mod rules;
#[cfg(test)]
mod tests;
#[cfg(windows)]
mod win;

#[cfg(target_os = "linux")]
pub use linux::LinuxCapture;

use crate::signal::Signal;
#[cfg(any(windows, test))]
use aaacord_types::media::{Capture, Picture, ScreenCapture};
#[cfg(windows)]
use aaacord_types::media::{CaptureEnded, PictureSink, SoundSink};
use aaacord_types::media::{CaptureOptions, CaptureSource, MediaError};
use std::sync::Arc;
use std::time::Duration;

#[derive(Clone, Debug)]
pub(crate) struct Monitor {
    pub handle: isize,
    pub device: String,
    pub left: i32,
    pub top: i32,
    /// Physical pixels.
    pub width: u32,
    pub height: u32,
    pub primary: bool,
}

/// A top-level window as found, before any filtering.
#[derive(Clone, Debug)]
pub(crate) struct Window {
    pub handle: isize,
    pub process: u32,
    pub title: String,
    pub class: String,
    pub visible: bool,
    pub cloaked: bool,
    pub tool: bool,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct WindowState {
    pub process: u32,
    /// The window asks not to be captured; frames of it would be black or empty.
    pub hidden_from_capture: bool,
}

/// BGRA rows in memory the platform owns, valid only during the call.
#[derive(Clone, Copy)]
pub(crate) struct FrameView<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub width: u32,
    pub height: u32,
    /// Size of what was captured; larger than the view when the GPU already scaled it.
    pub source: (u32, u32),
}

pub(crate) struct Still {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Made, used and dropped on one capture thread.
pub(crate) trait Frames {
    /// Hands the newest unread picture to `take`; false when there is none.
    fn newest(&mut self, take: &mut dyn FnMut(FrameView<'_>)) -> Result<bool, MediaError>;
    /// The system says the item is gone.
    fn closed(&self) -> bool;
    /// When a source that raises no events should be read again.
    fn due_in(&self) -> Option<Duration> {
        None
    }
    /// The user has not yet said what to share; see `Capture::when_ready`.
    fn pending(&self) -> bool {
        false
    }
}

/// Made, used and dropped on one capture thread.
pub(crate) trait Samples {
    /// Hands over everything waiting, as interleaved 48 kHz stereo.
    fn read(&mut self, take: &mut dyn FnMut(&[i16])) -> Result<(), MediaError>;
    fn due_in(&self) -> Option<Duration> {
        None
    }
}

/// The calls into the system. `wake` is signalled when a stream has something.
pub(crate) trait Platform: Send + Sync + 'static {
    fn own_process(&self) -> u32;
    fn monitors(&self) -> Result<Vec<Monitor>, MediaError>;
    /// Every top-level window in Z order.
    fn windows(&self) -> Result<Vec<Window>, MediaError>;
    fn app_name(&self, process: u32) -> String;
    fn window(&self, handle: isize) -> Option<WindowState>;
    fn monitor(&self, handle: isize) -> Option<Monitor>;
    /// Whether a chooser source still stands for something this platform offers.
    fn chosen(&self, _source: &CaptureSource) -> bool {
        false
    }
    fn still(&self, source: &CaptureSource) -> Option<Still>;
    fn video(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Box<dyn Frames>, MediaError>;
    fn sound(&self, wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError>;
}

/// Capture through Windows. Making one does nothing; only its methods look at the desktop,
/// and every one of them follows an explicit choice by the user.
#[cfg(windows)]
pub struct WindowsCapture(engine::Engine<win::Desktop>);

#[cfg(windows)]
impl WindowsCapture {
    pub fn new() -> Self {
        Self(engine::Engine {
            platform: Arc::new(win::Desktop),
        })
    }
}

#[cfg(windows)]
impl Default for WindowsCapture {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(windows)]
impl ScreenCapture for WindowsCapture {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        self.0.sources()
    }
    fn thumbnail(&self, source: &CaptureSource, max: (u32, u32)) -> Option<Picture> {
        self.0.thumbnail(source, max)
    }
    fn start(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        sink: PictureSink,
        ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        self.0.start(source, options, sink, ended)
    }
    fn sound(&self, sink: SoundSink, ended: CaptureEnded) -> Result<Box<dyn Capture>, MediaError> {
        self.0.sound(sink, ended)
    }
}
