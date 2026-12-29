//! Sound of one media file on an [`AudioDevices`] output, shaped like a video player's
//! sound sink: it takes 48 kHz stereo, reports the frames really played and is the clock.
//!
//! The device is open only while something is to be heard: playing and not silent. While
//! it is closed for silence (muted) or gone, the queue drains with time instead, so the
//! picture keeps moving. A device that fails or disappears ends the sound with an error
//! from [`MediaOutput::write`].
//!
//! Devices are opened only from [`MediaOutput::write`] and [`MediaOutput::set_playing`],
//! which belong to the player's thread; [`OutputHandle::set_silent`] only closes.

use crate::audio::lock;
use crate::devices::{AudioDevices, AudioStream, DeviceError};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::{Duration, Instant};

const RATE: u128 = 48_000;
/// Interleaved samples held at most: one second.
const CAPACITY: usize = 96_000;

/// Monotonic time, so tests can move it by hand.
pub type Clock = Arc<dyn Fn() -> Duration + Send + Sync>;

#[derive(Default)]
struct Queue {
    samples: VecDeque<i16>,
    /// Stereo frames taken off the queue since the last reset.
    played: u64,
    playing: bool,
    silent: bool,
    /// A device is pulling; otherwise time drains the queue.
    device: bool,
    /// Where draining by time has got to.
    since: Option<Duration>,
}

impl Queue {
    /// Drops what time has played since the last call, while no device does.
    fn settle(&mut self, now: Duration, lost: bool) {
        if !self.playing || (self.device && !lost) {
            self.since = None;
            return;
        }
        let Some(since) = self.since.replace(now) else {
            return;
        };
        let due = (now.saturating_sub(since).as_nanos() * RATE / 1_000_000_000) as usize;
        let taken = due.min(self.samples.len() / 2);
        self.samples.drain(..taken * 2);
        self.played += taken as u64;
        if taken == due {
            // The part of a frame left over is not lost.
            let used = Duration::from_nanos((due as u128 * 1_000_000_000 / RATE) as u64);
            self.since = Some(since + used);
        }
    }
}

struct Shared {
    devices: Arc<dyn AudioDevices>,
    device: String,
    /// The render callback holds only this, never the stream, so nothing is circular.
    queue: Arc<Mutex<Queue>>,
    stream: Mutex<Option<Box<dyn AudioStream>>>,
    lost: Arc<AtomicBool>,
    closed: AtomicBool,
    failure: Mutex<Option<DeviceError>>,
    clock: Clock,
}

impl Shared {
    fn settle(&self, queue: &mut Queue) {
        queue.settle((self.clock)(), self.lost.load(Ordering::Acquire));
    }

    /// Opens or closes the device to match the state. `may_open` is false on threads
    /// that must not wait for a device.
    fn sync(&self, may_open: bool) {
        let mut stream = lock(&self.stream);
        let wanted = {
            let queue = lock(&self.queue);
            queue.playing && !queue.silent
        } && !self.closed.load(Ordering::Acquire)
            && !self.lost.load(Ordering::Acquire)
            && lock(&self.failure).is_none();
        if !wanted {
            // Dropped with the queue unlocked: the callback may be waiting for it.
            drop(stream.take());
            let mut queue = lock(&self.queue);
            self.settle(&mut queue);
            queue.device = false;
            self.settle(&mut queue);
        } else if stream.is_none() && may_open {
            {
                let mut queue = lock(&self.queue);
                self.settle(&mut queue);
                queue.device = true;
                queue.since = None;
            }
            let queue = self.queue.clone();
            let lost = self.lost.clone();
            let opened = self.devices.play(
                &self.device,
                Box::new(move |out| {
                    let mut queue = lock(&queue);
                    let count = out.len().min(queue.samples.len()) & !1;
                    for (into, sample) in out.iter_mut().zip(queue.samples.drain(..count)) {
                        *into = sample;
                    }
                    out[count..].fill(0);
                    queue.played += count as u64 / 2;
                }),
                Box::new(move || lost.store(true, Ordering::Release)),
            );
            match opened {
                Ok(opened) => *stream = Some(opened),
                Err(error) => {
                    *lock(&self.failure) = Some(error);
                    let mut queue = lock(&self.queue);
                    queue.device = false;
                    self.settle(&mut queue);
                }
            }
        }
    }
}

