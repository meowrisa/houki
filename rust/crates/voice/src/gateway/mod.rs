//! Voice signaling: the main-gateway half of a join ([`VoiceJoin`]) and the voice
//! gateway v8 protocol ([`VoiceSession`]). Both are pure state machines; sockets and
//! timers belong to [`crate::transport`].

mod join;
mod session;

pub use join::{Credentials, EndpointError, VoiceJoin, VoiceStateRequest, voice_endpoint};
pub(crate) use join::{MOVED, SERVER_CHANGED};
pub use session::{
    Output, RESUME_HANDSHAKE_TIMEOUT, RESUME_WINDOW, SessionError, SocketError, Status, Talkers,
    VoiceSession,
};
