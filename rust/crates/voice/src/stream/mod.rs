//! Go Live: one publish or one watch over a second voice connection.
//!
//! Wiring a stream:
//! 1. [`StreamJoin::new`] takes the call's credentials. Send
//!    [`StreamJoin::create_request`] on the main gateway and feed the `STREAM_*`
//!    events to [`StreamJoin::receive`].
//! 2. [`StreamProgress::Connect`] starts [`run`] with a [`StreamRole`]; a publisher
//!    then sends [`StreamJoin::pause_request`]`(false)`. Once it runs, pass the current
//!    state with [`StreamControl::Restrictions`] and, for a viewer of a stream that is
//!    already paused, [`StreamControl::SourcePaused`].
//! 3. A publisher's capture feeds the role's [`PictureSlot`] and [`SoundInput`]. A
//!    viewer's UI awaits [`PictureSlot::changed`] and takes the newest picture.
//! 4. Drop the control sender to stop, then send [`StreamJoin::close`]'s request.
//!
//! [`StreamSession`] is the same connection without I/O.

mod codec;
pub mod h264;
mod join;
mod media;
mod publish;
pub mod rtcp;
mod run;
mod session;
mod view;

pub use codec::{Decode, DecodeJob, DecodeWorker, Decoded, EncodeJob, EncodeWorker, Encoded};
pub use join::{MAX_VIEWERS, STREAM_JOIN_TIMEOUT, StreamJoin, StreamProgress};
pub(crate) use media::{Media, Net, check_codecs};
pub use publish::{PublishOptions, fit};
pub use run::{StreamChannels, run};
pub use session::StreamSession;

use crate::audio::lock;
use crate::codec::{Encoder, Mixer, OpusError, OpusPacket, STEREO};
use aaacord_types::Id;
use aaacord_types::media::{Picture, PictureSink, SoundSink};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use tokio::sync::Notify;

/// Encoded stream sound waiting for the network. Older frames are dropped.
const SOUND_QUEUE: usize = 5;
/// What the C# client encodes stream sound at.
const SOUND_BITRATE: i32 = 96_000;

#[derive(Default)]
struct Slot {
    picture: Option<Picture>,
    closed: bool,
}

#[derive(Default)]
struct SlotShared {
    state: Mutex<Slot>,
    changed: Notify,
}

/// Holds the newest picture only. Cheap to clone.
#[derive(Clone, Default)]
pub struct PictureSlot(Arc<SlotShared>);

impl PictureSlot {
    pub fn new() -> Self {
        Self::default()
    }

    /// Replaces the held picture. Ignored while a publisher is paused.
    pub fn offer(&self, picture: Picture) {
        {
            let mut slot = lock(&self.0.state);
            if slot.closed {
                return;
            }
            slot.picture = Some(picture);
        }
        self.0.changed.notify_one();
    }

    /// The held picture, leaving it in place.
    pub fn latest(&self) -> Option<Picture> {
        lock(&self.0.state).picture.clone()
    }

    pub fn take(&self) -> Option<Picture> {
        lock(&self.0.state).picture.take()
    }

    pub fn clear(&self) {
        let had = lock(&self.0.state).picture.take().is_some();
        if had {
            self.0.changed.notify_one();
        }
    }

    /// Resolves after the slot changed. One waiter at a time: the stream for a
    /// publisher, the UI for a viewer.
    pub async fn changed(&self) {
        self.0.changed.notified().await;
    }

    /// For [`aaacord_types::media::ScreenCapture::start`].
    pub fn sink(&self) -> PictureSink {
        let slot = self.clone();
        Box::new(move |picture| slot.offer(picture))
    }

    fn set_closed(&self, closed: bool) {
        lock(&self.0.state).closed = closed;
        if closed {
            self.clear();
        }
    }

    fn occupied(&self) -> bool {
        lock(&self.0.state).picture.is_some()
    }
}

struct Sound {
    encoder: Encoder,
    carry: Vec<i16>,
    queue: VecDeque<OpusPacket>,
    open: bool,
}

struct SoundShared {
    state: Mutex<Sound>,
    changed: Notify,
}

