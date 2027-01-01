//! Fake gateway, keyboard, sounds and in-memory voice sockets, and an engine wired to
//! them.

use crate::media::{Codecs, Screen};
use crate::server::{Down, Server, VoiceServer, dave, lock};
use aaacord_net::Error;
use aaacord_net::gateway::VoiceHook;
use aaacord_net::transport::{
    BoxFuture, Headers, HttpRequest, HttpResponse, HttpTransport, Socket, SocketTransport,
    TransportError, Transports,
};
use aaacord_session::calls::contract::{
    CallCmd, CallSnapshot, CallState, CallTarget, CallUpdate, Phase, StartOptions,
};
use aaacord_session::calls::{
    CallDeps, CallEngine, CallHandle, CallSettings, CallSignal, CallUpdates, CuePlayer, KeyState,
    SignalFuture, StreamRequest,
};
use aaacord_session::transport::TransportGuard;
use aaacord_types::{GatewayEvent, Id};
use aaacord_voice::audio::MicMode;
use aaacord_voice::cues::{Cue, Sound, Source};
use aaacord_voice::devices::fake::FakeDevices;
use aaacord_voice::gateway::{SocketError, VoiceStateRequest};
use aaacord_voice::transport::{Connector, DatagramSocket, Opening, SignalMessage, SignalSocket};
use futures_util::{Sink, Stream};
use serde_json::{Value, json};
use std::io;
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::sync::mpsc;
use url::Url;

pub const GUILD: &str = "100";
pub const ROOM: &str = "12345";
pub const OTHER_ROOM: &str = "23456";
pub const DM: &str = "555";
pub const ME: &str = "101";
pub const PEER: &str = "102";

pub fn guild_room(channel: &str) -> CallTarget {
    CallTarget::Guild {
        guild: GUILD.into(),
        channel: channel.into(),
    }
}

pub fn dm() -> CallTarget {
    CallTarget::Private { channel: DM.into() }
}

pub fn options() -> StartOptions {
    StartOptions {
        muted: false,
        deafened: false,
        watch: false,
        can_speak: true,
    }
}

pub fn event(kind: &str, data: Value) -> GatewayEvent {
    GatewayEvent {
        kind: kind.into(),
        data: Arc::new(data),
    }
}

pub fn settings(mode: MicMode) -> CallSettings {
    let mut settings = CallSettings::new(&Default::default(), &Default::default());
    settings.voice.mode = mode;
    settings.voice.noise_reduction = 0;
    settings.auto_reconnect = true;
    settings
}

/// Lets every task run until idle. With paused time this is instant and deterministic.
pub async fn settle() {
    for _ in 0..5 {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}

pub async fn wait(milliseconds: u64) {
    tokio::time::sleep(Duration::from_millis(milliseconds)).await;
    settle().await;
}

// --- Gateway and REST -------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Action {
    State(VoiceStateRequest),
    Ring(Id),
    StopRinging(Id),
    Stream(StreamRequest),
}

#[derive(Default)]
pub struct FakeSignal {
    pub user: String,
    pub log: Mutex<Vec<Action>>,
    hook: Mutex<Option<Arc<dyn VoiceHook>>>,
    /// Answer joins with `VOICE_STATE_UPDATE` and `VOICE_SERVER_UPDATE`.
    pub answer: AtomicBool,
    pub refuse_state: Mutex<Option<Error>>,
    pub refuse_ring: Mutex<Option<Error>>,
    pub refuse_stop: Mutex<Option<Error>>,
    pub refuse_stream: Mutex<Option<Error>>,
    /// Leave stream requests unanswered.
    pub mute_streams: AtomicBool,
    joined: Mutex<Option<Id>>,
    /// Counts new main-gateway sessions: voice states carry the session id.
    renewed: AtomicUsize,
    /// `mute`, `deaf` and `suppress` as the server last set them.
    moderation: Mutex<serde_json::Map<String, Value>>,
}

