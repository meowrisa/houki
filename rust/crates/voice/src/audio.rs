//! The live audio path: settings, the mute/deafen gate, the capture pipeline and the
//! devices of one call.
//!
//! [`AudioEngine::configure`] applies a gate synchronously. Every change that touches
//! hardware bumps a generation, so speech already queued can never leak past a mute,
//! a leave or a released talk key.

use crate::codec::{Encoder, Mixer, OpusError, OpusPacket, level};
use crate::devices::{AudioDevices, AudioStream, DeviceError};
use crate::processing::{Framer, SpeechProcessor, VoiceActivity};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;
use tokio::sync::Notify;

/// Encoded frames waiting for the network. Older ones are dropped.
const QUEUE: usize = 5;

/// Milliseconds on the process monotonic clock, used to age jitter buffers.
pub fn monotonic_ms() -> u64 {
    static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
    // Offset by one so a timestamp is never confused with "never".
    START.get_or_init(Instant::now).elapsed().as_millis() as u64 + 1
}

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The stored preferences are the only definition; see `aaacord_state::settings`.
pub use aaacord_state::settings::{MicMode, VoiceOptions};

/// Everything that decides whether the microphone and speakers may be open.
#[derive(Clone, Debug, PartialEq)]
pub struct AudioGate {
    pub options: VoiceOptions,
    pub ready: bool,
    pub muted: bool,
    pub deafened: bool,
    pub holding: bool,
    pub server_muted: bool,
    pub server_deafened: bool,
}

impl Default for AudioGate {
    fn default() -> Self {
        Self::new(VoiceOptions::default())
    }
}

impl AudioGate {
    /// Not ready and muted.
    pub fn new(options: VoiceOptions) -> Self {
        Self {
            options,
            ready: false,
            muted: true,
            deafened: false,
            holding: false,
            server_muted: false,
            server_deafened: false,
        }
    }

    pub fn listen(&self) -> bool {
        self.ready && !self.deafened && !self.server_deafened
    }

    /// The `self_mute` value to publish.
    pub fn wire_muted(&self) -> bool {
        !self.listen() || self.muted || self.server_muted
    }

    /// The microphone may be open.
    pub fn speak(&self) -> bool {
        !self.wire_muted() && (self.options.mode != MicMode::PushToTalk || self.holding)
    }

    /// Keeps the selected join state through initial setup. Losing a ready session or
    /// speech permission always requires an explicit unmute.
    pub fn connection(
        &self,
        ready: bool,
        resuming: bool,
        server_muted: bool,
        server_deafened: bool,
    ) -> Self {
        let muted =
            self.muted || (self.ready && !ready) || resuming || server_muted || server_deafened;
        Self {
            options: self.options.clone(),
            ready,
            muted,
            deafened: self.deafened,
            holding: self.holding && !muted && ready,
            server_muted,
            server_deafened,
        }
    }

    /// Equal apart from the sliders that apply without reopening a device.
    fn same_hardware(&self, other: &Self) -> bool {
        let mut live = self.clone();
        live.options.gain = other.options.gain;
        live.options.threshold = other.options.threshold;
        live.options.volume = other.options.volume;
        live.options.release_ms = other.options.release_ms;
        live.options.bitrate_kbps = other.options.bitrate_kbps;
        live == *other
    }
}

struct Outbound {
    generation: u64,
    /// `None`: voice activity closed, end the talk spurt.
    packet: Option<OpusPacket>,
}

#[derive(Default)]
struct Shared {
    generation: AtomicU64,
    ready: AtomicBool,
    speak: AtomicBool,
    failed: AtomicBool,
    gain: AtomicI32,
    threshold: AtomicI32,
    release_ms: AtomicI32,
    bitrate_kbps: AtomicI32,
    level: AtomicU32,
    queue: Mutex<VecDeque<Outbound>>,
    changed: Notify,
}

impl Shared {
    fn current(&self, generation: u64) -> bool {
        self.generation.load(Ordering::Acquire) == generation
    }

    fn queue(&self, generation: u64, packet: Option<OpusPacket>) {
        {
            let mut queue = lock(&self.queue);
            if !self.current(generation) {
                return;
            }
            if queue.len() >= QUEUE {
                queue.pop_front();
            }
            queue.push_back(Outbound { generation, packet });
        }
        self.changed.notify_one();
    }