/// The sink. Dropping it closes the device.
pub struct MediaOutput(Arc<Shared>);

/// Mutes and watches a [`MediaOutput`] from another thread.
#[derive(Clone)]
pub struct OutputHandle(Weak<Shared>);

impl MediaOutput {
    /// `device` is an endpoint id, empty for the system default. Nothing is opened yet.
    pub fn new(devices: Arc<dyn AudioDevices>, device: impl Into<String>) -> Self {
        static START: std::sync::OnceLock<Instant> = std::sync::OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        Self::with_clock(devices, device, Arc::new(move || start.elapsed()))
    }

    pub fn with_clock(
        devices: Arc<dyn AudioDevices>,
        device: impl Into<String>,
        clock: Clock,
    ) -> Self {
        Self(Arc::new(Shared {
            devices,
            device: device.into(),
            queue: Arc::default(),
            stream: Mutex::new(None),
            lost: Arc::default(),
            closed: AtomicBool::new(false),
            failure: Mutex::new(None),
            clock,
        }))
    }

    pub fn handle(&self) -> OutputHandle {
        OutputHandle(Arc::downgrade(&self.0))
    }

    fn check(&self) -> Result<(), DeviceError> {
        if self.0.lost.load(Ordering::Acquire) {
            return Err(DeviceError::Lost);
        }
        match lock(&self.0.failure).clone() {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    /// Takes interleaved stereo and returns how many samples (even) were accepted, 0
    /// when full. After an error nothing more is taken and the device is closed.
    pub fn write(&mut self, samples: &[i16]) -> Result<usize, DeviceError> {
        self.0.sync(true);
        if let Err(error) = self.check() {
            self.0.sync(false);
            return Err(error);
        }
        let mut queue = lock(&self.0.queue);
        self.0.settle(&mut queue);
        let room = CAPACITY.saturating_sub(queue.samples.len());
        let count = samples.len().min(room) & !1;
        queue.samples.extend(&samples[..count]);
        Ok(count)
    }

    /// Stereo frames played since the last reset. Silence from an empty queue is not
    /// counted.
    pub fn played(&self) -> u64 {
        let mut queue = lock(&self.0.queue);
        self.0.settle(&mut queue);
        queue.played
    }

    /// Starts or holds. Holding closes the device and keeps what is queued.
    pub fn set_playing(&mut self, playing: bool) {
        {
            let mut queue = lock(&self.0.queue);
            self.0.settle(&mut queue);
            queue.playing = playing;
            self.0.settle(&mut queue);
        }
        self.0.sync(true);
    }

    /// Discards what is queued and counts from zero again.
    pub fn reset(&mut self) {
        let mut queue = lock(&self.0.queue);
        queue.samples.clear();
        queue.played = 0;
        queue.since = None;
        self.0.settle(&mut queue);
    }
}

impl Drop for MediaOutput {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Release);
        self.0.sync(false);
    }
}

impl OutputHandle {
    /// Silent closes the device at once; the queue then drains with time. Heard again,
    /// the player's thread reopens it on its next write.
    pub fn set_silent(&self, silent: bool) {
        let Some(shared) = self.0.upgrade() else {
            return;
        };
        {
            let mut queue = lock(&shared.queue);
            shared.settle(&mut queue);
            queue.silent = silent;
        }
        if silent {
            shared.sync(false);
        }
    }