impl FakeSignal {
    pub fn log(&self) -> Vec<Action> {
        lock(&self.log).clone()
    }

    pub fn states(&self) -> Vec<VoiceStateRequest> {
        self.log()
            .into_iter()
            .filter_map(|a| match a {
                Action::State(state) => Some(state),
                _ => None,
            })
            .collect()
    }

    pub fn rings(&self) -> usize {
        self.log()
            .iter()
            .filter(|a| matches!(a, Action::Ring(_)))
            .count()
    }

    pub fn dispatch(&self, kind: &str, data: Value) {
        let hook = lock(&self.hook).clone().expect("hook installed");
        hook.dispatch(kind, &Arc::new(data));
    }

    pub fn hook(&self) -> Arc<dyn VoiceHook> {
        lock(&self.hook).clone().expect("hook installed")
    }

    pub fn session_id(&self) -> String {
        match self.renewed.load(Ordering::SeqCst) {
            0 => format!("session-{}", self.user),
            n => format!("session-{}-{n}", self.user),
        }
    }

    /// The main gateway identified again: nothing is joined on the new session.
    pub fn renew_session(&self) {
        self.renewed.fetch_add(1, Ordering::SeqCst);
        *lock(&self.joined) = None;
    }

    /// `VOICE_SERVER_UPDATE` for a guild with any endpoint, `null` included.
    pub fn move_server(&self, guild: &str, endpoint: Value, token: &str) {
        self.dispatch(
            "VOICE_SERVER_UPDATE",
            json!({ "guild_id": guild, "token": token, "endpoint": endpoint }),
        );
    }

    /// Our own voice state as the server echoes it, with extra flags.
    pub fn own_state(&self, guild: Option<&str>, channel: Option<&str>, extra: Value) {
        let mut state = json!({
            "user_id": self.user,
            "channel_id": channel,
            "session_id": self.session_id(),
        });
        if let Some(guild) = guild {
            state["guild_id"] = guild.into();
        }
        if let Some(map) = extra.as_object() {
            for (key, value) in map {
                if matches!(key.as_str(), "mute" | "deaf" | "suppress") {
                    lock(&self.moderation).insert(key.clone(), value.clone());
                }
                state[key] = value.clone();
            }
        }
        for (key, value) in lock(&self.moderation).iter() {
            state[key] = value.clone();
        }
        self.dispatch("VOICE_STATE_UPDATE", state);
    }

    pub fn streams(&self) -> Vec<StreamRequest> {
        self.log()
            .into_iter()
            .filter_map(|a| match a {
                Action::Stream(request) => Some(request),
                _ => None,
            })
            .collect()
    }

    /// `STREAM_CREATE` and `STREAM_SERVER_UPDATE`, as the server answers opcodes 18 and 20.
    pub fn open_stream(&self, key: &str) {
        self.dispatch(
            "STREAM_CREATE",
            json!({ "stream_key": key, "rtc_server_id": "12346", "rtc_channel_id": "12347",
                "viewer_ids": [] }),
        );
        self.dispatch(
            "STREAM_SERVER_UPDATE",
            json!({ "stream_key": key, "token": "fixture", "endpoint": "stream.discord.media" }),
        );
    }

    pub fn voice_server(&self, guild: Option<&str>, channel: &str) {
        let mut server = json!({
            "token": "fixture",
            "endpoint": "example.discord.media",
        });
        match guild {
            Some(guild) => server["guild_id"] = guild.into(),
            None => server["channel_id"] = channel.into(),
        }
        self.dispatch("VOICE_SERVER_UPDATE", server);
    }
}

fn refused(slot: &Mutex<Option<Error>>) -> Result<(), Error> {
    lock(slot).clone().map_or(Ok(()), Err)
}

struct Signal(Arc<FakeSignal>);

