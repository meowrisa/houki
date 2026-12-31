//! Audio endpoints behind a trait: [`wasapi::Wasapi`] on Windows, PulseAudio or PipeWire
//! on Linux and [`fake::FakeDevices`] for tests, which never touches hardware.
//!
//! Devices are named by endpoint id, never list position. An unavailable explicit
//! selection fails instead of quietly opening a different microphone.

pub mod fake;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod pulse;
#[cfg(target_os = "linux")]
pub use linux::Desktop as SystemAudio;
#[cfg(windows)]
pub use wasapi::Wasapi as SystemAudio;
#[cfg(windows)]
pub mod wasapi;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Input,
    Output,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Endpoint {
    pub id: String,
    pub label: String,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DeviceError {
    #[error(
        "The {} {} is unavailable. Choose another in Preferences → Voice & video.",
        if *.default { "default" } else { "saved" },
        if *.input { "microphone" } else { "playback device" }
    )]
    Unavailable { input: bool, default: bool },
    #[error("Audio device disconnected.")]
    Lost,
    #[cfg_attr(
        windows,
        error("Check Windows microphone access and audio devices. ({0})")
    )]
    #[cfg_attr(not(windows), error("Check your microphone and audio devices. ({0})"))]
    Backend(String),
}

/// Receives captured 48 kHz mono.
pub type CaptureSink = Box<dyn FnMut(&[i16]) + Send>;
/// Fills 48 kHz interleaved stereo for playback.
pub type RenderSource = Box<dyn FnMut(&mut [i16]) + Send>;
/// Called once if the device stops on its own.
pub type Lost = Box<dyn FnOnce() + Send>;

/// An open device. Dropping it stops the stream; no callback runs afterwards.
pub trait AudioStream: Send {}

pub trait AudioDevices: Send + Sync {
    /// "System default" first, then active endpoints. A missing `current` selection
    /// is listed as unavailable so preferences can still show it.
    fn endpoints(&self, direction: Direction, current: &str) -> Vec<Endpoint>;

    fn capture(
        &self,
        id: &str,
        sink: CaptureSink,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError>;

    fn play(
        &self,
        id: &str,
        source: RenderSource,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError>;

    /// [`AudioDevices::play`] for a call, which a desktop may lower other sound for.
    fn play_call(
        &self,
        id: &str,
        source: RenderSource,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        self.play(id, source, lost)
    }
}

/// Adds the default and missing-selection rows around the active endpoints.
pub(crate) fn listing(active: Vec<Endpoint>, current: &str) -> Vec<Endpoint> {
    let mut result = vec![Endpoint {
        id: String::new(),
        label: "System default".into(),
    }];
    result.extend(active);
    if !current.is_empty() && result.iter().all(|e| e.id != current) {
        result.push(Endpoint {
            id: current.into(),
            label: "Saved device unavailable".into(),
        });
    }
    result
}
