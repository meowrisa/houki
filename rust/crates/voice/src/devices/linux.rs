//! Use ALSA's default PCM, including PipeWire or PulseAudio when routed through
//! their ALSA plugins. Only opening a stream may touch the audio server.
use super::{
    AudioDevices, AudioStream, CaptureSink, DeviceError, Direction, Endpoint, Lost, RenderSource,
    listing,
};
use cpal::{
    BufferSize, SampleRate, Stream, StreamConfig,
    traits::{DeviceTrait, HostTrait, StreamTrait},
};

pub struct Alsa;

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

fn on_error(lost: Lost) -> impl FnMut(cpal::StreamError) + Send {
    let mut callback = Some(lost);
    move |_| {
        if let Some(callback) = callback.take() {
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

impl AudioDevices for Alsa {
    fn endpoints(&self, _: Direction, current: &str) -> Vec<Endpoint> {
        listing(Vec::new(), current)
    }

    fn capture(
        &self,
        id: &str,
        mut sink: CaptureSink,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        start(
            device(id, true)?.build_input_stream(
                &config(1),
                move |data: &[i16], _| sink(data),
                on_error(lost),
                None,
            ),
            true,
        )
    }

    fn play(
        &self,
        id: &str,
        mut source: RenderSource,
        lost: Lost,
    ) -> Result<Box<dyn AudioStream>, DeviceError> {
        start(
            device(id, false)?.build_output_stream(
                &config(2),
                move |data: &mut [i16], _| source(data),
                on_error(lost),
                None,
            ),
            false,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn never_substitute_a_default_for_an_unknown_device() {
        assert!(device("missing", true).is_err());
        assert!(device("missing", false).is_err());
        assert_eq!(Alsa.endpoints(Direction::Input, "missing")[1].id, "missing");
    }
}