impl CallSignal for Signal {
    fn voice_state(&self, request: VoiceStateRequest) -> SignalFuture {
        let fake = self.0.clone();
        Box::pin(async move {
            lock(&fake.log).push(Action::State(request.clone()));
            refused(&fake.refuse_state)?;
            let previous = std::mem::replace(&mut *lock(&fake.joined), request.channel.clone());
            if let Some(channel) = &request.channel
                && fake.answer.load(Ordering::SeqCst)
            {
                let guild = request.guild.as_deref();
                fake.own_state(
                    guild,
                    Some(channel),
                    json!({ "self_mute": request.self_mute, "self_deaf": request.self_deaf }),
                );
                if previous.as_ref() != Some(channel) {
                    fake.voice_server(guild, channel);
                }
            }
            Ok(())
        })
    }

    fn ring(&self, channel: Id) -> SignalFuture {
        let fake = self.0.clone();
        Box::pin(async move {
            lock(&fake.log).push(Action::Ring(channel));
            refused(&fake.refuse_ring)
        })
    }

    fn stream(&self, request: StreamRequest) -> SignalFuture {
        let fake = self.0.clone();
        Box::pin(async move {
            lock(&fake.log).push(Action::Stream(request.clone()));
            refused(&fake.refuse_stream)?;
            if fake.mute_streams.load(Ordering::SeqCst) {
                return Ok(());
            }
            match request {
                StreamRequest::Create { guild, channel } => {
                    let user = &fake.user;
                    fake.open_stream(&match guild {
                        Some(guild) => format!("guild:{guild}:{channel}:{user}"),
                        None => format!("call:{channel}:{user}"),
                    });
                }
                StreamRequest::Watch { key } => fake.open_stream(&key),
                StreamRequest::Delete { key } => fake.dispatch(
                    "STREAM_DELETE",
                    json!({ "stream_key": key, "reason": "user_requested" }),
                ),
                StreamRequest::SetPaused { .. } => {}
            }
            Ok(())
        })
    }

    fn stop_ringing(&self, channel: Id) -> SignalFuture {
        let fake = self.0.clone();
        Box::pin(async move {
            lock(&fake.log).push(Action::StopRinging(channel));
            refused(&fake.refuse_stop)
        })
    }
}

// --- Keyboard and sounds ----------------------------------------------------------------

#[derive(Clone, Default)]
pub struct Keys {
    pub down: Arc<AtomicBool>,
    pub asked: Arc<Mutex<Vec<u16>>>,
}

impl Keys {
    pub fn press(&self, down: bool) {
        self.down.store(down, Ordering::SeqCst);
    }

    pub fn polls(&self) -> usize {
        lock(&self.asked).len()
    }
}

impl KeyState for Keys {
    fn down(&mut self, virtual_key: u16) -> bool {
        lock(&self.asked).push(virtual_key);
        self.down.load(Ordering::SeqCst)
    }
}

#[derive(Clone, Default)]
pub struct Cues {
    pub played: Arc<Mutex<Vec<Cue>>>,
    pub ring_stops: Arc<AtomicUsize>,
    /// The device the latest sound was sent to.
    pub output: Arc<Mutex<String>>,
}

impl Cues {
    pub fn played(&self) -> Vec<Cue> {
        lock(&self.played).clone()
    }
}

impl CuePlayer for Cues {
    fn set_output(&mut self, device: &str) {
        device.clone_into(&mut lock(&self.output));
    }

    fn play(&mut self, sound: Sound, ring: bool) {
        let Source::Builtin(cue) = sound.source else {
            panic!("tests use built-in sounds");
        };
        assert_eq!(ring, matches!(cue, Cue::Incoming | Cue::Outgoing));
        lock(&self.played).push(cue);
    }

    fn stop_ring(&mut self) {
        self.ring_stops.fetch_add(1, Ordering::SeqCst);
    }
}

// --- In-memory voice sockets ------------------------------------------------------------

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Dialing {
    #[default]
    Connect,
    /// The handshake never finishes.
    Hang,
    Refuse,
}