    fn fail(&self) {
        self.failed.store(true, Ordering::Release);
        self.changed.notify_one();
    }
}

/// One open microphone: framing, denoising, gating and encoding on the capture thread.
struct MicPipeline {
    shared: Arc<Shared>,
    generation: u64,
    framer: Framer,
    processor: Option<SpeechProcessor>,
    encoder: Encoder,
    activity: Option<VoiceActivity>,
    quiet: bool,
}

impl MicPipeline {
    fn new(
        shared: Arc<Shared>,
        options: &VoiceOptions,
        generation: u64,
    ) -> Result<Self, OpusError> {
        Ok(Self {
            shared,
            generation,
            framer: Framer::default(),
            processor: (options.noise_reduction > 0)
                .then(|| SpeechProcessor::new(options.noise_reduction)),
            encoder: Encoder::new(2, options.bitrate_kbps * 1000)?,
            activity: (options.mode == MicMode::VoiceActivity).then(VoiceActivity::default),
            quiet: true,
        })
    }

    fn feed(&mut self, mono: &[i16]) {
        let Self {
            shared,
            generation,
            framer,
            processor,
            encoder,
            activity,
            quiet,
        } = self;
        if !shared.current(*generation) {
            return;
        }
        framer.push(mono, shared.gain.load(Ordering::Relaxed), |frame| {
            if !shared.current(*generation) {
                return;
            }
            if let Some(processor) = processor {
                processor.process(frame);
            }
            let peak = level(frame);
            shared.level.store(peak, Ordering::Relaxed);
            if let Some(activity) = activity
                && !activity.pass(
                    peak,
                    shared.threshold.load(Ordering::Relaxed),
                    shared.release_ms.load(Ordering::Relaxed),
                )
            {
                if !*quiet {
                    *quiet = true;
                    shared.queue(*generation, None);
                }
                return;
            }
            let bitrate = shared.bitrate_kbps.load(Ordering::Relaxed) * 1000;
            let mut packet = OpusPacket::default();
            if encoder.set_bitrate(bitrate).is_ok() && packet.encode(encoder, frame).is_ok() {
                *quiet = false;
                shared.queue(*generation, Some(packet));
            }
        });
    }
}

/// What the transport reads from the engine. Cheap to clone.
#[derive(Clone)]
pub struct AudioLink {
    shared: Arc<Shared>,
    mixer: Arc<Mutex<Mixer>>,
}

/// One item from the microphone.
// Boxing the packet would allocate once per frame.
#[allow(clippy::large_enum_variant)]
pub enum MicOutput {
    Frame(OpusPacket),
    /// The talk spurt ended.
    Quiet,
}

impl AudioLink {
    /// The playback mixer received audio is pushed into.
    pub fn mixer(&self) -> &Arc<Mutex<Mixer>> {
        &self.mixer
    }

    /// Resolves after a frame is queued, the gate changes or a device fails.
    pub async fn changed(&self) {
        self.shared.changed.notified().await;
    }

    /// The next frame that is still allowed to be sent.
    pub fn next(&self) -> Option<MicOutput> {
        loop {
            let item = lock(&self.shared.queue).pop_front()?;
            if !self.shared.current(item.generation) {
                continue;
            }
            return Some(item.packet.map_or(MicOutput::Quiet, MicOutput::Frame));
        }
    }

    pub fn can_speak(&self) -> bool {
        self.shared.speak.load(Ordering::Acquire)
    }

    pub fn ready(&self) -> bool {
        self.shared.ready.load(Ordering::Acquire)
    }

    pub fn device_failed(&self) -> bool {
        self.shared.failed.load(Ordering::Acquire)
    }

    /// Local rehearsal: plays queued microphone frames back through the mixer.
    pub fn echo(&self, sequence: &mut u16) {
        while let Some(item) = self.next() {
            if let MicOutput::Frame(packet) = item {
                *sequence = sequence.wrapping_add(1);
                lock(&self.mixer).push("local", *sequence, packet.as_slice(), monotonic_ms());
            }
        }
    }
}

struct Playback {
    device: String,
    _stream: Box<dyn AudioStream>,
}

