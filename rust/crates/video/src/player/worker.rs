//! The player thread: decode, keep the sound fed, show each frame when the clock reaches
//! it. It waits without a deadline whenever it is paused, hidden, ended or failed.

use super::reader::{Frame, Reader};
use super::{MediaSource, Shared, SoundOutput, State};
use crate::com::Apartment;
use aaacord_types::media::MediaError;
use std::sync::Arc;
use std::time::{Duration, Instant};

const RATE: u64 = 48_000;
/// How far ahead of what has been heard the sink is filled.
const AHEAD: u64 = RATE / 4;
/// The longest sleep while sound is feeding the sink.
const FEED: Duration = Duration::from_millis(15);
/// Frames passed over in one go when decoding has fallen behind.
const CATCH_UP: usize = 8;

fn frames_to_time(frames: u64) -> Duration {
    Duration::from_nanos(frames.saturating_mul(1_000_000_000) / RATE)
}

fn time_to_frames(time: Duration) -> u64 {
    u64::try_from(time.as_nanos() * u128::from(RATE) / 1_000_000_000).unwrap_or(u64::MAX)
}

/// The sink's view of the current stretch of playback, since the last reset.
struct Sound {
    output: Box<dyn SoundOutput>,
    playing: bool,
    /// Decoded samples not yet taken by the sink.
    pending: Vec<i16>,
    sent: usize,
    /// Stereo frames accepted by the sink.
    written: u64,
    finished: bool,
    heard: u64,
    moved: Instant,
}

impl Sound {
    fn set_playing(&mut self, playing: bool) {
        if self.playing != playing {
            self.playing = playing;
            self.moved = Instant::now();
            self.output.set_playing(playing);
        }
    }

    fn reset(&mut self) {
        self.output.reset();
        self.pending.clear();
        self.sent = 0;
        self.written = 0;
        self.finished = false;
        self.heard = 0;
        self.moved = Instant::now();
    }
}

/// Position is the sink's while it has sound to play, else the wall clock's.
struct Clock {
    base: Duration,
    /// Set while the wall clock is running.
    since: Option<Instant>,
    by_sound: bool,
}

pub(crate) struct Worker {
    shared: Arc<Shared>,
    reader: Reader,
    sound: Option<Sound>,
    clock: Clock,
    /// Decoded and waiting for its time.
    next: Option<Frame>,
    video_done: bool,
    /// Where the last shown frame stops.
    end: Duration,
    /// Sound before this is skipped after a seek.
    from: Duration,
    stall: Duration,
}

pub(crate) fn run(
    shared: Arc<Shared>,
    source: MediaSource,
    sound: Option<Box<dyn SoundOutput>>,
    stall: Duration,
) {
    // Declared first, so the reader and its samples are released before it.
    let apartment = Apartment::media();
    let opened = apartment
        .as_ref()
        .map_err(Clone::clone)
        .and_then(|_| Reader::open(&source, sound.is_some()));
    drop(source);
    let reader = match opened {
        Ok(reader) => reader,
        Err(error) => return shared.fail(error),
    };
    let sound = sound.filter(|_| reader.has_audio).map(|output| Sound {
        output,
        playing: false,
        pending: Vec::new(),
        sent: 0,
        written: 0,
        finished: false,
        heard: 0,
        moved: Instant::now(),
    });
    shared.update(|state| {
        state.duration = reader.duration;
        state.has_audio = sound.is_some();
    });
    let mut worker = Worker {
        shared: shared.clone(),
        reader,
        sound,
        clock: Clock {
            base: Duration::ZERO,
            since: None,
            by_sound: false,
        },
        next: None,
        video_done: false,
        end: Duration::ZERO,
        from: Duration::ZERO,
        stall,
    };
    if let Err(error) = worker.play() {
        if let Some(sound) = worker.sound.as_mut() {
            sound.set_playing(false);
        }
        shared.fail(error);
    }
}