#[derive(Clone, Default)]
pub struct Sockets {
    pub opened: Arc<AtomicUsize>,
    /// Live sockets and unfinished handshakes.
    pub open: Arc<AtomicUsize>,
    pub dialing: Arc<Mutex<Dialing>>,
    pub urls: Arc<Mutex<Vec<String>>>,
}

struct Open(Arc<AtomicUsize>);

impl Open {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count.clone())
    }
}

impl Drop for Open {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

struct MemoryConnector {
    server: Server,
    sockets: Sockets,
}

impl Connector for MemoryConnector {
    fn open(&mut self, url: &Url) -> Opening {
        self.sockets.opened.fetch_add(1, Ordering::SeqCst);
        lock(&self.sockets.urls).push(url.to_string());
        let open = Open::new(&self.sockets.open);
        let dialing = *lock(&self.sockets.dialing);
        let server = if url.host_str() == Some("stream.discord.media") {
            lock(&self.server).streams.clone().expect("a stream server")
        } else {
            self.server.clone()
        };
        Box::pin(async move {
            match dialing {
                Dialing::Hang => std::future::pending().await,
                Dialing::Refuse => Err(SocketError::Io),
                Dialing::Connect => {
                    let (down, messages) = mpsc::unbounded_channel();
                    let index = lock(&server).connect(down);
                    Ok(Box::new(MemorySocket {
                        server,
                        index,
                        messages,
                        _open: open,
                    }) as Box<dyn SignalSocket>)
                }
            }
        })
    }
}

struct MemorySocket {
    server: Server,
    index: usize,
    messages: mpsc::UnboundedReceiver<Down>,
    _open: Open,
}

impl Drop for MemorySocket {
    fn drop(&mut self) {
        lock(&self.server).closed(self.index);
    }
}

impl Stream for MemorySocket {
    type Item = Result<SignalMessage, SocketError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.messages.poll_recv(cx).map(|message| {
            message.map(|down| match down {
                Down::Text(text) => Ok(SignalMessage::Text(text)),
                Down::Binary(data) => Ok(SignalMessage::Binary(data)),
                Down::Close(code) => Err(SocketError::Closed(code)),
            })
        })
    }
}

impl Sink<SignalMessage> for MemorySocket {
    type Error = SocketError;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, item: SignalMessage) -> Result<(), SocketError> {
        let mut server = lock(&self.server);
        match item {
            SignalMessage::Text(text) => server.text(self.index, &text),
            SignalMessage::Binary(data) => server.binary(self.index, &data),
        }
        Ok(())
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }
}

struct MemoryDatagrams {
    server: Server,
    send: mpsc::UnboundedSender<Vec<u8>>,
    receive: mpsc::UnboundedReceiver<Vec<u8>>,
}

impl DatagramSocket for MemoryDatagrams {
    fn connect(&mut self, address: SocketAddr) -> io::Result<()> {
        assert!(address.ip().is_loopback());
        let streams = lock(&self.server).streams.clone();
        if let Some(streams) = streams
            && lock(&streams).port == address.port()
        {
            self.server = streams;
        }
        Ok(())
    }

    fn poll_send(&mut self, _: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        lock(&self.server).datagram(data, &self.send);
        Poll::Ready(Ok(data.len()))
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>> {
        match self.receive.poll_recv(cx) {
            Poll::Ready(Some(data)) => {
                buffer[..data.len()].copy_from_slice(&data);
                Poll::Ready(Ok(data.len()))
            }
            _ => Poll::Pending,
        }
    }
}

// --- Transports that must never be used -------------------------------------------------

struct NoHttp;

impl HttpTransport for NoHttp {
    fn send(
        &self,
        _: HttpRequest,
        _: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        panic!("the call engine sends no HTTP itself");
    }
}

struct NoSockets;

impl SocketTransport for NoSockets {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Headers,
        _: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        panic!("tests replace the voice connector");
    }
}

