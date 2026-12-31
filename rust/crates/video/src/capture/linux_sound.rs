//! The sound of every other application, from a PulseAudio or pipewire-pulse server.
//!
//! Call participants are played by this process, so what the outputs play is never
//! recorded: that would send them their own voices. Instead each application's playback
//! stream is recorded on its own and the recordings are mixed here. Our own streams are
//! left out, as are those that pass other streams on (loopbacks, filters), which would
//! carry ours. A recording that does not land exactly where it was asked to, such as on
//! a microphone, is thrown away.
//!
//! One thread waits on the server; it sleeps while nothing plays.

use super::Samples;
use crate::fail;
use crate::signal::Signal;
use aaacord_pulse::protocol::{
    self, ChannelMap, Command, Prop, Props, SampleFormat, SampleSpec, SubscriptionEventFacility,
    SubscriptionEventType, SubscriptionMask,
    stream::{BufferAttr, StreamFlags},
};
use aaacord_pulse::{Client, Closer, Error, Packet, is_own, prop, stream_props};
use aaacord_types::media::MediaError;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

const NO_SERVER: &str = "Stream sound needs PulseAudio or PipeWire.";
const UNAVAILABLE: &str = "Stream sound is unavailable on this sound server.";
const STOPPED: &str = "Stream sound stopped.";

/// Interleaved samples in a millisecond.
const MS: usize = 96;
/// 20 ms of stereo.
const FRAGMENT_BYTES: u32 = (20 * MS * 2) as u32;
/// A recording that has sent nothing for this long is not waited for.
const FLOWING: Duration = Duration::from_millis(100);
/// What it had left is then too old to play.
const STALE: Duration = Duration::from_millis(500);
/// The furthest one recording may run ahead of another, and what is kept of that.
const AHEAD: usize = 200 * MS;
const KEEP: usize = 100 * MS;
/// Mixed sound not yet read; more than a second means nobody is reading.
const UNREAD: usize = 1000 * MS;
/// How often one stream's recording is started again after the server ends it.
const ATTEMPTS: u32 = 5;

/// One recording's samples not yet mixed.
struct Lane {
    queue: VecDeque<i16>,
    heard: Instant,
    /// A packet need not end on a sample.
    odd: Option<u8>,
}

#[derive(Default)]
struct Mixer {
    lanes: HashMap<u32, Lane>,
}

impl Mixer {
    fn push(&mut self, channel: u32, bytes: &[u8], now: Instant) {
        let lane = self.lanes.entry(channel).or_insert_with(|| Lane {
            queue: VecDeque::new(),
            heard: now,
            odd: None,
        });
        lane.heard = now;
        for &byte in bytes {
            match lane.odd.take() {
                Some(low) => lane.queue.push_back(i16::from_le_bytes([low, byte])),
                None => lane.odd = Some(byte),
            }
        }
    }

    fn remove(&mut self, channel: u32) {
        self.lanes.remove(&channel);
    }

    /// Appends what every recording still sending has reached, adding with saturation.
    fn mix(&mut self, now: Instant, out: &mut Vec<i16>) {
        let mut slowest = None;
        let mut longest = 0;
        for lane in self.lanes.values_mut() {
            let quiet = now.saturating_duration_since(lane.heard);
            if quiet > STALE {
                lane.queue.clear();
            }
            let length = lane.queue.len();
            longest = longest.max(length);
            if quiet < FLOWING {
                slowest = Some(slowest.map_or(length, |s: usize| s.min(length)));
            }
        }
        let mut count = slowest.unwrap_or(longest);
        if longest > AHEAD {
            count = count.max(longest - KEEP);
        }
        // Whole frames.
        count &= !1;
        let mut sum = vec![0i32; count];
        for lane in self.lanes.values_mut() {
            let taken = count.min(lane.queue.len());
            for (into, sample) in sum.iter_mut().zip(lane.queue.drain(..taken)) {
                *into += i32::from(sample);
            }
        }
        out.extend(
            sum.into_iter()
                .map(|s| s.clamp(i32::from(i16::MIN), i32::from(i16::MAX)) as i16),
        );
    }
}

