//! The user-account gateway: hello, identify or resume, heartbeats, reconnect policy and the
//! event allowlist.
//!
//! [`Session::listen`] runs the connection and emits [`GatewayEvent`]s in socket order,
//! plus a synthetic `RECONNECTING` with `{"seconds": n}` before each retry.

mod commands;
mod events;

pub use events::{EventReceiver, EventSender, event_channel};

use crate::error::Rejection;
use crate::identity::Properties;
use crate::rest::{Session, lock};
use crate::transport::{Frame, Socket, SocketReceiver, SocketSender, TransportError};
use aaacord_types::diag::{self, Event, Fault};
use aaacord_types::json::Json;
use aaacord_types::{GatewayEvent, Id, MemberSubscription, UserStatus};
use events::Push;
use futures_util::FutureExt as _;
use rand::Rng;
use serde::Serialize;
use serde_json::{Value, json};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, SystemTime};
use tokio::time::{Instant, sleep_until, timeout};

const QUERY: &str = "?v=9&encoding=json";
pub const DEFAULT_GATEWAY: &str = "wss://gateway.discord.gg/?v=9&encoding=json";
/// Browser-client capabilities used by the official client. Not bot intents.
pub const USER_CAPABILITIES: u64 = 1_734_653;
pub const MAX_FRAME: usize = 32 * 1024 * 1024;
pub const CONNECT_TIMEOUT: Duration = Duration::from_secs(18);
const HELLO_TIMEOUT: Duration = Duration::from_secs(20);
const READY_TIMEOUT: Duration = Duration::from_secs(40);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Failed attempts at the resume URL before the default one is used instead.
const RESUME_URL_ATTEMPTS: u8 = 2;
/// Most frames read at once while looking for a late ACK.
const BUFFERED: usize = 1024;

/// Dispatches forwarded to the consumer besides READY and RESUMED.
const FORWARDED: &[&str] = &[
    "READY_SUPPLEMENTAL",
    "GUILD_MEMBER_LIST_UPDATE",
    "GUILD_MEMBERS_CHUNK",
    "PASSIVE_UPDATE_V1",
    "PASSIVE_UPDATE_V2",
    "THREAD_MEMBER_LIST_UPDATE",
    "THREAD_MEMBERS_UPDATE",
    "THREAD_MEMBER_UPDATE",
    "MESSAGE_CREATE",
    "MESSAGE_UPDATE",
    "MESSAGE_DELETE",
    "MESSAGE_DELETE_BULK",
    "MESSAGE_REACTION_ADD",
    "MESSAGE_REACTION_REMOVE",
    "MESSAGE_REACTION_REMOVE_ALL",
    "MESSAGE_REACTION_REMOVE_EMOJI",
    "TYPING_START",
    "PRESENCE_UPDATE",
    "VOICE_STATE_UPDATE",
    "GUILD_CREATE",
    "GUILD_DELETE",
    "CHANNEL_CREATE",
    "CALL_CREATE",
    "CALL_UPDATE",
    "CALL_DELETE",
    "CHANNEL_UPDATE",
    "CHANNEL_DELETE",
    "CHANNEL_RECIPIENT_ADD",
    "CHANNEL_RECIPIENT_REMOVE",
    "CHANNEL_PINS_UPDATE",
    "THREAD_CREATE",
    "THREAD_DELETE",
    "THREAD_UPDATE",
    "THREAD_LIST_SYNC",
    "GUILD_UPDATE",
    "GUILD_EMOJIS_UPDATE",
    "GUILD_STICKERS_UPDATE",
    "GUILD_ROLE_CREATE",
    "GUILD_ROLE_UPDATE",
    "GUILD_ROLE_DELETE",
    "GUILD_MEMBER_UPDATE",
    "GUILD_MEMBER_ADD",
    "GUILD_MEMBER_REMOVE",
    "MESSAGE_ACK",
    "RELATIONSHIP_ADD",
    "RELATIONSHIP_UPDATE",
    "RELATIONSHIP_REMOVE",
    "INTERACTION_CREATE",
    "INTERACTION_SUCCESS",
    "INTERACTION_FAILURE",
    "INTERACTION_MODAL_CREATE",
    "APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE",
    "USER_SETTINGS_PROTO_UPDATE",
];

