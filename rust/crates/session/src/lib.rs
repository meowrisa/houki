//! Live Discord session controller, gateway-to-workspace reducer, paced send pipeline,
//! and account/auth orchestration. Pure Rust/Tokio with injected transports — no UI.

pub mod accounts;
pub mod actions;
pub mod activity;
pub mod auth;
pub mod calls;
pub mod controller;
pub mod reducer;
pub mod rich;
pub mod send;
pub mod transport;

pub use accounts::{
    AccountSlot, AccountStoreError, AccountsManager, Dropped, should_clear_session_key,
};
pub use activity::{
    PRESENCE_COOLDOWN, PresenceAction, PresenceGuard, READ_DELAY, READ_SPACING, ReadBatch,
    ReadReports, RosterScheduler, TYPING_THROTTLE, TYPING_WAIT_BEFORE_SEND, TypingGuard,
    ack_channel, read_channel,
};
pub use auth::{
    EmailAuthController, EmailFlowError, NetQrRunner, QrFlowError, QrRunner, RemoteAuthController,
};
pub use controller::{CALL_SHUTDOWN_LIMIT, ConnectError, ControllerState, SessionController};
pub use reducer::{
    ActivityHit, AlertList, DispatchContext, InteractionUpdate, MAX_ACTIVITY, MAX_NOTIFICATIONS,
    NotificationItem, SessionReducer, SessionUpdate,
};
pub use rich::{AppDirectory, FAILURE_TTL, RichPresence, Source, matching_activity};
pub use send::{
    MutationOutcome, SendOutcome, SendPipeline, convert_upload, draft_signature,
    outgoing_allowed_mentions,
};
pub use transport::{TransportGuard, TransportGuardError, TransportMode};