/// Whether a playback stream may be recorded. `client` is its owner's properties.
fn wanted(owner: Option<u32>, props: &Props, client: Option<&Props>, own_index: u32) -> bool {
    // A stream no application owns belongs to a module moving other streams' sound.
    let Some(owner) = owner else {
        return false;
    };
    let passes_on = |props: &Props| {
        props.get_bytes(c"node.link-group").is_some()
            || prop(props, Prop::MediaRole.to_c_str()) == Some("filter")
    };
    owner != own_index && !is_own(props) && !client.is_some_and(is_own) && !passes_on(props)
}

enum State {
    /// Asked to record; the request's number.
    Asked(u32),
    Recording(u32),
    /// Ours, a filter, or the server would not record it as asked.
    Left,
}

struct Tap {
    /// The output the stream played to when it was looked at.
    output: u32,
    state: State,
}

struct Recorder {
    client: Client,
    pipewire: bool,
    /// By the playback stream's index.
    taps: HashMap<u32, Tap>,
    attempts: HashMap<u32, u32>,
    /// Requests whose stream ended before the answer came.
    orphans: HashSet<u32>,
    mixer: Mixer,
}

/// A refused request is an answer; only a broken connection ends the capture.
fn optional<T>(result: Result<T, Error>) -> Result<Option<T>, Error> {
    match result {
        Ok(value) => Ok(Some(value)),
        Err(Error::Server(_)) => Ok(None),
        Err(error) => Err(error),
    }
}

impl Recorder {
    fn new(server: &Path) -> Result<Self, MediaError> {
        let broken = |_| fail(UNAVAILABLE);
        let mut client = Client::connect(server).map_err(|_| fail(NO_SERVER))?;
        let info: protocol::ServerInfo = client.request(&Command::GetServerInfo).map_err(broken)?;
        let name = info.server_name.unwrap_or_default();
        let name = name.to_string_lossy();
        let pipewire = name.contains("PipeWire");
        // Only these are known to record a single stream when asked to.
        if !pipewire && name != "pulseaudio" {
            return Err(fail(UNAVAILABLE));
        }
        client
            .ack(&Command::Subscribe(SubscriptionMask::SINK_INPUT))
            .map_err(broken)?;
        let mut recorder = Self {
            client,
            pipewire,
            taps: HashMap::new(),
            attempts: HashMap::new(),
            orphans: HashSet::new(),
            mixer: Mixer::default(),
        };
        let playing: protocol::SinkInputInfoList = recorder
            .client
            .request(&Command::GetSinkInputInfoList)
            .map_err(broken)?;
        for input in playing {
            recorder.look(input.index).map_err(broken)?;
        }
        Ok(recorder)
    }

    fn input(&mut self, index: u32) -> Result<Option<protocol::SinkInputInfo>, Error> {
        optional(self.client.request(&Command::GetSinkInputInfo(index)))
    }

    fn output(&mut self, index: u32) -> Result<Option<protocol::SinkInfo>, Error> {
        optional(
            self.client
                .request(&Command::GetSinkInfo(protocol::GetSinkInfo {
                    index: Some(index),
                    name: None,
                })),
        )
    }

    /// A playback stream is new or has changed.
    fn look(&mut self, index: u32) -> Result<(), Error> {
        // Recordings under way follow their stream; volume changes end here.
        if matches!(
            self.taps.get(&index),
            Some(Tap {
                state: State::Asked(_) | State::Recording(_),
                ..
            })
        ) {
            return Ok(());
        }
        let Some(input) = self.input(index)? else {
            return Ok(());
        };
        if self
            .taps
            .get(&index)
            .is_some_and(|tap| tap.output == input.sink_index)
        {
            return Ok(());
        }
        let client = match input.client_index {
            Some(client) => optional(
                self.client
                    .request::<protocol::ClientInfo>(&Command::GetClientInfo(client)),
            )?,
            None => None,
        };
        let state = if wanted(
            input.client_index,
            &input.props,
            client.as_ref().map(|c| &c.props),
            self.client.index(),
        ) {
            self.ask(index, input.sink_index)?
        } else {
            State::Left
        };
        self.taps.insert(
            index,
            Tap {
                output: input.sink_index,
                state,
            },
        );
        Ok(())
    }