/// Dispatches the voice and stream code needs.
const VOICE: &[&str] = &[
    "VOICE_STATE_UPDATE",
    "VOICE_SERVER_UPDATE",
    "CALL_DELETE",
    "STREAM_CREATE",
    "STREAM_SERVER_UPDATE",
    "STREAM_UPDATE",
    "STREAM_DELETE",
];

/// Receives voice and stream dispatches as they are read, ahead of any UI backlog.
/// Implementations must return quickly. `VOICE_SERVER_UPDATE` and the stream events carry
/// voice tokens and go only here.
pub trait VoiceHook: Send + Sync {
    fn dispatch(&self, kind: &str, data: &Arc<Value>);
    /// The gateway connection ended. A reconnect may resume the session or start a
    /// new one; voice connections are separate and may carry on. `since` is when it was
    /// last heard from, not counting silence while the computer was awake, so a sleep
    /// shows as time passed.
    fn disconnected(&self, since: SystemTime);
    /// [`Session::listen`] is over: nothing will reconnect.
    fn closed(&self);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum GatewayError {
    /// Close frame from Discord; see [`can_retry`].
    #[error("Connection closed ({0}).")]
    Closed(u16),
    #[error("Gateway account mismatch.")]
    AccountMismatch,
    #[error("{}", .0.reason())]
    Rejected(Rejection),
    /// The connection dropped while automatic reconnect was off.
    #[error("Live updates paused.")]
    Paused,
    #[error("Couldn’t connect.")]
    Connect,
    #[error("Connection timed out.")]
    Timeout,
    #[error("Connection stopped.")]
    Network,
    #[error("Unexpected response from Discord.")]
    Protocol,
    /// Discord asked for a reconnect (op 7 or 9).
    #[error("Discord requested a new connection.")]
    Reconnect,
    /// The event receiver was dropped.
    #[error("Live updates stopped.")]
    ConsumerGone,
    #[error("Live updates are already running.")]
    AlreadyListening,
}

/// Close codes after which connecting again is pointless or harmful.
pub fn can_retry(code: u16) -> bool {
    !matches!(code, 4001 | 4002 | 4004 | 4005 | 4010..=4014)
}

/// Wait before the next attempt, not counting the sub-second jitter. `failures` counts
/// attempts since the last READY or RESUMED.
pub fn backoff_seconds(status: u16, can_resume: bool, failures: u32) -> u64 {
    if status == 4008 {
        60
    } else {
        (if can_resume { 2u64 } else { 5 } << failures.min(5)).min(60)
    }
}

/// Accepts only `wss://gateway*.discord.gg/`; anything else falls back to the default.
pub fn resume_url(value: &str) -> String {
    let accept = || {
        let url = url::Url::parse(value).ok()?;
        let host = url.host_str()?;
        (url.scheme() == "wss"
            && url.username().is_empty()
            && url.password().is_none()
            && url.port().is_none()
            && url.path() == "/"
            && host.starts_with("gateway")
            && host.ends_with(".discord.gg"))
        .then(|| format!("wss://{host}/{QUERY}"))
    };
    accept().unwrap_or_else(|| DEFAULT_GATEWAY.into())
}

#[derive(Default)]
struct Resume {
    session_id: String,
    sequence: Option<i64>,
    url: Option<String>,
    url_failures: u8,
}

pub(crate) struct GatewayState {
    resume: Mutex<Resume>,
    connected: AtomicU64,
    live: Mutex<Option<Sink>>,
    member_range: Mutex<Option<MemberSubscription>>,
    auto_reconnect: AtomicBool,
    refresh_build_number: AtomicBool,
    initial_status: Mutex<UserStatus>,
    initial_activities: Mutex<Vec<Value>>,
    identified_presence: Mutex<Option<(UserStatus, Vec<Value>)>>,
    hook: RwLock<Option<Arc<dyn VoiceHook>>>,
    listening: AtomicBool,
}

impl Default for GatewayState {
    fn default() -> Self {
        Self {
            resume: Mutex::default(),
            connected: AtomicU64::new(0),
            live: Mutex::new(None),
            member_range: Mutex::new(None),
            auto_reconnect: AtomicBool::new(true),
            refresh_build_number: AtomicBool::new(true),
            initial_status: Mutex::new(UserStatus::Online),
            initial_activities: Mutex::new(Vec::new()),
            identified_presence: Mutex::new(None),
            hook: RwLock::new(None),
            listening: AtomicBool::new(false),
        }
    }
}

type Sink = Arc<tokio::sync::Mutex<Box<dyn SocketSender>>>;

/// One writer at a time, with a 10 s limit covering both the wait and the write.
async fn write(sink: &Sink, frame: Frame) -> Result<(), GatewayError> {
    timeout(WRITE_TIMEOUT, async { sink.lock().await.send(frame).await })
        .await
        .map_err(|_| GatewayError::Timeout)?
        .map_err(|_| GatewayError::Network)
}

fn transport_error(error: TransportError) -> GatewayError {
    match error {
        TransportError::Timeout => GatewayError::Timeout,
        TransportError::TooLarge => GatewayError::Protocol,
        TransportError::Connect => GatewayError::Connect,
        TransportError::Io => GatewayError::Network,
    }
}

fn logged(error: GatewayError) -> Option<Event> {
    let fault = match error {
        GatewayError::Closed(code) => return Some(Event::GatewayClosed { code }),
        // Already recorded by opcode.
        GatewayError::Reconnect => return None,
        GatewayError::Timeout => Fault::Timeout,
        GatewayError::Protocol => Fault::Protocol,
        GatewayError::Connect | GatewayError::Network => Fault::Network,
        _ => Fault::Other,
    };
    Some(Event::GatewayFailed(fault))
}

fn parse(frame: Frame) -> Result<Value, GatewayError> {
    match frame {
        Frame::Close(code) => Err(GatewayError::Closed(code)),
        Frame::Text(text) if text.len() <= MAX_FRAME => {
            serde_json::from_str(&text).map_err(|_| GatewayError::Protocol)
        }
        Frame::Text(_) | Frame::Binary(_) => Err(GatewayError::Protocol),
    }
}

#[derive(Serialize)]
struct IdentifyProperties {
    #[serde(flatten)]
    base: Properties,
    is_fast_connect: bool,
    gateway_connect_reasons: &'static str,
}

/// State that lives as long as one socket.
struct Connection {
    sink: Sink,
    receiver: Box<dyn SocketReceiver>,
    interval: Duration,
    /// Dispatch waiting for room in the event queue; the socket is not read meanwhile.
    pending: Option<GatewayEvent>,
    ready_deadline: Option<Instant>,
    awaiting_ack: bool,
}

/// Clears the live writer and tells the voice hook, however the connection ends.
struct Teardown<'a> {
    session: &'a Session,
    contact: (SystemTime, Instant),
    /// The longest silence a connection in use can have.
    quiet: Duration,
}

