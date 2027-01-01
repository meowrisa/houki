//! Streams on a PulseAudio or pipewire-pulse server, which converts between the device's
//! format and ours (48 kHz; mono capture, stereo render). Devices are named by their
//! server name, which survives unplugging and reboots.
//!
//! Each stream has a connection and a thread of its own. The thread waits for the
//! server; dropping the stream closes the connection, which ends the thread.
//!
//! A chosen device is pinned: the server may neither move the stream nor put it on
//! another device, and if it does anyway the stream counts as lost. An empty id leaves
//! the choice to the server, which moves the stream when the default changes.

use super::{AudioStream, CaptureSink, DeviceError, Direction, Endpoint, Lost, RenderSource};
use aaacord_pulse::protocol::{
    self, ChannelMap, Command, Props, SampleFormat, SampleSpec, SubscriptionEventType,
    SubscriptionMask,
    stream::{BufferAttr, StreamFlags},
};
use aaacord_pulse::{Client, Closer, Error, Packet, stream_props};
use aaacord_types::diag;
use std::ffi::{CStr, CString};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

const RATE: u32 = 48_000;
/// The server buffers 40 ms of playback, as the WASAPI stream does.
const PLAY_BYTES: u32 = RATE * 4 / 25;
/// It asks for no less than 10 ms at a time.
const REQUEST_BYTES: u32 = RATE * 4 / 100;
/// Capture arrives 10 ms at a time.
const FRAGMENT_BYTES: u32 = RATE * 2 / 100;
/// The source is asked for at most 20 ms of stereo at a time.
const BLOCK: usize = RATE as usize / 50 * 2;
/// The name of the output a server makes up when it has none.
const NO_OUTPUT: &[u8] = b"auto_null";

fn text(value: Option<&CStr>) -> String {
    value.map_or_else(String::new, |v| v.to_string_lossy().into_owned())
}

pub(super) fn endpoints(server: &Path, direction: Direction) -> Result<Vec<Endpoint>, Error> {
    active(&mut Client::connect(server)?, direction)
}

/// The active devices. Monitors of outputs are not microphones.
fn active(client: &mut Client, direction: Direction) -> Result<Vec<Endpoint>, Error> {
    let endpoint = |name: CString, description: Option<CString>| {
        let id = name.to_string_lossy().into_owned();
        let label = text(description.as_deref());
        Endpoint {
            label: if label.is_empty() { id.clone() } else { label },
            id,
        }
    };
    Ok(match direction {
        Direction::Input => client
            .request::<protocol::SourceInfoList>(&Command::GetSourceInfoList)?
            .into_iter()
            .filter(|s| s.monitor_of_sink_index.is_none())
            .map(|s| endpoint(s.name, s.description))
            .collect(),
        Direction::Output => client
            .request::<protocol::SinkInfoList>(&Command::GetSinkInfoList)?
            .into_iter()
            .filter(|s| s.name.as_bytes() != NO_OUTPUT)
            .map(|s| endpoint(s.name, s.description))
            .collect(),
    })
}

/// Whether the source `name` is a microphone and not what an output is playing.
fn microphone(client: &mut Client, name: &CStr) -> Result<bool, Error> {
    let info: protocol::SourceInfo =
        client.request(&Command::GetSourceInfo(protocol::GetSourceInfo {
            index: None,
            name: Some(name.into()),
        }))?;
    Ok(info.monitor_of_sink_index.is_none())
}

fn exists(client: &mut Client, direction: Direction, name: &CStr) -> Result<bool, Error> {
    let found = match direction {
        Direction::Input => microphone(client, name),
        Direction::Output => client
            .request::<protocol::SinkInfo>(&Command::GetSinkInfo(protocol::GetSinkInfo {
                index: None,
                name: Some(name.into()),
            }))
            .map(|_| true),
    };
    match found {
        Err(Error::Server(_)) => Ok(false),
        other => other,
    }
}

/// Whether a stream the server put on `name` by default is on a real device. A computer
/// without a microphone may make what it plays the default one, and one without an
/// output is given a made-up one.
fn usable(client: &mut Client, direction: Direction, name: &CStr) -> Result<bool, Error> {
    match direction {
        Direction::Input => microphone(client, name),
        Direction::Output => Ok(name.to_bytes() != NO_OUTPUT),
    }
}

