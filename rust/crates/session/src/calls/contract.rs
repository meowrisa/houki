//! What the UI may ask of the call engine and what it hears back.
//!
//! Shared call contract between the session layer and the UI.

use aaacord_state::settings::{ShareOptions, VoiceOptions};
use aaacord_types::{
    Id, Text,
    media::{CaptureSource, Picture},
};
pub use aaacord_voice::call::{CallTarget, Phase, StartOptions};
use aaacord_voice::cues::Cue;
use std::{sync::Arc, time::Instant};

/// How many streams can be watched at once. Each is a connection and a decoder of its own.
pub const MAX_WATCHED: usize = 4;

/// Every command is an explicit user action. Nothing here is sent automatically, and
/// nothing is retried after an error.
#[derive(Clone, Debug)]
pub enum CallCmd {
    /// Join, or place a private call.
    Join {
        target: CallTarget,
        options: StartOptions,
    },
    Answer {
        channel: Id,
        options: StartOptions,
    },
    Decline {
        channel: Id,
    },
    Leave,
    Mute(bool),
    Deafen(bool),
    /// The mute or deafen sound for a choice made outside a call, where there is no call
    /// state to change.
    Cue(Cue),
    /// The talk key went down or up in our focused window. Ignored while unfocused, muted
    /// or outside push to talk. Background push to talk is polled by the engine instead.
    Talk(bool),
    Options(VoiceOptions),
    /// One participant's volume, 0 to `aaacord_types::MAX_VOLUME`.
    Volume {
        user: Id,
        percent: i32,
    },
    /// Whether some view shows level meters. Levels are sent only while this is on.
    Meters(bool),
    ListDevices,
    /// Loop the microphone back in Preferences, outside any call.
    TestMicrophone(bool),

    ListSources,
    Thumbnail {
        source: CaptureSource,
        max: (u32, u32),
    },
    /// Capture `source` into `SharedPicture` locally before sharing. Nothing is sent.
    /// Replaces an earlier preview. Going live, leaving the call or an error ends it.
    Preview {
        source: CaptureSource,
        options: ShareOptions,
    },
    StopPreview,
    GoLive {
        source: CaptureSource,
        options: ShareOptions,
        sound: bool,
    },
    PauseStream(bool),
    StopStream,
    /// Watch a participant's stream in the current call, beside any already watched.
    Watch {
        owner: Id,
    },
    /// Stop watching one stream, or every stream with `None`.
    StopWatching {
        owner: Option<Id>,
    },
    /// The volume of one watched stream, 0 to 200.
    StreamVolume {
        owner: Id,
        percent: i32,
    },

    RecordMemo,
    /// Finish and hand the recording back in [`CallUpdate::Memo`].
    FinishMemo,
    CancelMemo,
    /// Play a finished recording through the chosen output, outside any call.
    PlayMemo(Arc<[u8]>),
    StopMemo,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Participant {
    pub id: Id,
    pub speaking: bool,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
    pub volume: i32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CallState {
    pub target: CallTarget,
    pub phase: Phase,
    pub started_at: Option<Instant>,
    pub latency_ms: Option<u32>,
    pub muted: bool,
    pub deafened: bool,
    pub server_muted: bool,
    pub server_deafened: bool,
    pub can_toggle_mic: bool,
    pub can_toggle_deafen: bool,
    /// Our own microphone is open and passing sound.
    pub speaking: bool,
    /// Ringing a private channel that has not been answered.
    pub ringing_out: bool,
    pub participants: Vec<Participant>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StreamPhase {
    Starting,
    Live,
    Paused,
    Resuming,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StreamState {
    pub owner: Id,
    /// When watching, `Live` starts with the first decoded picture.
    pub phase: StreamPhase,
    /// What we share. `None` when watching.
    pub source: Option<CaptureSource>,
    /// Shared or received sound is flowing.
    pub sound: bool,
    pub viewers: Vec<Id>,
    /// Encoded size and rate, once known.
    pub size: Option<(u32, u32)>,
}

/// The whole call state. Equal snapshots are not sent twice.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallSnapshot {
    pub call: Option<CallState>,
    pub incoming: Option<Id>,
    pub sharing: Option<StreamState>,
    /// The streams being watched, oldest first; at most [`MAX_WATCHED`].
    pub watching: Vec<StreamState>,
    /// The source being previewed before sharing.
    pub previewing: Option<CaptureSource>,
    pub testing_microphone: bool,
    /// Seconds are derived by the view from this start time.
    pub recording_since: Option<Instant>,
    pub playing_memo: bool,
}

/// 0 to 100. Sent at most 20 times a second and only while a meter is visible.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Levels {
    pub microphone: u32,
    pub output: u32,
    pub participants: Vec<(Id, u32)>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct DeviceList {
    /// Endpoint id and name. The system default is the empty id and is not listed.
    pub inputs: Vec<(String, String)>,
    pub outputs: Vec<(String, String)>,
}

impl CallSnapshot {
    /// The watched stream of `owner`.
    pub fn watched(&self, owner: &str) -> Option<&StreamState> {
        self.watching.iter().find(|w| &*w.owner == owner)
    }
}

#[derive(Clone, Debug)]
pub enum CallUpdate {
    Snapshot(Arc<CallSnapshot>),
    Levels(Levels),
    Devices(DeviceList),
    Sources(Vec<CaptureSource>),
    Thumbnail {
        source: CaptureSource,
        picture: Option<Picture>,
    },
    /// The newest picture only: older ones the UI has not taken are dropped.
    SharedPicture(Picture),
    WatchedPicture {
        owner: Id,
        picture: Picture,
    },
    Memo {
        /// Ogg Opus.
        data: Arc<[u8]>,
        seconds: f64,
        waveform: Arc<[u8]>,
    },
    /// A line for the status bar. Safe to show: no ids, tokens or addresses.
    Notice(Text),
    /// The call, stream or recording failed or ended for a reason worth showing.
    Failed(Text),
}