impl Worker {
    fn play(&mut self) -> Result<(), MediaError> {
        self.seek(Duration::ZERO, false)?;
        self.shared.update(|state| state.ready = true);
        self.shared.notify();
        loop {
            #[cfg(test)]
            self.shared
                .turns
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let (quit, active, seek, looping, gain) = {
                let mut state = self.shared.state();
                let active = state.playing && state.visible && !state.ended;
                // A hidden player does its seeking when it is shown again.
                let seek = if state.visible {
                    state.seek.take()
                } else {
                    None
                };
                let gain = if state.muted { 0.0 } else { state.volume };
                (state.quit, active, seek, state.looping, gain)
            };
            if quit {
                return Ok(());
            }
            if let Some(to) = seek {
                self.seek(to, true)?;
                continue;
            }
            self.run_clock(active);
            if !active {
                self.publish_position(active);
                self.reader.release();
                self.shared.wake.wait(None);
                continue;
            }
            self.feed(gain)?;
            let mut position = self.position();
            let due = self.show(position)?;
            self.check_sink(position);
            position = self.position();
            let sound_done = self
                .sound
                .as_ref()
                .is_none_or(|s| s.finished && s.output.played() >= s.written);
            if self.video_done && self.next.is_none() && sound_done && position >= self.end {
                if looping && self.end > Duration::ZERO {
                    self.seek(Duration::ZERO, false)?;
                    continue;
                }
                self.finish();
                continue;
            }
            self.publish_position(active);
            let video = due.or_else(|| {
                // Waiting out the last frame.
                (self.video_done && self.next.is_none())
                    .then(|| self.end.saturating_sub(position))
                    .filter(|d| !d.is_zero())
            });
            let wait = match (&self.sound, video) {
                (Some(_), Some(video)) => video.min(FEED),
                (Some(_), None) => FEED,
                (None, video) => video.unwrap_or(FEED),
            };
            self.shared
                .wake
                .wait(Some(wait.max(Duration::from_millis(1))));
        }
    }

    fn run_clock(&mut self, active: bool) {
        if let Some(sound) = self.sound.as_mut() {
            sound.set_playing(active);
        }
        match (active && !self.clock.by_sound, self.clock.since) {
            (true, None) => self.clock.since = Some(Instant::now()),
            (false, Some(since)) => {
                self.clock.base += since.elapsed();
                self.clock.since = None;
            }
            _ => {}
        }
    }

    fn position(&self) -> Duration {
        match &self.sound {
            Some(sound) if self.clock.by_sound => {
                self.clock.base + frames_to_time(sound.output.played().min(sound.written))
            }
            _ => self.clock.base + self.clock.since.map_or(Duration::ZERO, |s| s.elapsed()),
        }
    }

    fn publish_position(&mut self, active: bool) {
        let position = self.position();
        let by_sound = self.clock.by_sound;
        self.shared.update(|state| {
            state.position = position;
            state.anchor = active.then(Instant::now);
            state.by_sound = by_sound;
        });
    }

    /// Hands the clock to the wall from where it stands.
    fn use_wall_clock(&mut self, at: Duration) {
        self.clock = Clock {
            base: at,
            since: Some(Instant::now()),
            by_sound: false,
        };
    }

    /// A sink that failed or stopped moving must not freeze the picture.
    fn check_sink(&mut self, position: Duration) {
        if !self.clock.by_sound {
            return;
        }
        let Some(sound) = self.sound.as_mut() else {
            return self.use_wall_clock(position);
        };
        let played = sound.output.played();
        if played != sound.heard {
            sound.heard = played;
            sound.moved = Instant::now();
        }
        // Sound shorter than the picture: the rest runs on the wall clock.
        if sound.finished && played >= sound.written {
            self.use_wall_clock(position);
        } else if sound.moved.elapsed() > self.stall {
            self.drop_sound(position);
        }
    }

    fn drop_sound(&mut self, position: Duration) {
        self.sound = None;
        self.use_wall_clock(position);
        self.shared.update(|state| state.has_audio = false);
        self.shared.notify();
    }