/// Keeps a stream off every device but the one it names, in the words of PipeWire's
/// session manager. PulseAudio needs only the `no_move` flag.
fn pin(props: &mut Props) {
    for key in [
        c"node.dont-reconnect",
        c"node.dont-fallback",
        c"node.dont-move",
    ] {
        props.set_bytes(key, b"true\0");
    }
}

pub(super) enum Work {
    Capture(CaptureSink),
    /// `true` for the sound of a call.
    Play(RenderSource, bool),
}

struct Open {
    client: Client,
    channel: u32,
    direction: Direction,
    /// The chosen device; `None` follows the default.
    pinned: Option<CString>,
}

impl Open {
    fn may_be_on(&mut self, device: &CStr) -> Result<bool, Error> {
        match &self.pinned {
            Some(name) => Ok(name.as_c_str() == device),
            None => usable(&mut self.client, self.direction, device),
        }
    }
}

/// Creates the stream and checks that it landed where it was meant to. `requested` is
/// what a playback stream wants at once.
fn create(server: &Path, id: &str, work: &Work) -> Result<(Open, u32), Error> {
    let refused = || Error::Server(protocol::PulseError::NoEntity);
    let direction = match work {
        Work::Capture(_) => Direction::Input,
        Work::Play(..) => Direction::Output,
    };
    let pinned = (!id.is_empty())
        .then(|| CString::new(id))
        .transpose()
        .map_err(|_| refused())?;
    let mut client = Client::connect(server)?;
    if let Some(name) = &pinned
        && !exists(&mut client, direction, name)?
    {
        return Err(refused());
    }
    // To hear of devices that go away.
    client.ack(&Command::Subscribe(match direction {
        Direction::Input => SubscriptionMask::SOURCE,
        Direction::Output => SubscriptionMask::SINK,
    }))?;
    let flags = StreamFlags {
        no_move: pinned.is_some(),
        adjust_latency: true,
        ..Default::default()
    };
    let (channel, device, requested) = match work {
        Work::Capture(_) => {
            let mut props = stream_props("Microphone", Some("phone"));
            if pinned.is_some() {
                pin(&mut props);
            }
            let reply: protocol::CreateRecordStreamReply =
                client.request(&Command::CreateRecordStream(protocol::RecordStreamParams {
                    sample_spec: SampleSpec {
                        format: SampleFormat::S16Le,
                        channels: 1,
                        sample_rate: RATE,
                    },
                    channel_map: ChannelMap::mono(),
                    source_name: pinned.clone(),
                    buffer_attr: BufferAttr {
                        fragment_size: FRAGMENT_BYTES,
                        ..Default::default()
                    },
                    flags,
                    props,
                    ..Default::default()
                }))?;
            (reply.channel, reply.sink_name, 0)
        }
        Work::Play(_, call) => {
            let mut props = if *call {
                stream_props("Voice call", Some("phone"))
            } else {
                stream_props("Sound", None)
            };
            if pinned.is_some() {
                pin(&mut props);
            }
            let reply: protocol::CreatePlaybackStreamReply = client.request(
                &Command::CreatePlaybackStream(protocol::PlaybackStreamParams {
                    sample_spec: SampleSpec {
                        format: SampleFormat::S16Le,
                        channels: 2,
                        sample_rate: RATE,
                    },
                    channel_map: ChannelMap::stereo(),
                    sink_name: pinned.clone(),
                    buffer_attr: BufferAttr {
                        target_length: PLAY_BYTES,
                        pre_buffering: 0,
                        minimum_request_length: REQUEST_BYTES,
                        ..Default::default()
                    },
                    flags,
                    props,
                    ..Default::default()
                }),
            )?;
            (reply.channel, reply.sink_name, reply.requested_bytes)
        }
    };
    match &pinned {
        Some(name) if device.as_ref() != Some(name) => return Err(refused()),
        None => {
            if let Some(device) = &device
                && !usable(&mut client, direction, device)?
            {
                return Err(refused());
            }
        }
        _ => {}
    }
    Ok((
        Open {
            client,
            channel,
            direction,
            pinned,
        },
        requested,
    ))
}