impl Drop for Teardown<'_> {
    fn drop(&mut self) {
        *lock(&self.session.gateway.live) = None;
        if let Some(hook) = self.session.voice_hook() {
            // The cap is for Windows, where `Instant` runs on while asleep.
            let (wall, at) = self.contact;
            hook.disconnected(wall + at.elapsed().min(self.quiet));
        }
    }
}

struct Listening<'a>(&'a Session);

impl Drop for Listening<'_> {
    fn drop(&mut self) {
        self.0.gateway.listening.store(false, Ordering::Release);
        if let Some(hook) = self.0.voice_hook() {
            hook.closed();
        }
    }
}

impl Session {
    pub fn set_voice_hook(&self, hook: Option<Arc<dyn VoiceHook>>) {
        *self
            .gateway
            .hook
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = hook;
    }

    fn voice_hook(&self) -> Option<Arc<dyn VoiceHook>> {
        self.gateway
            .hook
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .clone()
    }

    /// On by default. When off, a dropped connection ends [`Session::listen`].
    pub fn set_auto_reconnect(&self, on: bool) {
        self.gateway.auto_reconnect.store(on, Ordering::Relaxed);
    }

    /// Status sent with the next Identify.
    pub fn set_initial_status(&self, status: UserStatus) {
        *lock(&self.gateway.initial_status) = status;
    }

    /// Activities sent with the next Identify.
    pub fn set_initial_activities(&self, activities: Vec<Value>) {
        *lock(&self.gateway.initial_activities) = activities;
    }

    /// Status and activities sent in the most recent Identify, if any.
    pub fn identified_presence(&self) -> Option<(UserStatus, Vec<Value>)> {
        lock(&self.gateway.identified_presence).clone()
    }

    /// Whether Identify refreshes the build number in the background (on by default).
    pub fn set_refresh_build_number(&self, on: bool) {
        self.gateway
            .refresh_build_number
            .store(on, Ordering::Relaxed);
    }

