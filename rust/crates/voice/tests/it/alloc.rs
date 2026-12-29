//! The steady state of a call allocates nothing on the Rust side, and how much CPU a
//! minute of two-way audio costs.

use crate::support::{Rig, random, tone};
use aaacord_voice::audio::{AudioEngine, AudioGate, AudioLink, MicMode, MicOutput, VoiceOptions};
use aaacord_voice::codec::{Encoder, OpusPacket, SAMPLES, STEREO, level};
use aaacord_voice::devices::fake::FakeDevices;
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
use std::sync::Arc;
use std::time::{Duration, Instant};

struct Counting;

thread_local! {
    static ALLOCATIONS: Cell<u64> = const { Cell::new(0) };
}

fn count() {
    let _ = ALLOCATIONS.try_with(|n| n.set(n.get() + 1));
}

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        count();
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        count();
        unsafe { System.realloc(ptr, layout, size) }
    }
}

#[global_allocator]
static ALLOCATOR: Counting = Counting;

/// A ready two-party call with fake devices and an open microphone.
struct Call {
    rig: Rig,
    devices: FakeDevices,
    link: AudioLink,
    _engine: AudioEngine,
    /// The peer's datagrams, sealed in advance so only our side is measured.
    incoming: Vec<Vec<u8>>,
    /// One second of tone in noise, so neither Opus nor RNNoise gets an easy signal.
    mic: Vec<i16>,
    speakers: Vec<i16>,
    packet: Vec<u8>,
}

impl Call {
    fn new(frames: usize, noise_reduction: i32) -> Self {
        let mut rig = Rig::new();
        rig.establish();
        let devices = FakeDevices::new();
        let mut engine = AudioEngine::new(Arc::new(devices.clone()));
        let mut gate = AudioGate::new(VoiceOptions {
            mode: MicMode::Open,
            noise_reduction,
            ..VoiceOptions::default()
        });
        gate.ready = true;
        gate.muted = false;
        engine.configure(gate).unwrap();
        let link = engine.link();

        let mut encoder = Encoder::new(2, 64_000).unwrap();
        let mut framer = aaacord_voice::processing::Framer::default();
        let mut incoming = Vec::with_capacity(frames);
        framer.push(&tone(50, 330.0), 100, |frame| {
            let mut packet = OpusPacket::default();
            packet.encode(&mut encoder, frame).unwrap();
            incoming.push(packet);
        });
        let incoming = (0..frames)
            .map(|i| rig.remote.packet(incoming[i % 50].as_slice()))
            .collect();
        Self {
            rig,
            devices,
            link,
            _engine: engine,
            incoming,
            mic: tone(50, 220.0)
                .into_iter()
                .map(|s| s / 2 + i16::from_le_bytes(random()) / 16)
                .collect(),
            speakers: vec![0; STEREO],
            packet: Vec::with_capacity(1600),
        }
    }

    /// 20 ms in both directions: capture, encode, encrypt and seal ours; open,
    /// decrypt, decode and mix theirs.
    fn frame(&mut self, index: usize) {
        let from = index % 50 * SAMPLES;
        self.devices.speak(&self.mic[from..from + SAMPLES]);
        while let Some(MicOutput::Frame(opus)) = self.link.next() {
            self.rig.out.clear();
            let sent = self
                .rig
                .session
                .speak(opus.as_slice(), &mut self.rig.out, &mut self.packet)
                .unwrap();
            assert!(sent);
        }
        self.rig.datagram(&self.incoming[index]).unwrap();
        let now = aaacord_voice::audio::monotonic_ms();
        self.rig.mixer.lock().unwrap().read(&mut self.speakers, now);
    }
}

#[test]
fn a_running_call_allocates_nothing_per_frame() {
    for noise_reduction in [0, 100] {
        let mut call = Call::new(300, noise_reduction);
        for index in 0..100 {
            call.frame(index);
        }
        assert!(level(&call.speakers) > 0);
        let before = ALLOCATIONS.with(Cell::get);
        for index in 100..300 {
            call.frame(index);
        }
        let allocations = ALLOCATIONS.with(Cell::get) - before;
        assert_eq!(allocations, 0, "noise reduction {noise_reduction}");
    }
}

/// `cargo test -p aaacord-voice --release -- --ignored --nocapture cpu`
#[test]
#[ignore = "a measurement, not a check"]
fn cpu_for_a_minute_of_two_way_audio() {
    const FRAMES: usize = 3_000;
    for noise_reduction in [0, 100] {
        let mut call = Call::new(FRAMES, noise_reduction);
        let started = Instant::now();
        for index in 0..FRAMES {
            call.frame(index);
        }
        let spent = started.elapsed();
        assert!(level(&call.speakers) > 0);
        println!(
            "noise reduction {noise_reduction}: 60 s of audio in {} ms, {:.2}% of one core",
            spent.as_millis(),
            spent.as_secs_f64() / Duration::from_secs(60).as_secs_f64() * 100.0
        );
    }
}