/// Asks the source for `bytes` of audio and sends it.
fn fill(
    open: &mut Open,
    bytes: u32,
    source: &mut RenderSource,
    stop: &AtomicBool,
) -> Result<(), Error> {
    let mut block = [0i16; BLOCK];
    let mut audio = [0u8; BLOCK * 2];
    let mut left = (bytes as usize / 4) * 2;
    while left > 0 && !stop.load(Ordering::Acquire) {
        let count = left.min(BLOCK);
        source(&mut block[..count]);
        for (into, sample) in audio.as_chunks_mut::<2>().0.iter_mut().zip(&block[..count]) {
            *into = sample.to_le_bytes();
        }
        open.client.write(open.channel, &audio[..count * 2])?;
        left -= count;
    }
    Ok(())
}

/// Runs until the connection is closed or the device is gone.
fn run(open: &mut Open, work: &mut Work, requested: u32, stop: &AtomicBool) -> Result<(), Error> {
    if let Work::Play(source, _) = work {
        fill(open, requested, source, stop)?;
    }
    let mut samples = Vec::new();
    // A capture packet need not end on a sample.
    let mut odd = None;
    while !stop.load(Ordering::Acquire) {
        match open.client.next()? {
            Packet::Data(channel, data) if channel == open.channel => {
                let Work::Capture(sink) = work else {
                    continue;
                };
                samples.clear();
                for byte in data {
                    match odd.take() {
                        Some(low) => samples.push(i16::from_le_bytes([low, byte])),
                        None => odd = Some(byte),
                    }
                }
                if !samples.is_empty() {
                    sink(&samples);
                }
            }
            Packet::Event(Command::Request(request)) if request.channel == open.channel => {
                if let Work::Play(source, _) = work {
                    fill(open, request.length, source, stop)?;
                }
            }
            Packet::Event(Command::PlaybackStreamKilled(channel))
                if channel == open.channel && open.direction == Direction::Output =>
            {
                return Ok(());
            }
            Packet::Event(Command::RecordStreamKilled(channel))
                if channel == open.channel && open.direction == Direction::Input =>
            {
                return Ok(());
            }
            Packet::Event(Command::PlaybackStreamMoved(moved))
                if moved.stream_index == open.channel && open.direction == Direction::Output =>
            {
                if !open.may_be_on(&moved.device_name)? {
                    return Ok(());
                }
            }
            Packet::Event(Command::RecordStreamMoved(moved))
                if moved.stream_index == open.channel && open.direction == Direction::Input =>
            {
                if !open.may_be_on(&moved.device_name)? {
                    return Ok(());
                }
            }
            Packet::Event(Command::SubscribeEvent(event))
                if event.event_type == SubscriptionEventType::Removed =>
            {
                let gone = match open.pinned.clone() {
                    Some(name) => !exists(&mut open.client, open.direction, &name)?,
                    None => active(&mut open.client, open.direction)?.is_empty(),
                };
                if gone {
                    return Ok(());
                }
            }
            _ => {}
        }
    }
    Ok(())
}

struct Stream {
    stop: Arc<AtomicBool>,
    closer: Closer,
    thread: Option<JoinHandle<()>>,
}

impl AudioStream for Stream {}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.closer.close();
        if let Some(thread) = self.thread.take()
            // A callback may drop its own stream.
            && thread.thread().id() != std::thread::current().id()
        {
            let _ = thread.join();
        }
    }
}

pub(super) fn open(
    server: &Path,
    id: &str,
    mut work: Work,
    lost: Lost,
) -> Result<Box<dyn AudioStream>, DeviceError> {
    let unavailable = DeviceError::Unavailable {
        input: matches!(work, Work::Capture(_)),
        default: id.is_empty(),
    };
    let failed = |e: Error| DeviceError::Backend(e.to_string());
    let (mut open, requested) = create(server, id, &work).map_err(|_| unavailable)?;
    open.client.listen().map_err(failed)?;
    let closer = open.client.closer().map_err(failed)?;
    let stop = Arc::new(AtomicBool::new(false));
    let stopping = stop.clone();
    let thread = std::thread::Builder::new()
        .name("aaacord-audio".into())
        .spawn(move || {
            // Every way out but being dropped is the device going away.
            let input = matches!(work, Work::Capture(_));
            let ran = run(&mut open, &mut work, requested, &stopping);
            if !stopping.load(Ordering::Acquire) {
                let os_error = match ran {
                    Err(Error::Io(error)) => error.raw_os_error(),
                    _ => None,
                };
                diag::record(diag::Event::AudioLost { input, os_error });
                lost();
            }
        })
        .map_err(|e| DeviceError::Backend(e.to_string()))?;
    Ok(Box::new(Stream {
        stop,
        closer,
        thread: Some(thread),
    }))
}