    /// Why sound ended, if a device did it.
    pub fn failed(&self) -> bool {
        self.0.upgrade().is_some_and(|shared| {
            shared.lost.load(Ordering::Acquire) || lock(&shared.failure).is_some()
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::devices::fake::FakeDevices;
    use std::sync::atomic::AtomicU64;

    struct Rig {
        devices: FakeDevices,
        now: Arc<AtomicU64>,
        output: MediaOutput,
    }

    fn rig(device: &str) -> Rig {
        let devices = FakeDevices::new();
        let now = Arc::new(AtomicU64::new(0));
        let clock = now.clone();
        let output = MediaOutput::with_clock(
            Arc::new(devices.clone()),
            device,
            Arc::new(move || Duration::from_millis(clock.load(Ordering::Relaxed))),
        );
        Rig {
            devices,
            now,
            output,
        }
    }

    impl Rig {
        fn wait(&self, millis: u64) {
            self.now.fetch_add(millis, Ordering::Relaxed);
        }

        fn hear(&self, samples: usize) -> Vec<i16> {
            let mut out = vec![7; samples];
            self.devices.listen(&mut out);
            out
        }
    }

    #[test]
    fn the_device_is_open_only_while_playing_with_sound() {
        let mut rig = rig("fake-speakers");
        assert_eq!(rig.devices.output(), None, "building opens nothing");
        rig.output.write(&[1; 100]).unwrap();
        assert_eq!(rig.devices.output(), None, "held");
        rig.output.set_playing(true);
        assert_eq!(rig.devices.output().as_deref(), Some("fake-speakers"));
        rig.output.set_playing(false);
        assert_eq!(rig.devices.output(), None, "paused");
        rig.output.set_playing(true);
        let handle = rig.output.handle();
        handle.set_silent(true);
        assert_eq!(rig.devices.output(), None, "muted");
        rig.output.write(&[1; 10]).unwrap();
        assert_eq!(
            rig.devices.output(),
            None,
            "writing while muted opens nothing"
        );
        handle.set_silent(false);
        assert_eq!(
            rig.devices.output(),
            None,
            "unmuting does not open by itself"
        );
        rig.output.write(&[]).unwrap();
        assert!(rig.devices.output().is_some(), "the next write does");
        drop(rig.output);
        assert_eq!(rig.devices.output(), None, "dropped");
        handle.set_silent(true);
    }

    #[test]
    fn only_frames_really_played_are_counted_and_held_sound_is_kept() {
        let mut rig = rig("");
        rig.output.set_playing(true);
        assert_eq!(rig.output.write(&[5; 8]).unwrap(), 8);
        assert_eq!(rig.output.write(&[6; 3]).unwrap(), 2, "whole frames only");
        assert_eq!(rig.output.played(), 0);
        assert_eq!(rig.hear(4), [5; 4]);
        assert_eq!(rig.output.played(), 2);
        rig.wait(1000);
        assert_eq!(rig.output.played(), 2, "the device is the clock, not time");
        assert_eq!(rig.hear(10), [5, 5, 5, 5, 6, 6, 0, 0, 0, 0]);
        assert_eq!(rig.output.played(), 5, "silence is not counted");
        rig.output.write(&[9; 6]).unwrap();
        rig.output.set_playing(false);
        rig.wait(1000);
        assert_eq!(rig.output.played(), 5);
        rig.output.set_playing(true);
        assert_eq!(rig.hear(2), [9; 2], "nothing was discarded");
        rig.output.reset();
        assert_eq!(rig.output.played(), 0);
        assert_eq!(rig.hear(4), [0; 4]);
    }

    #[test]
    fn a_muted_sink_drains_by_time_so_the_picture_keeps_moving() {
        let mut rig = rig("");
        rig.output.handle().set_silent(true);
        rig.output.set_playing(true);
        rig.output.write(&[1; 96_000]).unwrap();
        assert_eq!(rig.output.write(&[1; 4]).unwrap(), 0, "one second at most");
        rig.wait(10);
        assert_eq!(rig.output.played(), 480);
        rig.wait(500);
        assert_eq!(rig.output.played(), 24_480);
        rig.output.set_playing(false);
        rig.wait(500);
        assert_eq!(rig.output.played(), 24_480, "held");
        rig.output.set_playing(true);
        rig.wait(5000);
        assert_eq!(
            rig.output.played(),
            48_000,
            "no further than what was queued"
        );
        assert_eq!(rig.devices.output(), None);
    }

    #[test]
    fn a_missing_device_ends_sound_with_an_error_and_time_goes_on() {
        let mut rig = rig("gone");
        rig.devices.unplug("gone");
        rig.output.set_playing(true);
        assert!(rig.output.handle().failed());
        assert!(matches!(
            rig.output.write(&[1; 4]),
            Err(DeviceError::Unavailable { input: false, .. })
        ));
    }

    #[test]
    fn a_disconnected_device_is_closed_and_does_not_freeze_the_clock() {
        let mut rig = rig("");
        rig.output.set_playing(true);
        rig.output.write(&[1; 9600]).unwrap();
        rig.devices.disconnect();
        rig.output.played();
        rig.wait(20);
        assert_eq!(rig.output.played(), 960, "time takes over until the write");
        assert_eq!(rig.output.write(&[1; 4]), Err(DeviceError::Lost));
        assert_eq!(rig.devices.output(), None);
    }
}
