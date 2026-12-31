//! Plays video attachments, embeds and GIF-like MP4s from a local file
//! or a complete buffer, on its own thread. It never opens an audio device: sound goes to
//! a [`SoundOutput`] the caller supplies, which is then the clock.

#[cfg(windows)]
mod bytes;
#[cfg_attr(target_os = "linux", path = "reader_linux.rs")]
mod reader;
#[cfg(test)]
mod tests;
mod worker;

use crate::fail;
use crate::signal::Signal;
use aaacord_types::media::{MediaError, Picture};
use std::path::PathBuf;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// Largest file or buffer played, as `VideoPlayer.MaxBytes`.
pub(crate) const MAX_BYTES: u64 = 256 * 1024 * 1024;
const MAX_DIMENSION: u32 = 960;
/// A sink that has not advanced for this long is given up on.
const STALL: Duration = Duration::from_secs(3);
const STOP_LIMIT: Duration = Duration::from_secs(1);

/// Accepted video file extensions. The content is checked again when opened.
pub fn is_supported_video(name: &str) -> bool {
    let name = name.to_ascii_lowercase();
    [".mp4", ".webm", ".mov", ".m4v", ".mkv"]
        .iter()
        .any(|e| name.ends_with(e))
}

/// The container, from its first bytes. Only the MP4 family and Matroska/WebM reach the
/// system parsers.
pub(crate) fn content_type(start: &[u8]) -> Option<&'static str> {
    if start.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some("video/webm");
    }
    let atom = start.get(4..8)?;
    // QuickTime files need not begin with `ftyp`.
    [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"]
        .iter()
        .any(|a| atom == *a)
        .then_some("video/mp4")
}

#[derive(Clone)]
pub enum MediaSource {
    File(PathBuf),
    /// A complete file held in memory.
    Memory(Arc<[u8]>),
}

impl std::fmt::Debug for MediaSource {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::File(_) => f.write_str("MediaSource::File"),
            Self::Memory(data) => write!(f, "MediaSource::Memory({} bytes)", data.len()),
        }
    }
}

/// Where a player's sound goes, typically a queue in front of an audio device. All calls
/// come from the player thread and must not block.
pub trait SoundOutput: Send {
    /// Takes interleaved 48 kHz stereo and returns how many samples (not frames) it
    /// accepted, an even number; 0 when full. An error ends sound, not the video.
    fn write(&mut self, samples: &[i16]) -> Result<usize, MediaError>;
    /// Stereo frames actually played since the last reset. The player follows this.
    fn played(&self) -> u64;
    /// Starts or holds playback without discarding what is queued. A new output is held.
    fn set_playing(&mut self, playing: bool);
    /// Discards what is queued and counts from zero again.
    fn reset(&mut self);
}

#[derive(Clone, Copy, Debug)]
pub struct PlayerOptions {
    pub looping: bool,
    pub muted: bool,
    /// 0.0 to 1.0.
    pub volume: f32,
    /// Start playing as soon as the first frame is ready.
    pub autoplay: bool,
    /// Longest side of a delivered picture.
    pub max_dimension: u32,
}

