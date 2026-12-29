//! The Windows half of [`Platform`]. Listing, thumbnails, capture and loopback read the
//! real desktop and its sound, so no test calls them.

pub(crate) mod d3d;
mod frames;
mod sound;
mod sources;
mod still;

use super::{Frames, Monitor, Platform, Samples, Still, Window, WindowState};
use crate::signal::Signal;
use aaacord_types::media::{CaptureOptions, CaptureSource, MediaError};
use std::sync::Arc;

pub(crate) struct Desktop;

impl Platform for Desktop {
    fn own_process(&self) -> u32 {
        std::process::id()
    }
    fn monitors(&self) -> Result<Vec<Monitor>, MediaError> {
        sources::monitors()
    }
    fn windows(&self) -> Result<Vec<Window>, MediaError> {
        sources::windows()
    }
    fn app_name(&self, process: u32) -> String {
        sources::app_name(process)
    }
    fn window(&self, handle: isize) -> Option<WindowState> {
        sources::window(handle)
    }
    fn monitor(&self, handle: isize) -> Option<Monitor> {
        sources::monitor(handle)
    }
    fn still(&self, source: &CaptureSource) -> Option<Still> {
        still::still(source)
    }
    fn video(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Box<dyn Frames>, MediaError> {
        Ok(Box::new(frames::Graphics::open(source, options, wake)?))
    }
    fn sound(&self, wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError> {
        Ok(Box::new(sound::Loopback::open(wake)?))
    }
}