/// Stream sound going out: interleaved 48 kHz stereo, encoded to Opus on the thread
/// that pushes it. Nothing is kept unless the stream wants sound.
#[derive(Clone)]
pub struct SoundInput(Arc<SoundShared>);

impl SoundInput {
    pub fn new() -> Result<Self, OpusError> {
        Ok(Self(Arc::new(SoundShared {
            state: Mutex::new(Sound {
                encoder: Encoder::new(2, SOUND_BITRATE)?,
                carry: Vec::with_capacity(STEREO),
                queue: VecDeque::with_capacity(SOUND_QUEUE),
                open: false,
            }),
            changed: Notify::new(),
        })))
    }

    /// Any number of samples; frames of 20 ms are cut here.
    pub fn push(&self, mut samples: &[i16]) {
        let mut queued = false;
        {
            let mut guard = lock(&self.0.state);
            let sound = &mut *guard;
            if !sound.open {
                return;
            }
            while !samples.is_empty() {
                let take = (STEREO - sound.carry.len()).min(samples.len());
                sound.carry.extend_from_slice(&samples[..take]);
                samples = &samples[take..];
                if sound.carry.len() < STEREO {
                    break;
                }
                let mut packet = OpusPacket::default();
                if packet.encode(&mut sound.encoder, &sound.carry).is_ok() {
                    if sound.queue.len() >= SOUND_QUEUE {
                        sound.queue.pop_front();
                    }
                    sound.queue.push_back(packet);
                    queued = true;
                }
                sound.carry.clear();
            }
        }
        if queued {
            self.0.changed.notify_one();
        }
    }

    /// For [`aaacord_types::media::ScreenCapture::sound`].
    pub fn sink(&self) -> SoundSink {
        let input = self.clone();
        Box::new(move |samples| input.push(samples))
    }

    fn pop(&self) -> Option<OpusPacket> {
        lock(&self.0.state).queue.pop_front()
    }

    fn set_open(&self, open: bool) {
        let mut sound = lock(&self.0.state);
        sound.open = open;
        if !open {
            sound.queue.clear();
            sound.carry.clear();
        }
    }

    async fn changed(&self) {
        self.0.changed.notified().await;
    }
}

/// What this connection does.
pub enum StreamRole {
    Publish {
        options: PublishOptions,
        /// Capture offers pictures here. One offered before the stream is up is kept,
        /// so a static window still shows.
        pictures: PictureSlot,
        /// `Some` shares stream sound.
        sound: Option<SoundInput>,
    },
    Watch {
        owner: Id,
        /// Decoded pictures appear here.
        pictures: PictureSlot,
        /// The parent call's mixer, which owns output and deafen.
        mixer: Arc<Mutex<Mixer>>,
        /// Stream volume, 0 to 200 percent.
        volume: i32,
    },
}

/// Instructions while a stream runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StreamControl {
    /// Publisher: stop or resume pictures and sound. Send
    /// [`StreamJoin::pause_request`] after sending `true` and before sending `false`.
    Pause(bool),
    /// Viewer: [`StreamJoin::paused`] changed.
    SourcePaused(bool),
    /// Viewer: stream volume, 0 to 200 percent.
    Volume(i32),
    /// The call's server mute and deafen.
    Restrictions {
        muted: bool,
        deafened: bool,
    },
    CanResume(bool),
    /// The main gateway ended the stream.
    End(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StreamStatus {
    /// The session description arrived and signaling is up.
    pub connected: bool,
    /// Also has an encrypted peer: media flows.
    pub ready: bool,
    pub resuming: bool,
    /// Publisher paused here, or viewer told the source is paused.
    pub paused: bool,
    pub privacy_code: Option<String>,
    pub latency_ms: Option<u32>,
    /// Publisher: somebody wants the picture.
    pub wanted: bool,
    /// Publisher: capture stream sound now.
    pub sound: bool,
    /// A picture has been sent, or decoded from the current source.
    pub showing: bool,
    /// Publisher: the announced picture size.
    pub size: Option<(u32, u32)>,
}
