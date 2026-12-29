//! In-memory devices. Tests drive capture and playback by hand; nothing reaches
//! the operating system.

use super::{
    AudioDevices, AudioStream, CaptureSink, DeviceError, Direction, Endpoint, Lost, RenderSource,
    listing,
};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

#[derive(Default)]
struct State {
    mic: Option<(u64, String)>,
    output: Option<(u64, String)>,
    sink: Option<CaptureSink>,
    source: Option<RenderSource>,
    mic_lost: Option<Lost>,
    output_lost: Option<Lost>,
    captures: usize,
    next: u64,
    missing: Vec<String>,
}

#[derive(Clone, Default)]
pub struct FakeDevices {
    state: Arc<Mutex<State>>,
}

struct Stream {
    state: Arc<Mutex<State>>,
    serial: u64,
    input: bool,
}

impl AudioStream for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        let mut state = lock(&self.state);
        if self.input {
            if state.mic.as_ref().is_some_and(|(n, _)| *n == self.serial) {
                state.mic = None;
                state.sink = None;
                state.mic_lost = None;
            }
        } else if state
            .output
            .as_ref()
            .is_some_and(|(n, _)| *n == self.serial)
        {
            state.output = None;
            state.source = None;
            state.output_lost = None;
        }
    }
}

fn lock(state: &Mutex<State>) -> MutexGuard<'_, State> {
    state.lock().unwrap_or_else(PoisonError::into_inner)
}

impl FakeDevices {
    pub fn new() -> Self {
        Self::default()
    }

    /// The id of the open microphone.
    pub fn mic(&self) -> Option<String> {
        lock(&self.state).mic.as_ref().map(|(_, id)| id.clone())
    }

    /// The id of the open playback device.
    pub fn output(&self) -> Option<String> {
        lock(&self.state).output.as_ref().map(|(_, id)| id.clone())
    }

    /// How many times a microphone has been opened.
    pub fn captures(&self) -> usize {
        lock(&self.state).captures
    }

    /// Feeds mono samples to the open microphone, if any.
    pub fn speak(&self, mono: &[i16]) {
        let mut state = lock(&self.state);
        if let Some(sink) = &mut state.sink {
            sink(mono);
        }
    }

    /// Takes the capture callback, to deliver audio late after the stream closed.
    pub fn take_sink(&self) -> Option<CaptureSink> {
        lock(&self.state).sink.take()
    }

    /// Pulls playback samples; silence when nothing is open.
    pub fn listen(&self, out: &mut [i16]) {
        let mut state = lock(&self.state);
        match &mut state.source {
            Some(source) => source(out),
            None => out.fill(0),
        }
    }

    /// Makes opening `id` fail.
    pub fn unplug(&self, id: &str) {
        lock(&self.state).missing.push(id.into());
    }

    /// Reports the open microphone, or else the output, as disconnected.
    pub fn disconnect(&self) {
        let lost = {
            let mut state = lock(&self.state);
            state.mic_lost.take().or_else(|| state.output_lost.take())
        };
        if let Some(lost) = lost {
            lost();
        }
    }
}

impl AudioDevices for FakeDevices {
    fn endpoints(&self, direction: Direction, current: &str) -> Vec<Endpoint> {
        let (id, label) = match direction {
            Direction::Input => ("fake-mic", "Fake microphone"),
            Direction::Output => ("fake-speakers", "Fake speakers"),
        };
        listing(
            vec![Endpoint {
                id: id.into(),
                label: label.into(),
            }],
            current,
        )
    }

    fn capture(
        &self,
        id: &str,
        sink: CaptureSink,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        let mut state = lock(&self.state);
        if state.missing.iter().any(|m| m == id) {
            return Err(DeviceError::Unavailable {
                input: true,
                default: id.is_empty(),
            });
        }
        state.next += 1;
        state.captures += 1;
        let serial = state.next;
        state.mic = Some((serial, id.into()));
        state.sink = Some(sink);
        state.mic_lost = Some(lost);
        Ok(Box::new(Stream {
            state: self.state.clone(),
            serial,
            input: true,
        }))
    }

    fn play(
        &self,
        id: &str,
        source: RenderSource,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        let mut state = lock(&self.state);
        if state.missing.iter().any(|m| m == id) {
            return Err(DeviceError::Unavailable {
                input: false,
                default: id.is_empty(),
            });
        }
        state.next += 1;
        let serial = state.next;
        state.output = Some((serial, id.into()));
        state.source = Some(source);
        state.output_lost = Some(lost);
        Ok(Box::new(Stream {
            state: self.state.clone(),
            serial,
            input: false,
        }))
    }
}
