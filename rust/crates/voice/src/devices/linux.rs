//! Devices of the PulseAudio or PipeWire server ([`pulse`]). Without one, ALSA's default
//! PCM and nothing to choose from. Only listing and opening a stream touch either.

use super::pulse::{self, Work};
use super::{
    AudioDevices, AudioStream, CaptureSink, DeviceError, Direction, Endpoint, Lost, RenderSource,
    listing,
};
use aaacord_types::diag;
use cpal::{
    BufferSize, SampleRate, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

pub struct Desktop;

impl AudioStream for Stream {}

fn device(id: &str, input: bool) -> Result<cpal::Device, DeviceError> {
    let unavailable = DeviceError::Unavailable {
        input,
        default: id.is_empty(),
    };
    if !id.is_empty() {
        return Err(unavailable);
    }
    let host = cpal::default_host();
    if input {
        host.default_input_device()
    } else {
        host.default_output_device()
    }
    .ok_or(unavailable)
}

fn config(channels: u16) -> StreamConfig {
    StreamConfig {
        channels,
        sample_rate: SampleRate(48_000),
        buffer_size: BufferSize::Fixed(960),
    }
}

fn on_error(lost: Lost, input: bool) -> impl FnMut(cpal::StreamError) + Send {
    let mut callback = Some(lost);
    move |_| {
        if let Some(callback) = callback.take() {
            // cpal gives no system error code.
            diag::record(diag::Event::AudioLost {
                input,
                os_error: None,
            });
            callback();
        }
    }
}

fn start(
    stream: Result<Stream, cpal::BuildStreamError>,
    input: bool,
) -> Result<Box<dyn AudioStream>, DeviceError> {
    let stream = stream.map_err(|_| DeviceError::Unavailable {
        input,
        default: true,
    })?;
    stream.play().map_err(|_| DeviceError::Lost)?;
    Ok(Box::new(stream))
}

fn open(id: &str, work: Work, lost: Lost) -> Result<Box<dyn AudioStream>, DeviceError> {
    if let Some(server) = aaacord_pulse::reachable() {
        return pulse::open(&server, id, work, lost);
    }
    match work {
        Work::Capture(mut sink) => start(
            device(id, true)?.build_input_stream(
                &config(1),
                move |data: &[i16], _| sink(data),
                on_error(lost, true),
                None,
            ),
            true,
        ),
        Work::Play(mut source, _) => start(
            device(id, false)?.build_output_stream(
                &config(2),
                move |data: &mut [i16], _| source(data),
                on_error(lost, false),
                None,
            ),
            false,
        ),
    }
}

impl AudioDevices for Desktop {
    fn endpoints(&self, direction: Direction, current: &str) -> Vec<Endpoint> {
        let active =
            aaacord_pulse::reachable().and_then(|server| pulse::endpoints(&server, direction).ok());
        listing(active.unwrap_or_default(), current)
    }

    fn capture(
        &self,
        id: &str,
        sink: CaptureSink,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        open(id, Work::Capture(sink), lost)
    }

    fn play(
        &self,
        id: &str,
        source: RenderSource,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        open(id, Work::Play(source, false), lost)
    }

    fn play_call(
        &self,
        id: &str,
        source: RenderSource,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        open(id, Work::Play(source, true), lost)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn without_a_server_nothing_stands_in_for_a_chosen_device() {
        assert!(device("missing", true).is_err());
        assert!(device("missing", false).is_err());
    }
}
