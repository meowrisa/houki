//! Events for the connection log. They hold fixed words and numbers only, so no token,
//! id, name, address or server text can reach the log. Recording does nothing until
//! the app installs a sink, and nothing is recorded per packet, frame or heartbeat.

use std::io::ErrorKind;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    /// A main-gateway connection signs in: resume, or identify.
    GatewayLogin {
        resume: bool,
    },
    GatewayReady,
    GatewayResumed,
    GatewayClosed {
        code: u16,
    },
    /// Opcode 7.
    GatewayReconnectRequested,
    /// Opcode 9.
    GatewayInvalidSession {
        resumable: bool,
    },
    GatewayHeartbeatTimeout,
    GatewayFailed(Fault),
    GatewayBackoff {
        seconds: u64,
    },
    /// The gateway will not reconnect.
    GatewayStopped,
    /// The app lost the main gateway; the cause is on a neighbouring line.
    GatewayDropped {
        in_call: bool,
    },
    /// A WebSocket or UDP socket failed, before the coarse error the app sees.
    SocketFailed(Fault),
    VoiceJoining,
    VoiceConnected,
    VoiceLost {
        stream: bool,
        fault: Fault,
    },
    VoiceResume {
        stream: bool,
        attempt: u32,
    },
    VoiceResumed {
        stream: bool,
    },
    /// `awaiting`: there is no usable server yet.
    VoiceServerMoved {
        awaiting: bool,
    },
    VoiceRejoin {
        attempt: usize,
    },
    VoiceRejoinsExhausted,
    VoiceCloseHeld {
        code: u16,
    },
    VoiceSuperseded,
    VoiceMoveLimit,
    VoiceSleepExpired,
    VoiceRecovered {
        seconds: u64,
    },
    VoiceEnded {
        reason: End,
        asked: bool,
    },
    /// Why the app itself is about to end a call.
    CallFault(CallFault),
    AudioLost {
        input: bool,
        os_error: Option<i32>,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    Closed(u16),
    Io(ErrorKind),
    /// A failure with no more detail.
    Network,
    Tls,
    Timeout,
    HeartbeatTimeout,
    Protocol,
    TooLarge,
    ResumeRefused,
    /// The voice server removed us.
    Removed,
    Dave(DaveFault),
    NoDave,
    Device,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DaveFault {
    Downgrade,
    Version,
    Transition,
    Epoch,
    Unverified,
    Early,
    Other,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CallFault {
    Permissions,
    StateRefused,
    ControlLost,
    Setup,
    Device,
}

/// How a call ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum End {
    Left,
    SignedOut,
    JoinTimedOut,
    GatewayLost,
    ServerChanged,
    Moved,
    ChannelUnavailable,
    CallOver,
    HungUp,
    /// The voice connection failed: "Voice disconnected (N)" and the like, as
    /// opposed to [`End::GatewayLost`].
    Voice(Fault),
    Failed,
}

type Sink = Box<dyn Fn(Event) + Send + Sync>;

static SINK: OnceLock<Sink> = OnceLock::new();

/// Takes every later event. The first sink stays; it must return at once.
pub fn install(sink: impl Fn(Event) + Send + Sync + 'static) {
    let _ = SINK.set(Box::new(sink));
}

pub fn record(event: Event) {
    if let Some(sink) = SINK.get() {
        sink(event);
    }
}