// --- A client ---------------------------------------------------------------------------

pub struct Client {
    pub calls: CallHandle,
    updates: CallUpdates,
    pub seen: Vec<CallUpdate>,
    pub devices: FakeDevices,
    pub signal: Arc<FakeSignal>,
    pub keys: Keys,
    pub cues: Cues,
    pub sockets: Sockets,
    pub screen: Screen,
    pub guard: Arc<TransportGuard>,
    pub task: tokio::task::JoinHandle<()>,
}

pub struct Setup {
    pub user: &'static str,
    pub settings: CallSettings,
    pub guard: Option<TransportGuard>,
    pub codecs: Arc<dyn aaacord_types::media::VideoCodecs>,
    /// Deliver `READY`.
    pub ready: bool,
}

impl Default for Setup {
    fn default() -> Self {
        Self {
            user: ME,
            settings: settings(MicMode::VoiceActivity),
            guard: None,
            codecs: Arc::new(Codecs),
            ready: true,
        }
    }
}

pub fn ready_payload(user: &str) -> Value {
    json!({
        "user": { "id": user },
        "private_channels": [{ "id": DM, "type": 1 }],
        "guilds": [{ "id": GUILD, "voice_states": [] }],
    })
}

/// An engine with every dependency faked, joined to `server` when it connects.
pub fn deps(server: &Server, user: &str, guard: Arc<TransportGuard>) -> (CallDeps, Parts) {
    let devices = FakeDevices::new();
    let signal = Arc::new(FakeSignal {
        user: user.into(),
        answer: AtomicBool::new(true),
        ..FakeSignal::default()
    });
    let keys = Keys::default();
    let cues = Cues::default();
    let sockets = Sockets::default();
    let screen = Screen::default();
    let (connect_server, datagram_server) = (server.clone(), server.clone());
    let connect_sockets = sockets.clone();
    let deps = CallDeps {
        guard,
        connector: Box::new(move || {
            Box::new(MemoryConnector {
                server: connect_server.clone(),
                sockets: connect_sockets.clone(),
            })
        }),
        datagrams: Box::new(move || {
            let (send, receive) = mpsc::unbounded_channel();
            Box::new(MemoryDatagrams {
                server: datagram_server.clone(),
                send,
                receive,
            })
        }),
        devices: Arc::new(devices.clone()),
        dave: Box::new(|| Ok(dave())),
        keys: Box::new(keys.clone()),
        cues: Box::new(cues.clone()),
        capture: Arc::new(screen.clone()),
        codecs: Arc::new(Codecs),
        signal: Arc::new(Signal(signal.clone())),
    };
    (
        deps,
        Parts {
            devices,
            signal,
            keys,
            cues,
            sockets,
            screen,
        },
    )
}

pub struct Parts {
    pub devices: FakeDevices,
    pub signal: Arc<FakeSignal>,
    pub keys: Keys,
    pub cues: Cues,
    pub sockets: Sockets,
    pub screen: Screen,
}

impl Client {
    pub fn start(deps: CallDeps, parts: Parts, guard: Arc<TransportGuard>, setup: Setup) -> Self {
        let (engine, calls, updates) = CallEngine::new(deps, setup.settings);
        *lock(&parts.signal.hook) = Some(calls.voice_hook());
        let task = tokio::spawn(engine.run());
        if setup.ready {
            calls.gateway(event("READY", ready_payload(setup.user)));
        }
        Self {
            calls,
            updates,
            seen: Vec::new(),
            devices: parts.devices,
            signal: parts.signal,
            keys: parts.keys,
            cues: parts.cues,
            sockets: parts.sockets,
            screen: parts.screen,
            guard,
            task,
        }
    }

