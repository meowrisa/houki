//! Capture on Linux: X11 on an X session, the desktop portal and PipeWire on Wayland.

mod pixmap;
mod portal;
mod stream;
#[cfg(test)]
mod tests;
mod x11;

use super::engine::Engine;
use aaacord_types::media::{
    Capture, CaptureEnded, CaptureOptions, CaptureSource, MediaError, Picture, PictureSink,
    ScreenCapture, SoundSink,
};
use std::ffi::OsStr;
use std::sync::Arc;

/// Stands in until the system-sound module lands. The lead replaces this with
/// `capture/linux_sound.rs`.
mod linux_sound {
    use crate::capture::Samples;
    use crate::signal::Signal;
    use aaacord_types::media::MediaError;
    use std::sync::Arc;

    pub(crate) fn open(_wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError> {
        Err(crate::fail("System sound is unavailable."))
    }
}

enum Backend {
    X11(Engine<x11::X11>),
    Portal(Engine<portal::Portal>),
}

pub struct LinuxCapture(Backend);

/// The session GPUI draws on: it takes Wayland whenever one is named. There an X11 capture
/// would show only XWayland's black screen, so it is never the fallback.
fn wayland(display: Option<&OsStr>) -> bool {
    display.is_some_and(|name| !name.is_empty())
}

impl LinuxCapture {
    /// Connects to nothing until a method is called.
    pub fn new() -> Self {
        Self(if wayland(std::env::var_os("WAYLAND_DISPLAY").as_deref()) {
            Backend::Portal(Engine {
                platform: Arc::new(portal::Portal::new(None)),
            })
        } else {
            Backend::X11(Engine {
                platform: Arc::new(x11::X11::new(None, std::process::id())),
            })
        })
    }

    fn engine(&self) -> &dyn ScreenCapture {
        match &self.0 {
            Backend::X11(engine) => engine,
            Backend::Portal(engine) => engine,
        }
    }
}

impl Default for LinuxCapture {
    fn default() -> Self {
        Self::new()
    }
}

impl ScreenCapture for LinuxCapture {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        match &self.0 {
            Backend::X11(engine) => engine.sources(),
            Backend::Portal(engine) => engine.platform.sources(),
        }
    }
    fn thumbnail(&self, source: &CaptureSource, max: (u32, u32)) -> Option<Picture> {
        self.engine().thumbnail(source, max)
    }
    fn start(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        sink: PictureSink,
        ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        self.engine().start(source, options, sink, ended)
    }
    fn sound(&self, sink: SoundSink, ended: CaptureEnded) -> Result<Box<dyn Capture>, MediaError> {
        self.engine().sound(sink, ended)
    }
}