    /// Asks for a recording of one stream without waiting: a server may take its time.
    fn ask(&mut self, input: u32, output: u32) -> Result<State, Error> {
        // PulseAudio wants the monitor of the stream's output named too. PipeWire goes
        // by the stream alone, and naming nothing else means nothing else to fall on.
        let monitor = if self.pipewire {
            None
        } else {
            match self.output(output)?.and_then(|o| o.monitor_source_index) {
                Some(monitor) => Some(monitor),
                None => return Ok(State::Left),
            }
        };
        let mut props = stream_props("Stream sound", None);
        // PipeWire's session manager must not move or redirect it.
        for key in [
            c"node.dont-reconnect",
            c"node.dont-fallback",
            c"node.dont-move",
        ] {
            props.set_bytes(key, b"true\0");
        }
        let seq = self
            .client
            .send(&Command::CreateRecordStream(protocol::RecordStreamParams {
                sample_spec: SampleSpec {
                    format: SampleFormat::S16Le,
                    channels: 2,
                    sample_rate: 48_000,
                },
                channel_map: ChannelMap::stereo(),
                source_index: monitor,
                direct_on_input_index: Some(input),
                buffer_attr: BufferAttr {
                    fragment_size: FRAGMENT_BYTES,
                    ..Default::default()
                },
                flags: StreamFlags {
                    no_move: true,
                    adjust_latency: true,
                    ..Default::default()
                },
                props,
                ..Default::default()
            }))?;
        Ok(State::Asked(seq))
    }

    fn delete(&mut self, channel: u32) -> Result<(), Error> {
        self.mixer.remove(channel);
        self.client.send(&Command::DeleteRecordStream(channel))?;
        Ok(())
    }

    /// The answer to a request to record. It must be of what the stream plays to and of
    /// the stream itself; anything else could be a microphone or our own output.
    fn answered(
        &mut self,
        seq: u32,
        answer: Result<Vec<u8>, protocol::PulseError>,
    ) -> Result<(), Error> {
        let orphan = self.orphans.remove(&seq);
        let index = self
            .taps
            .iter()
            .find(|(_, tap)| matches!(tap.state, State::Asked(asked) if asked == seq))
            .map(|(index, _)| *index);
        if !orphan && index.is_none() {
            return Ok(());
        }
        let reply = match answer {
            Ok(body) => Some(
                self.client
                    .parse::<protocol::CreateRecordStreamReply>(&body)?,
            ),
            Err(_) => None,
        };
        let Some(index) = index else {
            return match reply {
                Some(reply) => self.delete(reply.channel),
                None => Ok(()),
            };
        };
        let mut state = State::Left;
        if let Some(reply) = reply {
            // Still there, so the server had no cause to record something in its place.
            let monitor = match self.input(index)? {
                Some(input) => self
                    .output(input.sink_index)?
                    .and_then(|o| o.monitor_source_name),
                None => None,
            };
            if monitor.is_some() && reply.sink_name == monitor {
                state = State::Recording(reply.channel);
            } else {
                self.delete(reply.channel)?;
            }
        }
        let failed = matches!(state, State::Left);
        if let Some(tap) = self.taps.get_mut(&index) {
            tap.state = state;
        }
        if failed {
            self.again(index)?;
        }
        Ok(())
    }