    pub async fn with(server: &Server, setup: Setup) -> Self {
        let mut setup = setup;
        let guard = Arc::new(
            setup
                .guard
                .take()
                .unwrap_or_else(|| TransportGuard::injected(Transports::new(NoHttp, NoSockets))),
        );
        let (mut deps, parts) = deps(server, setup.user, guard.clone());
        deps.codecs = setup.codecs.clone();
        let client = Self::start(deps, parts, guard, setup);
        settle().await;
        client
    }

    pub async fn new(server: &Server) -> Self {
        Self::with(server, Setup::default()).await
    }

    pub async fn send(&mut self, command: CallCmd) {
        self.calls.command(command);
        settle().await;
    }

    pub async fn gateway(&mut self, kind: &str, data: Value) {
        self.calls.gateway(event(kind, data));
        settle().await;
    }

    pub async fn join(&mut self, target: CallTarget) {
        self.send(CallCmd::Join {
            target,
            options: options(),
        })
        .await;
    }

    /// Waits on updates until `done`.
    pub async fn until(&mut self, what: &str, done: impl Fn(&mut Self) -> bool) {
        loop {
            if done(self) {
                return;
            }
            match tokio::time::timeout(Duration::from_secs(10), self.updates.recv()).await {
                Ok(Some(update)) => self.seen.push(update),
                _ => panic!("{what}: {:?} {:?}", self.failures(), self.snapshot()),
            }
        }
    }

    pub fn drain(&mut self) {
        while let Ok(update) = self.updates.try_recv() {
            self.seen.push(update);
        }
    }

    pub fn snapshots(&mut self) -> Vec<Arc<CallSnapshot>> {
        self.drain();
        self.seen
            .iter()
            .filter_map(|u| match u {
                CallUpdate::Snapshot(snapshot) => Some(snapshot.clone()),
                _ => None,
            })
            .collect()
    }

    pub fn snapshot(&mut self) -> Arc<CallSnapshot> {
        self.snapshots().pop().unwrap_or_default()
    }

    pub fn call(&mut self) -> Option<CallState> {
        self.snapshot().call.clone()
    }

    pub fn phase(&mut self) -> Option<Phase> {
        self.call().map(|c| c.phase)
    }

    pub fn muted(&mut self) -> bool {
        self.call().expect("in a call").muted
    }

    pub fn failures(&mut self) -> Vec<String> {
        self.drain();
        self.seen
            .iter()
            .filter_map(|u| match u {
                CallUpdate::Failed(text) => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }

    pub fn notices(&mut self) -> Vec<String> {
        self.drain();
        self.seen
            .iter()
            .filter_map(|u| match u {
                CallUpdate::Notice(text) => Some(text.to_string()),
                _ => None,
            })
            .collect()
    }
}

/// Two engines in one guild voice channel with the encrypted group ready.
pub async fn pair(server: &Server, mine: Setup) -> (Client, Client) {
    let codecs = mine.codecs.clone();
    let mut me = Client::with(server, mine).await;
    me.join(guild_room(ROOM)).await;
    let mut peer = Client::with(
        server,
        Setup {
            user: PEER,
            codecs,
            ..Setup::default()
        },
    )
    .await;
    peer.join(guild_room(ROOM)).await;
    // The main gateway tells each about the other.
    let state = |user: &str| json!({ "guild_id": GUILD, "channel_id": ROOM, "user_id": user });
    me.signal.dispatch("VOICE_STATE_UPDATE", state(PEER));
    peer.signal.dispatch("VOICE_STATE_UPDATE", state(ME));
    wait(100).await;
    assert_eq!(me.phase(), Some(Phase::Ready), "{:?}", me.failures());
    assert_eq!(peer.phase(), Some(Phase::Ready), "{:?}", peer.failures());
    (me, peer)
}

pub fn server() -> Server {
    let streams = VoiceServer::new(12_345);
    lock(&streams).port = 55_556;
    let server = VoiceServer::new(ROOM.parse().unwrap());
    lock(&server).streams = Some(streams);
    server
}