    fn feed(&mut self, gain: f32) -> Result<(), MediaError> {
        if !self.clock.by_sound {
            return Ok(());
        }
        let position = self.position();
        let Some(sound) = self.sound.as_mut() else {
            return Ok(());
        };
        let mut scaled = [0i16; 1920];
        for _ in 0..64 {
            if sound.written.saturating_sub(sound.output.played()) >= AHEAD {
                break;
            }
            if sound.sent >= sound.pending.len() {
                sound.pending.clear();
                sound.sent = 0;
                if sound.finished {
                    break;
                }
                match self.reader.audio(&mut sound.pending)? {
                    None => sound.finished = true,
                    Some(at) => {
                        // Line the stretch up with where the stream says it belongs.
                        let expected = self.from + frames_to_time(sound.written);
                        if at + Duration::from_millis(5) < expected {
                            let skip = time_to_frames(expected - at) as usize * 2;
                            sound.sent = skip.min(sound.pending.len());
                        } else if at > expected + Duration::from_millis(20) {
                            let gap = time_to_frames(at - expected).min(RATE * 10) as usize * 2;
                            sound.pending.splice(0..0, std::iter::repeat_n(0, gap));
                        }
                    }
                }
                continue;
            }
            let rest = &sound.pending[sound.sent..];
            let count = rest.len().min(scaled.len());
            for (out, &sample) in scaled.iter_mut().zip(&rest[..count]) {
                *out = (f32::from(sample) * gain) as i16;
            }
            match sound.output.write(&scaled[..count]) {
                Ok(0) => break,
                Ok(taken) => {
                    let taken = taken.min(count) & !1;
                    if taken == 0 {
                        break;
                    }
                    sound.sent += taken;
                    sound.written += taken as u64 / 2;
                }
                // The device is gone; the picture carries on.
                Err(_) => {
                    self.drop_sound(position);
                    break;
                }
            }
        }
        Ok(())
    }

    /// Shows the newest frame that is due and returns how long until the next one.
    fn show(&mut self, position: Duration) -> Result<Option<Duration>, MediaError> {
        let mut due = None;
        for _ in 0..CATCH_UP {
            if self.next.is_none() && !self.video_done {
                self.next = self.reader.video()?;
                self.video_done = self.next.is_none();
            }
            let Some(frame) = self.next.as_ref() else {
                break;
            };
            if frame.at > position + Duration::from_millis(2) {
                break;
            }
            due = self.next.take();
        }
        if let Some(frame) = due {
            // First, so that whoever takes the picture reads a position that includes it.
            self.publish_position(true);
            self.present(&frame)?;
        }
        Ok(self.next.as_ref().map(|f| f.at.saturating_sub(position)))
    }

    fn present(&mut self, frame: &Frame) -> Result<(), MediaError> {
        let picture = self.reader.picture(frame, self.shared.max_dimension)?;
        self.end = frame.at + frame.length;
        self.shared.offer(picture);
        Ok(())
    }

    /// Positions both streams at `to` and shows the frame on screen at that moment.
    fn seek(&mut self, to: Duration, move_reader: bool) -> Result<(), MediaError> {
        self.shared.update(|state| state.buffering = true);
        let duration = self.reader.duration;
        let to = duration.map_or(to, |d| to.min(d));
        // A looping or restarted player is already past the end and must go back.
        if move_reader || self.end > Duration::ZERO {
            self.reader.seek(to)?;
        }
        self.next = None;
        self.video_done = false;
        self.from = to;
        let mut shown: Option<Frame> = None;
        loop {
            if self.shared.state().quit {
                return Ok(());
            }
            match self.reader.video()? {
                None => {
                    self.video_done = true;
                    break;
                }
                Some(frame) => {
                    if frame.at > to && shown.is_some() {
                        self.next = Some(frame);
                        break;
                    }
                    let done = frame.at + frame.length > to;
                    shown = Some(frame);
                    if done {
                        break;
                    }
                }
            }
        }
        let Some(frame) = shown else {
            return Err(crate::fail("Video unavailable."));
        };
        self.present(&frame)?;
        // Past the last frame the position is where that frame stops.
        let at = if self.video_done {
            to.min(self.end)
        } else {
            to
        };
        let by_sound = self.sound.is_some();
        if let Some(sound) = self.sound.as_mut() {
            sound.reset();
        }
        self.clock = Clock {
            base: at,
            since: None,
            by_sound,
        };
        self.shared.update(|state| {
            state.buffering = false;
            state.ended = false;
            state.position = at;
            state.anchor = None;
            state.by_sound = by_sound;
        });
        self.shared.notify();
        Ok(())
    }

    fn finish(&mut self) {
        let position = self.reader.duration.unwrap_or(self.end);
        if let Some(sound) = self.sound.as_mut() {
            sound.set_playing(false);
        }
        self.clock = Clock {
            base: position,
            since: None,
            by_sound: false,
        };
        self.shared.update(|state: &mut State| {
            // A seek or restart asked for meanwhile wins.
            if state.seek.is_none() {
                state.ended = true;
                state.playing = false;
                state.position = position;
                state.anchor = None;
            }
        });
        self.shared.notify();
    }
}