    /// Looks at a stream again after its recording failed or the server ended it, which
    /// PulseAudio does when the stream moves to another output.
    fn again(&mut self, index: u32) -> Result<(), Error> {
        let attempts = self.attempts.entry(index).or_default();
        *attempts += 1;
        if *attempts > ATTEMPTS {
            return Ok(());
        }
        self.taps.remove(&index);
        self.look(index)
    }

    /// Forgets a playback stream, ending its recording.
    fn forget(&mut self, index: u32) -> Result<(), Error> {
        match self.taps.remove(&index).map(|tap| tap.state) {
            Some(State::Recording(channel)) => self.delete(channel),
            Some(State::Asked(seq)) => {
                self.orphans.insert(seq);
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn recorded_by(&self, channel: u32) -> Option<u32> {
        self.taps
            .iter()
            .find(|(_, tap)| matches!(tap.state, State::Recording(c) if c == channel))
            .map(|(index, _)| *index)
    }

    /// Handles one message, appending any sound it completes to `out`.
    fn step(&mut self, out: &mut Vec<i16>) -> Result<(), Error> {
        match self.client.next()? {
            Packet::Data(channel, bytes) => {
                if self.recorded_by(channel).is_some() {
                    let now = Instant::now();
                    self.mixer.push(channel, &bytes, now);
                    self.mixer.mix(now, out);
                }
            }
            Packet::Reply(seq, answer) => self.answered(seq, answer)?,
            Packet::Event(Command::SubscribeEvent(event))
                if event.event_facility == SubscriptionEventFacility::SinkInput =>
            {
                if let Some(index) = event.index {
                    if event.event_type == SubscriptionEventType::Removed {
                        self.attempts.remove(&index);
                        self.forget(index)?;
                    } else {
                        self.look(index)?;
                    }
                }
            }
            Packet::Event(Command::RecordStreamKilled(channel)) => {
                if let Some(index) = self.recorded_by(channel) {
                    self.mixer.remove(channel);
                    if let Some(tap) = self.taps.get_mut(&index) {
                        tap.state = State::Left;
                    }
                    self.again(index)?;
                }
            }
            Packet::Event(Command::RecordStreamMoved(moved)) => {
                if !moved.device_name.to_bytes().ends_with(b".monitor")
                    && let Some(index) = self.recorded_by(moved.stream_index)
                {
                    self.delete(moved.stream_index)?;
                    if let Some(tap) = self.taps.get_mut(&index) {
                        tap.state = State::Left;
                    }
                }
            }
            Packet::Event(_) => {}
        }
        Ok(())
    }
}

#[derive(Default)]
struct Mixed {
    samples: Vec<i16>,
    failed: bool,
}

struct Loopback {
    mixed: Arc<Mutex<Mixed>>,
    stop: Arc<AtomicBool>,
    closer: Closer,
    thread: Option<JoinHandle<()>>,
}

impl Samples for Loopback {
    fn read(&mut self, take: &mut dyn FnMut(&[i16])) -> Result<(), MediaError> {
        let (samples, failed) = {
            let mut mixed = self.mixed.lock().unwrap_or_else(PoisonError::into_inner);
            (std::mem::take(&mut mixed.samples), mixed.failed)
        };
        if !samples.is_empty() {
            take(&samples);
        }
        if failed {
            return Err(fail(STOPPED));
        }
        Ok(())
    }
}

impl Drop for Loopback {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        self.closer.close();
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Starts recording. `wake` is signalled when there is something to read.
pub(crate) fn open(wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError> {
    let server = aaacord_pulse::reachable().ok_or_else(|| fail(NO_SERVER))?;
    let mut recorder = Recorder::new(&server)?;
    recorder.client.listen().map_err(|_| fail(UNAVAILABLE))?;
    let closer = recorder.client.closer().map_err(|_| fail(UNAVAILABLE))?;
    let mixed = Arc::new(Mutex::new(Mixed::default()));
    let stop = Arc::new(AtomicBool::new(false));
    let (shared, stopping) = (mixed.clone(), stop.clone());
    let thread = std::thread::Builder::new()
        .name("aaacord stream sound".into())
        .spawn(move || {
            let mut out = Vec::new();
            while !stopping.load(Ordering::Acquire) {
                let stepped = recorder.step(&mut out);
                if stepped.is_ok() && out.is_empty() {
                    continue;
                }
                {
                    let mut mixed = shared.lock().unwrap_or_else(PoisonError::into_inner);
                    mixed.samples.append(&mut out);
                    let excess = mixed.samples.len().saturating_sub(UNREAD);
                    mixed.samples.drain(..excess);
                    mixed.failed = stepped.is_err();
                }
                wake.set();
                if stepped.is_err() {
                    break;
                }
            }
        })
        .map_err(|_| fail(UNAVAILABLE))?;
    Ok(Box::new(Loopback {
        mixed,
        stop,
        closer,
        thread: Some(thread),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::{Child, Command as Program, Stdio};
    use std::thread::sleep;

    fn bytes(value: i16, samples: usize) -> Vec<u8> {
        value.to_le_bytes().repeat(samples)
    }

    struct Helper(Child);

    impl Drop for Helper {
        fn drop(&mut self) {
            let _ = self.0.kill();
            let _ = self.0.wait();
        }
    }

    fn spawn(program: &str, args: &[&str]) -> Helper {
        let child = Program::new(program)
            .args(args)
            .stdout(Stdio::null())
            .spawn()
            .expect(program);
        Helper(child)
    }

    /// Another application playing a tone to `sink-a`.
    fn application(hz: u32) -> Helper {
        let pipeline = format!(
            "audiotestsrc is-live=true freq={hz} volume=0.3 ! \
             audio/x-raw,rate=48000,channels=2 ! pulsesink device=sink-a"
        );
        let mut args = vec!["-q"];
        args.extend(pipeline.split(' '));
        spawn("gst-launch-1.0", &args)
    }

    /// This process playing, as a call does, until dropped.
    struct OwnTone {
        closer: Closer,
        thread: Option<JoinHandle<()>>,
    }

    impl Drop for OwnTone {
        fn drop(&mut self) {
            self.closer.close();
            let _ = self.thread.take().unwrap().join();
        }
    }

    fn own_tone(server: &Path, hz: f64) -> OwnTone {
        let mut client = Client::connect(server).unwrap();
        let reply: protocol::CreatePlaybackStreamReply = client
            .request(&Command::CreatePlaybackStream(
                protocol::PlaybackStreamParams {
                    sample_spec: SampleSpec {
                        format: SampleFormat::S16Le,
                        channels: 2,
                        sample_rate: 48_000,
                    },
                    channel_map: ChannelMap::stereo(),
                    sink_name: Some(c"sink-a".into()),
                    buffer_attr: BufferAttr {
                        target_length: 7680,
                        ..Default::default()
                    },
                    props: stream_props("Voice call", Some("phone")),
                    ..Default::default()
                },
            ))
            .unwrap();
        client.listen().unwrap();
        let closer = client.closer().unwrap();
        let thread = std::thread::spawn(move || {
            let mut frame = 0u64;
            let mut send = |client: &mut Client, length: u32| {
                let audio: Vec<u8> = (0..length / 4)
                    .flat_map(|_| {
                        let angle = std::f64::consts::TAU * hz * frame as f64 / 48_000.0;
                        frame += 1;
                        let sample = ((angle.sin() * 8000.0) as i16).to_le_bytes();
                        [sample, sample].concat()
                    })
                    .collect();
                client.write(reply.channel, &audio)
            };
            let _ = send(&mut client, reply.requested_bytes);
            while let Ok(packet) = client.next() {
                if let Packet::Event(Command::Request(request)) = packet
                    && send(&mut client, request.length).is_err()
                {
                    break;
                }
            }
        });
        OwnTone {
            closer,
            thread: Some(thread),
        }
    }

    /// The left channel captured over `time`.
    fn collect(sound: &mut dyn Samples, wake: &Signal, time: Duration) -> Vec<i16> {
        // What is already waiting is from before.
        sound.read(&mut |_| {}).unwrap();
        let mut left = Vec::new();
        let end = Instant::now() + time;
        while let Some(rest) = end.checked_duration_since(Instant::now()) {
            wake.wait(Some(rest));
            sound
                .read(&mut |samples| left.extend(samples.iter().step_by(2)))
                .unwrap();
        }
        left
    }

    /// Everything an output plays, as another program hears it.
    fn output_of(sink: &str) -> Vec<i16> {
        let file = std::env::temp_dir().join(format!("houki-share-{}", std::process::id()));
        let pipeline = format!(
            "pulsesrc device={sink}.monitor num-buffers=60 ! \
             audio/x-raw,format=S16LE,rate=48000,channels=1 ! filesink location={}",
            file.display()
        );
        let mut args = vec!["-q"];
        args.extend(pipeline.split(' '));
        assert!(spawn("gst-launch-1.0", &args).0.wait().unwrap().success());
        let bytes = std::fs::read(&file).unwrap();
        let _ = std::fs::remove_file(file);
        bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|b| i16::from_le_bytes(*b))
            .collect()
    }

    /// Roughly the amplitude of `hz` in mono 48 kHz sound (Goertzel).
    fn level(samples: &[i16], hz: f64) -> f64 {
        let turn = 2.0 * (std::f64::consts::TAU * hz / 48_000.0).cos();
        let (mut one, mut two) = (0.0, 0.0);
        for &sample in samples {
            (one, two) = (f64::from(sample) + turn * one - two, one);
        }
        let power = one * one + two * two - turn * one * two;
        2.0 * power.max(0.0).sqrt() / samples.len().max(1) as f64
    }

    fn levels(what: &str, samples: &[i16], tones: &[f64]) -> Vec<f64> {
        let found: Vec<f64> = tones.iter().map(|&hz| level(samples, hz)).collect();
        let shown: Vec<String> = tones
            .iter()
            .zip(&found)
            .map(|(hz, found)| format!("{hz} Hz: {found:.0}"))
            .collect();
        println!("{what}: {} samples, {}", samples.len(), shown.join(", "));
        found
    }

    /// Needs the private server of `voice/tests/it/pulse.rs`, `gst-launch-1.0` and
    /// `pw-loopback`.
    #[test]
    #[ignore = "needs a private PipeWire server"]
    fn only_other_applications_are_heard() {
        if std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref() != Ok("1")
            || std::env::var_os("PULSE_SERVER").is_none()
        {
            return;
        }
        let server = aaacord_pulse::reachable().expect("a server");
        let wake = Arc::new(Signal::new().unwrap());
        let tones = [440.0, 700.0, 1000.0, 660.0];

        let _own = own_tone(&server, 1000.0);
        // The default microphone, which must never be recorded.
        let _microphone = spawn(
            "gst-launch-1.0",
            &[
                "-q",
                "audiotestsrc",
                "is-live=true",
                "freq=660",
                "!",
                "audio/x-raw,rate=48000,channels=1",
                "!",
                "pipewiresink",
                "mode=provide",
                "stream-properties=p,media.class=Audio/Source,node.name=mic-share",
            ],
        );
        let first = application(440);
        // Passes everything sink-a plays, our own tone included, on to sink-b.
        let _loopback = spawn(
            "pw-loopback",
            &[
                "--capture-props={ node.target=sink-a stream.capture.sink=true }",
                "--playback-props={ node.target=sink-b }",
            ],
        );
        sleep(Duration::from_secs(1));
        spawn(
            "pw-metadata",
            &[
                "0",
                "default.configured.audio.source",
                "{ \"name\": \"mic-share\" }",
            ],
        )
        .0
        .wait()
        .unwrap();
        // Our tone does play, and the loopback does carry it on.
        for sink in ["sink-a", "sink-b"] {
            let end = Instant::now() + Duration::from_secs(30);
            while levels(sink, &output_of(sink), &tones)[2] < 1000.0 {
                assert!(Instant::now() < end, "our own sound on {sink}");
            }
        }

        // Already playing when the capture starts.
        let mut sound = open(wake.clone()).unwrap();
        // Listens a second at a time until the applications asked for are heard. Our own
        // sound and the microphone may never be.
        let mut hear = |what: &str, first: bool, second: bool| {
            let end = Instant::now() + Duration::from_secs(30);
            loop {
                let heard = collect(sound.as_mut(), &wake, Duration::from_secs(1));
                let found = levels(what, &heard, &tones);
                assert!(found[2] < 100.0, "our own sound");
                assert!(found[3] < 100.0, "the microphone");
                let there = |level: f64, wanted: bool| (level > 1000.0) == wanted;
                if there(found[0], first) && there(found[1], second) {
                    return heard.len();
                }
                assert!(Instant::now() < end, "{what}");
            }
        };

        hear("one application", true, false);
        let samples = hear("one application, settled", true, false);
        assert!((40_000..56_000).contains(&samples), "without gaps");
        let second = application(700);
        hear("two applications", true, true);
        drop(first);
        hear("the first gone", false, true);
        drop(second);
        hear("nothing else playing", false, false);
        let _third = application(440);
        hear("one starting after silence", true, false);
    }

    #[test]
    fn recordings_are_added_with_saturation_once_all_that_flow_have_arrived() {
        let mut mixer = Mixer::default();
        let now = Instant::now();
        let mut out = Vec::new();
        mixer.push(1, &bytes(20_000, 4), now);
        mixer.push(2, &bytes(20_000, 2), now);
        mixer.mix(now, &mut out);
        assert_eq!(out, [i16::MAX; 2], "as far as the slower one has got");
        mixer.push(2, &bytes(-100, 2), now);
        out.clear();
        mixer.mix(now, &mut out);
        assert_eq!(out, [19_900; 2]);
    }

    #[test]
    fn a_recording_that_stops_sending_is_not_waited_for() {
        let mut mixer = Mixer::default();
        let now = Instant::now();
        let mut out = Vec::new();
        mixer.push(1, &bytes(1, 2), now);
        mixer.mix(now, &mut out);
        mixer.push(2, &bytes(5, 4), now);
        out.clear();
        mixer.mix(now, &mut out);
        assert!(out.is_empty(), "the first is still flowing");
        let later = now + FLOWING * 2;
        mixer.push(2, &bytes(5, 2), later);
        mixer.mix(later, &mut out);
        assert_eq!(out, [5; 6]);
    }

    #[test]
    fn samples_split_between_packets_are_joined() {
        let mut mixer = Mixer::default();
        let now = Instant::now();
        let mut out = Vec::new();
        let sound = bytes(0x1234, 2);
        mixer.push(1, &sound[..3], now);
        mixer.push(1, &sound[3..], now);
        mixer.mix(now, &mut out);
        assert_eq!(out, [0x1234; 2]);
    }

    #[test]
    fn our_own_streams_and_those_passing_others_on_are_left_out() {
        let none = Props::new();
        assert!(wanted(Some(7), &none, None, 1));
        assert!(!wanted(None, &none, None, 1), "a module's");
        assert!(!wanted(Some(1), &none, None, 1), "this connection's");
        let own = stream_props("x", None);
        assert!(!wanted(Some(7), &own, None, 1));
        assert!(!wanted(Some(7), &none, Some(&own), 1), "by its owner");
        let mut loopback = Props::new();
        loopback.set_bytes(c"node.link-group", b"loopback-1\0");
        assert!(!wanted(Some(7), &loopback, None, 1));
        let mut filter = Props::new();
        filter.set(Prop::MediaRole, c"filter");
        assert!(!wanted(Some(7), &filter, None, 1));
    }
}