impl Default for PlayerOptions {
    fn default() -> Self {
        Self {
            looping: false,
            muted: false,
            volume: 1.0,
            autoplay: false,
            max_dimension: MAX_DIMENSION,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlayerStatus {
    /// The first frame has been decoded.
    pub ready: bool,
    /// Playback is wanted; it is suspended while hidden.
    pub playing: bool,
    /// Opening or seeking.
    pub buffering: bool,
    /// Stopped on the last frame. `play` starts over.
    pub ended: bool,
    /// Sound is going to the output.
    pub has_audio: bool,
    /// `None` when the file does not say.
    pub duration: Option<Duration>,
    pub position: Duration,
    pub error: Option<MediaError>,
}

pub(crate) struct State {
    playing: bool,
    visible: bool,
    looping: bool,
    muted: bool,
    volume: f32,
    seek: Option<Duration>,
    quit: bool,
    ready: bool,
    buffering: bool,
    ended: bool,
    has_audio: bool,
    duration: Option<Duration>,
    /// As of `anchor`, which is set while time is passing.
    position: Duration,
    anchor: Option<Instant>,
    by_sound: bool,
    error: Option<MediaError>,
    picture: Option<Picture>,
}

pub(crate) struct Shared {
    state: Mutex<State>,
    wake: Signal,
    notify: Box<dyn Fn() + Send + Sync>,
    max_dimension: u32,
    /// Loop turns of the worker, to show that an idle player does not spin.
    #[cfg(test)]
    turns: std::sync::atomic::AtomicU64,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn update(&self, change: impl FnOnce(&mut State)) {
        change(&mut self.state());
    }

    /// Never called with the state locked, so the callback may use the player.
    fn notify(&self) {
        (self.notify)();
    }

    /// Replaces any picture not yet taken, and says so only for the first.
    fn offer(&self, picture: Picture) {
        let first = self.state().picture.replace(picture).is_none();
        if first {
            self.notify();
        }
    }

    fn fail(&self, error: MediaError) {
        self.update(|state| {
            state.error = Some(error);
            state.playing = false;
            state.buffering = false;
            state.anchor = None;
        });
        self.notify();
    }
}

/// A video player. Dropping it stops the thread and drops the sound output.
pub struct Player {
    shared: Arc<Shared>,
    done: mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
}

impl Player {
    /// Returns at once; `notify` is called from the player thread when there is a new
    /// picture or the status has changed. It should only wake the caller.
    pub fn open(
        source: MediaSource,
        options: PlayerOptions,
        sound: Option<Box<dyn SoundOutput>>,
        notify: impl Fn() + Send + Sync + 'static,
    ) -> Result<Self, MediaError> {
        Self::open_with(source, options, sound, notify, STALL)
    }

    fn open_with(
        source: MediaSource,
        options: PlayerOptions,
        sound: Option<Box<dyn SoundOutput>>,
        notify: impl Fn() + Send + Sync + 'static,
        stall: Duration,
    ) -> Result<Self, MediaError> {
        let unavailable = || fail("Video unavailable.");
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                playing: options.autoplay,
                visible: true,
                looping: options.looping,
                muted: options.muted,
                volume: clamp_volume(options.volume),
                seek: None,
                quit: false,
                ready: false,
                buffering: true,
                ended: false,
                has_audio: false,
                duration: None,
                position: Duration::ZERO,
                anchor: None,
                by_sound: false,
                error: None,
                picture: None,
            }),
            wake: Signal::new().ok_or_else(unavailable)?,
            notify: Box::new(notify),
            max_dimension: options.max_dimension.clamp(1, 4096),
            #[cfg(test)]
            turns: Default::default(),
        });
        let (done_send, done) = mpsc::sync_channel(1);
        let worker = shared.clone();
        let thread = std::thread::Builder::new()
            .name("aaacord video".into())
            .spawn(move || {
                let failed = worker.clone();
                let run =
                    std::panic::AssertUnwindSafe(|| worker::run(worker, source, sound, stall));
                if std::panic::catch_unwind(run).is_err() {
                    failed.fail(fail("Video unavailable."));
                }
                let _ = done_send.send(());
            })
            .map_err(|_| unavailable())?;
        Ok(Self {
            shared,
            done,
            thread: Some(thread),
        })
    }

    fn command(&self, change: impl FnOnce(&mut State)) {
        self.shared.update(change);
        self.shared.wake.set();
    }

    /// Plays, from the start again if it had ended.
    pub fn play(&self) {
        self.command(|state| {
            if state.error.is_some() {
                return;
            }
            if state.ended {
                state.ended = false;
                state.seek = Some(Duration::ZERO);
                state.position = Duration::ZERO;
            }
            state.playing = true;
        });
    }

    pub fn pause(&self) {
        self.command(|state| {
            // Freeze where the interpolation had got to.
            state.position = position_of(state);
            state.anchor = None;
            state.playing = false;
        });
    }

    pub fn toggle(&self) {
        if self.shared.state().playing {
            self.pause();
        } else {
            self.play();
        }
    }

    /// Shows the frame at `to`, keeping the play or pause state.
    pub fn seek(&self, to: Duration) {
        self.command(|state| {
            let to = state.duration.map_or(to, |d| to.min(d));
            state.seek = Some(to);
            state.ended = false;
            state.position = to;
            state.anchor = None;
            state.buffering = true;
        });
    }

    pub fn set_looping(&self, looping: bool) {
        self.command(|state| state.looping = looping);
    }

    pub fn set_volume(&self, volume: f32) {
        self.command(|state| state.volume = clamp_volume(volume));
    }

    pub fn set_muted(&self, muted: bool) {
        self.command(|state| state.muted = muted);
    }

    /// While hidden nothing is decoded and the position holds.
    pub fn set_visible(&self, visible: bool) {
        self.command(|state| {
            if !visible {
                state.position = position_of(state);
                state.anchor = None;
            }
            state.visible = visible;
        });
    }

    /// The newest picture not yet taken. Older ones are dropped.
    pub fn take_picture(&self) -> Option<Picture> {
        self.shared.state().picture.take()
    }

    pub fn status(&self) -> PlayerStatus {
        let state = self.shared.state();
        PlayerStatus {
            ready: state.ready,
            playing: state.playing,
            buffering: state.buffering,
            ended: state.ended,
            has_audio: state.has_audio,
            duration: state.duration,
            position: position_of(&state),
            error: state.error.clone(),
        }
    }
}

fn clamp_volume(volume: f32) -> f32 {
    if volume.is_finite() {
        volume.clamp(0.0, 1.0)
    } else {
        0.0
    }
}

fn position_of(state: &State) -> Duration {
    // Time is only filled in for the wall clock. A sink reports its own progress, which the
    // thread republishes every few milliseconds, and guessing between reports would run
    // ahead of a sink that has stopped.
    let anchor = state.anchor.filter(|_| !state.by_sound);
    let position = state.position + anchor.map_or(Duration::ZERO, |a| a.elapsed());
    state.duration.map_or(position, |d| position.min(d))
}

impl Drop for Player {
    fn drop(&mut self) {
        self.command(|state| state.quit = true);
        let Some(thread) = self.thread.take() else {
            return;
        };
        if thread.thread().id() == std::thread::current().id() {
            return;
        }
        // A thread stuck inside the system parser must not take the caller with it.
        if !matches!(
            self.done.recv_timeout(STOP_LIMIT),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            let _ = thread.join();
        }
    }
}