/// Owns the devices of one call. Only this starts or stops hardware.
pub struct AudioEngine {
    devices: Arc<dyn AudioDevices>,
    shared: Arc<Shared>,
    mixer: Arc<Mutex<Mixer>>,
    gate: AudioGate,
    capture: Option<Box<dyn AudioStream>>,
    playback: Option<Playback>,
}

impl AudioEngine {
    pub fn new(devices: Arc<dyn AudioDevices>) -> Self {
        Self {
            devices,
            shared: Arc::new(Shared {
                queue: Mutex::new(VecDeque::with_capacity(QUEUE)),
                ..Shared::default()
            }),
            mixer: Arc::new(Mutex::new(Mixer::new())),
            gate: AudioGate::default(),
            capture: None,
            playback: None,
        }
    }

    pub fn link(&self) -> AudioLink {
        AudioLink {
            shared: self.shared.clone(),
            mixer: self.mixer.clone(),
        }
    }

    pub fn mixer(&self) -> &Arc<Mutex<Mixer>> {
        &self.mixer
    }

    pub fn gate(&self) -> &AudioGate {
        &self.gate
    }

    /// Microphone peak of the last frame, 0 to 100.
    pub fn level(&self) -> u32 {
        self.shared.level.load(Ordering::Relaxed)
    }

    /// Applies a gate, opening and closing devices before returning. A device that
    /// cannot open is an error and the caller should end the call.
    pub fn configure(&mut self, next: AudioGate) -> Result<(), DeviceError> {
        if self.shared.failed.load(Ordering::Acquire) {
            self.close();
            return Err(DeviceError::Lost);
        }
        let options = &next.options;
        let relaxed = Ordering::Relaxed;
        self.shared.gain.store(options.gain, relaxed);
        self.shared.threshold.store(options.threshold, relaxed);
        self.shared.release_ms.store(options.release_ms, relaxed);
        self.shared
            .bitrate_kbps
            .store(options.bitrate_kbps, relaxed);
        lock(&self.mixer).set_output_volume(options.volume);
        if next.same_hardware(&self.gate) {
            self.gate = next;
            return Ok(());
        }
        let generation = self.invalidate(next.ready, next.speak());
        self.capture = None;
        lock(&self.mixer).pause(!next.listen());
        if !next.listen()
            || self
                .playback
                .as_ref()
                .is_some_and(|p| p.device != next.options.output)
        {
            self.playback = None;
        }
        self.gate = next;
        let result = self.open(generation);
        if result.is_err() {
            self.close();
        }
        self.shared.changed.notify_one();
        result
    }

    fn open(&mut self, generation: u64) -> Result<(), DeviceError> {
        if self.gate.listen() && self.playback.is_none() {
            let mixer = self.mixer.clone();
            let lost = self.shared.clone();
            let stream = self.devices.play_call(
                &self.gate.options.output,
                Box::new(move |out| lock(&mixer).read(out, monotonic_ms())),
                Box::new(move || lost.fail()),
            )?;
            self.playback = Some(Playback {
                device: self.gate.options.output.clone(),
                _stream: stream,
            });
        }
        if self.gate.speak() {
            let mut pipeline =
                MicPipeline::new(self.shared.clone(), &self.gate.options, generation)
                    .map_err(|e| DeviceError::Backend(e.to_string()))?;
            let lost = self.shared.clone();
            self.capture = Some(self.devices.capture(
                &self.gate.options.input,
                Box::new(move |mono| pipeline.feed(mono)),
                Box::new(move || lost.fail()),
            )?);
        }
        Ok(())
    }

    fn invalidate(&self, ready: bool, speak: bool) -> u64 {
        let mut queue = lock(&self.shared.queue);
        let generation = self.shared.generation.fetch_add(1, Ordering::AcqRel) + 1;
        queue.clear();
        self.shared.ready.store(ready, Ordering::Release);
        self.shared.speak.store(speak, Ordering::Release);
        if !speak {
            self.shared.level.store(0, Ordering::Relaxed);
        }
        generation
    }

    /// Stops all hardware and forgets the gate.
    pub fn close(&mut self) {
        self.invalidate(false, false);
        self.capture = None;
        self.playback = None;
        lock(&self.mixer).pause(true);
        self.gate = AudioGate::default();
        self.shared.changed.notify_one();
    }
}

impl Drop for AudioEngine {
    fn drop(&mut self) {
        self.close();
    }
}