    /// The gateway session id, needed by interactions. Empty before READY.
    pub fn gateway_session_id(&self) -> Id {
        lock(&self.gateway.resume).session_id.as_str().into()
    }

    /// Whether a saved sign-in should be forgotten after `error` ended [`Session::listen`].
    pub fn should_clear_token(&self, error: Option<GatewayError>) -> bool {
        self.rejection().is_some()
            || matches!(error, Some(GatewayError::Closed(code)) if !can_retry(code))
    }

    /// Connects and stays connected until the session is closed (`Ok`), Discord rejects the
    /// session, including on a REST request (`Err(Rejected)`), or a failure that
    /// must not be retried. A failure before the first READY is returned, not retried.
    pub async fn listen(&self, events: EventSender) -> Result<(), GatewayError> {
        if self.gateway.listening.swap(true, Ordering::AcqRel) {
            return Err(GatewayError::AlreadyListening);
        }
        let _listening = Listening(self);
        let result = self.keep_listening(events).await;
        if result.is_err() {
            diag::record(Event::GatewayStopped);
        }
        result
    }

    async fn keep_listening(&self, events: EventSender) -> Result<(), GatewayError> {
        let mut failures = 0u32;
        while !self.ended() {
            let before = self.gateway.connected.load(Ordering::Relaxed);
            let resume_url = lock(&self.gateway.resume).url.clone();
            let error = match self.connect_once(&events).await {
                Ok(()) => break,
                Err(error) => error,
            };
            let connected = self.gateway.connected.load(Ordering::Relaxed);
            if connected == before && resume_url.is_some() {
                self.resume_url_failed();
            }
            if let Some(event) = logged(error) {
                diag::record(event);
            }
            let mut status = 0;
            match error {
                GatewayError::Closed(code) => {
                    status = code;
                    if code == 4004 {
                        self.reject(Rejection::SessionExpired);
                    }
                    if !can_retry(code) || connected == 0 {
                        return Err(error);
                    }
                    // A normal close may still be resumable; op 9 says when it is not.
                    if matches!(code, 4003 | 4007 | 4009) {
                        self.forget_resume();
                    }
                }
                GatewayError::Rejected(_)
                | GatewayError::AccountMismatch
                | GatewayError::ConsumerGone => return Err(error),
                _ if connected == 0 && !self.ended() => return Err(error),
                _ => {}
            }
            if self.ended() {
                break;
            }
            if !self.gateway.auto_reconnect.load(Ordering::Relaxed) {
                return Err(GatewayError::Paused);
            }
            if connected != before {
                failures = 0;
            }
            let seconds = backoff_seconds(
                status,
                !lock(&self.gateway.resume).session_id.is_empty(),
                failures,
            );
            failures = failures.saturating_add(1);
            diag::record(Event::GatewayBackoff { seconds });
            let mut notice = Some(GatewayEvent {
                kind: "RECONNECTING".into(),
                data: Arc::new(json!({"seconds": seconds})),
            });
            let delay = Duration::from_secs(seconds)
                + Duration::from_secs_f64(rand::thread_rng().r#gen::<f64>());
            tokio::select! {
                () = self.stop.cancelled() => break,
                sent = events.push(&mut notice) => if !sent { return Err(GatewayError::ConsumerGone) },
            }
            tokio::select! {
                () = self.stop.cancelled() => break,
                () = tokio::time::sleep(delay) => {}
            }
        }
        self.rejection()
            .map_or(Ok(()), |why| Err(GatewayError::Rejected(why)))
    }

    fn forget_resume(&self) {
        *lock(&self.gateway.resume) = Resume::default();
    }

    /// The session can be resumed through any gateway; the saved one may be gone.
    fn resume_url_failed(&self) {
        let mut resume = lock(&self.gateway.resume);
        resume.url_failures += 1;
        if resume.url_failures >= RESUME_URL_ATTEMPTS {
            resume.url = None;
            resume.url_failures = 0;
        }
    }

    async fn connect_once(&self, events: &EventSender) -> Result<(), GatewayError> {
        let url = lock(&self.gateway.resume)
            .url
            .clone()
            .unwrap_or_else(|| DEFAULT_GATEWAY.into());
        let connect =
            self.transports
                .sockets
                .connect(&url, self.identity.socket_headers(), MAX_FRAME);
        let socket = tokio::select! {
            () = self.stop.cancelled() => return Ok(()),
            socket = timeout(CONNECT_TIMEOUT, connect) => socket.map_err(|_| GatewayError::Timeout)?.map_err(|_| GatewayError::Connect)?,
        };
        self.run_gateway(socket, events, None).await
    }

    /// Runs one connection. `Ok` means the session was closed.
    pub(crate) async fn run_gateway(
        &self,
        socket: Socket,
        events: &EventSender,
        first_heartbeat: Option<Duration>,
    ) -> Result<(), GatewayError> {
        let mut teardown = Teardown {
            session: self,
            contact: (SystemTime::now(), Instant::now()),
            quiet: HELLO_TIMEOUT,
        };
        tokio::select! {
            () = self.stop.cancelled() => Ok(()),
            result = self.drive(socket, events, first_heartbeat, &mut teardown) => result,
        }
    }

    async fn drive(
        &self,
        mut socket: Socket,
        events: &EventSender,
        first_heartbeat: Option<Duration>,
        teardown: &mut Teardown<'_>,
    ) -> Result<(), GatewayError> {
        let hello = timeout(HELLO_TIMEOUT, socket.receiver.receive())
            .await
            .map_err(|_| GatewayError::Timeout)?;
        let hello = parse(hello.map_err(transport_error)?)?;
        let interval = hello.field("d").int("heartbeat_interval").unwrap_or(0);
        if hello.int("op") != Some(10) || !(1000..=180_000).contains(&interval) {
            return Err(GatewayError::Protocol);
        }
        let sink: Sink = Arc::new(tokio::sync::Mutex::new(socket.sender));
        write(&sink, Frame::Text(self.login().to_string())).await?;
        let interval = Duration::from_millis(interval.unsigned_abs());
        teardown.quiet = interval * 2;
        let first =
            first_heartbeat.unwrap_or_else(|| interval.mul_f64(rand::thread_rng().r#gen::<f64>()));
        let mut link = Connection {
            sink,
            receiver: socket.receiver,
            interval,
            pending: None,
            ready_deadline: Some(Instant::now() + READY_TIMEOUT),
            awaiting_ack: false,
        };
        let mut beat = Instant::now() + first;
        loop {
            let ready = link.ready_deadline.unwrap_or(beat);
            tokio::select! {
                biased;
                () = sleep_until(beat) => {
                    // After a stall or sleep the ACK may already be here, unread.
                    let more = self.read_buffered(&mut link, events).await?;
                    // While the consumer is behind, the ACK may be sitting unread.
                    if link.awaiting_ack && link.pending.is_none() && !more {
                        diag::record(Event::GatewayHeartbeatTimeout);
                        return Err(GatewayError::Timeout);
                    }
                    self.heartbeat(&link.sink).await?;
                    link.awaiting_ack = true;
                    beat = Instant::now() + link.interval;
                }
                () = sleep_until(ready), if link.ready_deadline.is_some() => return Err(GatewayError::Timeout),
                sent = events.push(&mut link.pending), if link.pending.is_some() => {
                    if !sent {
                        return Err(GatewayError::ConsumerGone);
                    }
                }
                frame = link.receiver.receive(), if link.pending.is_none() => {
                    let packet = parse(frame.map_err(transport_error)?)?;
                    self.packet(packet, &mut link, events).await?;
                    teardown.contact = (SystemTime::now(), Instant::now());
                }
            }
        }
    }

    /// Handles what the socket already holds while an ACK is missing, without waiting.
    /// Bounded, so a flood cannot hold up the heartbeat: `true` if it stopped there.
    async fn read_buffered(
        &self,
        link: &mut Connection,
        events: &EventSender,
    ) -> Result<bool, GatewayError> {
        for _ in 0..BUFFERED {
            if !link.awaiting_ack || link.pending.is_some() {
                return Ok(false);
            }
            let receive = tokio::task::unconstrained(link.receiver.receive());
            let Some(frame) = receive.now_or_never() else {
                return Ok(false);
            };
            let packet = parse(frame.map_err(transport_error)?)?;
            self.packet(packet, link, events).await?;
        }
        Ok(link.awaiting_ack)
    }

    /// Identify, or Resume when there is a session to resume.
    fn login(&self) -> Value {
        {
            let resume = lock(&self.gateway.resume);
            if let Some(sequence) = resume.sequence
                && !resume.session_id.is_empty()
            {
                diag::record(Event::GatewayLogin { resume: true });
                return json!({"op": 6, "d": {"token": self.token().expose(), "session_id": resume.session_id, "seq": sequence}});
            }
        }
        diag::record(Event::GatewayLogin { resume: false });
        // Best effort: Identify never waits for it.
        if self.gateway.refresh_build_number.load(Ordering::Relaxed) {
            drop(
                self.identity
                    .start_build_refresh(self.transports.http.clone()),
            );
        }
        let status = *lock(&self.gateway.initial_status);
        let activities = if status == UserStatus::Invisible {
            Vec::new()
        } else {
            lock(&self.gateway.initial_activities).clone()
        };
        *lock(&self.gateway.identified_presence) = Some((status, activities.clone()));
        let properties = IdentifyProperties {
            base: self.identity.properties(),
            is_fast_connect: false,
            gateway_connect_reasons: "AppSkeleton",
        };
        json!({"op": 2, "d": {
            "token": self.token().expose(),
            "capabilities": USER_CAPABILITIES,
            "properties": properties,
            "presence": {"since": null, "activities": activities, "status": status.wire(), "afk": status == UserStatus::Idle},
            "compress": false,
            "client_state": {"guild_versions": {}},
        }})
    }

    async fn heartbeat(&self, sink: &Sink) -> Result<(), GatewayError> {
        let sequence = lock(&self.gateway.resume).sequence;
        write(
            sink,
            Frame::Text(json!({"op": 1, "d": sequence}).to_string()),
        )
        .await
    }

    async fn packet(
        &self,
        mut packet: Value,
        link: &mut Connection,
        events: &EventSender,
    ) -> Result<(), GatewayError> {
        let data = packet.get_mut("d").map(Value::take).unwrap_or_default();
        match packet.int("op") {
            Some(0) => {
                if let Some(sequence) = packet.int("s") {
                    lock(&self.gateway.resume).sequence = Some(sequence);
                }
                let kind = packet.str_("t");
                let data = Arc::new(data);
                if kind == "READY" {
                    if let Some(expected) = self.self_id()
                        && data.field("user").str_("id") != &*expected
                    {
                        return Err(GatewayError::AccountMismatch);
                    }
                    let mut resume = lock(&self.gateway.resume);
                    data.str_("session_id").clone_into(&mut resume.session_id);
                    resume.url = Some(resume_url(data.str_("resume_gateway_url")));
                    resume.url_failures = 0;
                }
                if VOICE.contains(&kind)
                    && let Some(hook) = self.voice_hook()
                {
                    hook.dispatch(kind, &data);
                }
                let ready = matches!(kind, "READY" | "RESUMED");
                if ready {
                    diag::record(if kind == "READY" {
                        Event::GatewayReady
                    } else {
                        Event::GatewayResumed
                    });
                    // A resumed session may still have the previous ranges while the UI
                    // dropped its rows.
                    let range = lock(&self.gateway.member_range).take();
                    if kind == "RESUMED"
                        && let Some(range) = range
                    {
                        let payload = commands::subscription_payload(None, Some(&range));
                        write(&link.sink, Frame::Text(payload.to_string())).await?;
                    }
                    link.ready_deadline = None;
                    self.gateway.connected.fetch_add(1, Ordering::Relaxed);
                    *lock(&self.gateway.live) = Some(link.sink.clone());
                }
                if ready || FORWARDED.contains(&kind) {
                    link.pending = Some(GatewayEvent {
                        kind: kind.into(),
                        data,
                    });
                    match events.try_push(&mut link.pending) {
                        Push::Closed => return Err(GatewayError::ConsumerGone),
                        Push::Done | Push::Full => {}
                    }
                }
            }
            Some(1) => self.heartbeat(&link.sink).await?,
            Some(7) => {
                diag::record(Event::GatewayReconnectRequested);
                return Err(GatewayError::Reconnect);
            }
            Some(9) => {
                diag::record(Event::GatewayInvalidSession {
                    resumable: data.as_bool() == Some(true),
                });
                if self.gateway.connected.load(Ordering::Relaxed) == 0 {
                    self.reject(Rejection::SessionExpired);
                    return Err(GatewayError::Rejected(Rejection::SessionExpired));
                }
                if data.as_bool() != Some(true) {
                    self.forget_resume();
                }
                return Err(GatewayError::Reconnect);
            }
            Some(11) => link.awaiting_ack = false,
            _ => {}
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
