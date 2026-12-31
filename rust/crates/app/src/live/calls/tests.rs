//! Calls through the real `Store` and bridge, with an in-memory gateway, fake devices,
//! silent cues and a voice connector that never opens.

use super::*;
use crate::calls::CallCenter;
use crate::store::Store;
use aaacord_net::secret::Secret;
use aaacord_net::transport::{
    BoxFuture, Headers, HttpRequest, HttpResponse, HttpTransport, Socket, SocketReceiver,
    SocketSender, SocketTransport, TransportError, Transports,
};
use aaacord_session::calls::contract::{CallSnapshot, CallTarget, Levels, StartOptions};
use aaacord_session::calls::{CuePlayer, KeyState, SessionSignal};
use aaacord_types::UserStatus;
use aaacord_types::media::{
    Capture, CaptureEnded, CaptureOptions, CaptureSource, EncoderSettings, MediaError, Picture,
    PictureSink, ScreenCapture, SoundSink, VideoCodecs, VideoDecoder, VideoEncoder,
};
use aaacord_voice::audio::MicMode;
use aaacord_voice::cues::Sound;
use aaacord_voice::dave::{DLL_SHA256, Dave};
use aaacord_voice::devices::fake::FakeDevices;
use aaacord_voice::transport::{Connector, Opening, Udp};
use gpui::{AppContext as _, Entity, TestAppContext};
use serde_json::{Value, json};
use std::sync::OnceLock;
use std::time::{Duration, Instant};

const ME: &str = "101";
const PEER: &str = "102";
const OTHER_ME: &str = "201";
const GUILD: &str = "100";
const ROOM: &str = "12345";
const DM: &str = "555";

// --- Gateway and REST -------------------------------------------------------------------

struct Http;

impl HttpTransport for Http {
    fn send(
        &self,
        _request: HttpRequest,
        _max_response: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(async {
            Ok(HttpResponse {
                status: 200,
                headers: Headers::new(),
                body: b"{}".to_vec(),
            })
        })
    }
}

type GatewayFrame = aaacord_net::transport::Frame;

struct Connection {
    to_client: mpsc::UnboundedSender<GatewayFrame>,
    sent: Arc<Mutex<Vec<Value>>>,
    sequence: usize,
}

/// The main gateway: each connection is greeted with `HELLO` and the next queued `READY`.
#[derive(Default)]
struct Wire {
    connections: Mutex<Vec<Connection>>,
    accounts: Mutex<VecDeque<Value>>,
}

impl Wire {
    fn count(&self) -> usize {
        lock(&self.connections).len()
    }

    fn push(&self, connection: usize, kind: &str, data: Value) {
        let mut connections = lock(&self.connections);
        let connection = &mut connections[connection];
        connection.sequence += 1;
        let frame = json!({ "op": 0, "t": kind, "s": connection.sequence, "d": data });
        let _ = connection
            .to_client
            .send(GatewayFrame::Text(frame.to_string()));
    }

    fn close(&self, connection: usize, code: u16) {
        let _ = lock(&self.connections)[connection]
            .to_client
            .send(GatewayFrame::Close(code));
    }

    /// The `d` of every voice state update (opcode 4) a connection sent.
    fn voice_states(&self, connection: usize) -> Vec<Value> {
        let Some(sent) = lock(&self.connections)
            .get(connection)
            .map(|c| c.sent.clone())
        else {
            return Vec::new();
        };
        lock(&sent)
            .iter()
            .filter(|frame| frame["op"] == 4)
            .map(|frame| frame["d"].clone())
            .collect()
    }
}

struct Outbound(Arc<Mutex<Vec<Value>>>);

impl SocketSender for Outbound {
    fn send(&mut self, frame: GatewayFrame) -> BoxFuture<'_, Result<(), TransportError>> {
        if let GatewayFrame::Text(text) = frame
            && let Ok(value) = serde_json::from_str(&text)
        {
            lock(&self.0).push(value);
        }
        Box::pin(async { Ok(()) })
    }
}

struct Inbound(mpsc::UnboundedReceiver<GatewayFrame>);

impl SocketReceiver for Inbound {
    fn receive(&mut self) -> BoxFuture<'_, Result<GatewayFrame, TransportError>> {
        Box::pin(async move { self.0.recv().await.ok_or(TransportError::Io) })
    }
}

struct Sockets(Arc<Wire>);

impl SocketTransport for Sockets {
    fn connect<'a>(
        &'a self,
        _url: &'a str,
        _headers: Headers,
        _max_message: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        Box::pin(async move {
            let account = lock(&self.0.accounts)
                .pop_front()
                .ok_or(TransportError::Connect)?;
            let (to_client, incoming) = mpsc::unbounded_channel();
            let sent = Arc::new(Mutex::new(Vec::new()));
            let hello = json!({ "op": 10, "d": { "heartbeat_interval": 45000 } });
            let ready = json!({ "op": 0, "t": "READY", "s": 1, "d": account });
            let _ = to_client.send(GatewayFrame::Text(hello.to_string()));
            let _ = to_client.send(GatewayFrame::Text(ready.to_string()));
            lock(&self.0.connections).push(Connection {
                to_client,
                sent: sent.clone(),
                sequence: 1,
            });
            Ok(Socket {
                sender: Box::new(Outbound(sent)),
                receiver: Box::new(Inbound(incoming)),
            })
        })
    }
}

fn ready(me: &str, voice_states: bool) -> Value {
    // View, send, read history, connect and speak.
    let everyone = (1024 | 2048 | 65536 | 1_048_576 | 2_097_152).to_string();
    let mut guild = json!({
        "id": GUILD,
        "properties": { "name": "Guild", "owner_id": PEER },
        "roles": [{ "id": GUILD, "name": "@everyone", "position": 0, "permissions": everyone }],
        "channels": [
            { "id": "300", "type": 0, "name": "general", "position": 0 },
            { "id": ROOM, "type": 2, "name": "lounge", "position": 1 },
        ],
    });
    if voice_states {
        guild["voice_states"] =
            json!([{ "user_id": PEER, "channel_id": ROOM, "session_id": "peer" }]);
    }
    json!({
        "session_id": format!("gateway-{me}"),
        "resume_gateway_url": "wss://gateway.discord.gg/",
        "user": { "id": me, "username": "me" },
        "users": [{ "id": PEER, "username": "peer" }],
        "private_channels": [{ "id": DM, "type": 1, "recipient_ids": [PEER] }],
        "guilds": [guild],
        "merged_members": [[{ "user_id": me, "roles": [] }, { "user_id": PEER, "roles": [] }]],
    })
}

// --- What a call touches ----------------------------------------------------------------

struct Silent;

impl CuePlayer for Silent {
    fn play(&mut self, _sound: Sound, _ring: bool) {}
    fn stop_ring(&mut self) {}
}

/// The talk key, held for as long as a test says so.
struct HeldKey;

impl KeyState for HeldKey {
    fn down(&mut self, _virtual_key: u16) -> bool {
        true
    }
}

struct NoScreen;

impl ScreenCapture for NoScreen {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        Ok(Vec::new())
    }
    fn thumbnail(&self, _source: &CaptureSource, _max: (u32, u32)) -> Option<Picture> {
        None
    }
    fn start(
        &self,
        _source: &CaptureSource,
        _options: CaptureOptions,
        _sink: PictureSink,
        _ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        Err(MediaError("No capture in tests.".into()))
    }
    fn sound(
        &self,
        _sink: SoundSink,
        _ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        Err(MediaError("No capture in tests.".into()))
    }
}

struct NoCodecs;

impl VideoCodecs for NoCodecs {
    fn encoder(&self, _settings: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
        Err(MediaError("No codecs in tests.".into()))
    }
    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError> {
        Err(MediaError("No codecs in tests.".into()))
    }
}

/// Records where a voice socket was asked for and never opens it.
struct Voices(Arc<Mutex<Vec<String>>>);

impl Connector for Voices {
    fn open(&mut self, url: &url::Url) -> Opening {
        lock(&self.0).push(url.host_str().unwrap_or_default().to_owned());
        Box::pin(std::future::pending())
    }
}

/// The pinned library from the build environment, checked before it is loaded.
fn dave() -> Dave {
    static DAVE: OnceLock<Dave> = OnceLock::new();
    DAVE.get_or_init(|| {
        #[cfg(not(target_os = "linux"))]
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tools/dave-1.3.0/bin/libdave.dll");
        #[cfg(target_os = "linux")]
        let path = std::path::PathBuf::from(
            std::env::var_os("HOUKI_DEV_LIBDAVE").expect("run the voice tests in nix develop"),
        );
        Dave::load_verified(&path, DLL_SHA256).expect("install the pinned libdave test fixture")
    })
    .clone()
}

/// What had happened by the time an engine was built.
#[derive(Debug, PartialEq)]
struct Build {
    gateway_connections: usize,
    open_microphone: Option<String>,
}

#[derive(Clone, Default)]
struct Rig {
    wire: Arc<Wire>,
    devices: FakeDevices,
    voice_hosts: Arc<Mutex<Vec<String>>>,
    builds: Arc<Mutex<Vec<Build>>>,
}

impl Rig {
    fn guard(&self) -> Arc<TransportGuard> {
        Arc::new(TransportGuard::injected(Transports {
            http: Arc::new(Http),
            sockets: Arc::new(Sockets(self.wire.clone())),
        }))
    }

    fn factory(&self) -> CallDepsFactory {
        let rig = self.clone();
        Arc::new(move |guard, _identity, session| {
            lock(&rig.builds).push(Build {
                gateway_connections: rig.wire.count(),
                open_microphone: rig.devices.mic(),
            });
            let hosts = rig.voice_hosts.clone();
            CallDeps {
                guard,
                connector: Box::new(move || Box::new(Voices(hosts.clone()))),
                datagrams: Box::new(|| Box::new(Udp::default())),
                devices: Arc::new(rig.devices.clone()),
                dave: Box::new(|| Ok(dave())),
                keys: Box::new(HeldKey),
                cues: Box::new(Silent),
                capture: Arc::new(NoScreen),
                codecs: Arc::new(NoCodecs),
                signal: Arc::new(SessionSignal(session)),
            }
        })
    }

    fn store(
        &self,
        settings: Settings,
        path: Option<std::path::PathBuf>,
        cx: &mut TestAppContext,
    ) -> Entity<Store> {
        let (guard, factory) = (self.guard(), self.factory());
        cx.new(|_| Store::live_with_calls(settings, path, guard, None, factory))
    }

    /// A store with the call center attached, as the shell leaves it before sign-in.
    fn open(&self, cx: &mut TestAppContext) -> (Entity<Store>, Entity<CallCenter>) {
        let store = self.store(Settings::default(), None, cx);
        let center = attach(&store, cx);
        (store, center)
    }

    fn sign_in(&self, store: &Entity<Store>, me: &str, cx: &mut TestAppContext) {
        lock(&self.wire.accounts).push_back(ready(me, true));
        let id = Some(me.to_owned());
        store.update(cx, |store, cx| {
            store
                .live_connect(Secret::new("synthetic"), "Me", id, cx)
                .expect("injected transports");
        });
    }

    /// The server's side of a guild join: our voice state and where to connect.
    fn answer_join(&self, connection: usize, me: &str) {
        self.wire.push(
            connection,
            "VOICE_STATE_UPDATE",
            json!({ "guild_id": GUILD, "channel_id": ROOM, "user_id": me, "session_id": "mine" }),
        );
        self.wire.push(
            connection,
            "VOICE_SERVER_UPDATE",
            json!({ "guild_id": GUILD, "token": "fixture", "endpoint": "example.discord.media" }),
        );
    }
}

fn attach(store: &Entity<Store>, cx: &mut TestAppContext) -> Entity<CallCenter> {
    let center = cx.new(|_| CallCenter::default());
    let given = center.clone();
    store.update(cx, |store, cx| store.attach_calls(given, cx));
    center
}

fn pump(
    store: &Entity<Store>,
    cx: &mut TestAppContext,
    what: &str,
    mut done: impl FnMut(&mut TestAppContext) -> bool,
) {
    let deadline = Instant::now() + Duration::from_secs(20);
    loop {
        store.update(cx, |store, cx| store.drain_bridge_events(cx));
        cx.run_until_parked();
        if done(cx) {
            return;
        }
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

/// Keeps taking events for a while, for things that must not happen.
fn linger(store: &Entity<Store>, cx: &mut TestAppContext) {
    let until = Instant::now() + Duration::from_millis(200);
    pump(store, cx, "time to pass", |_| Instant::now() >= until);
}

fn snapshot(center: &Entity<CallCenter>, cx: &mut TestAppContext) -> Arc<CallSnapshot> {
    center.read_with(cx, |center, _| center.snapshot().clone())
}

fn send(center: &Entity<CallCenter>, command: CallCmd, cx: &mut TestAppContext) {
    assert!(center.update(cx, |center, _| center.send(command)));
}

fn join(target: CallTarget) -> CallCmd {
    CallCmd::Join {
        target,
        options: StartOptions {
            muted: false,
            deafened: false,
            watch: false,
            can_speak: true,
        },
    }
}

fn lounge() -> CallTarget {
    CallTarget::Guild {
        guild: GUILD.into(),
        channel: ROOM.into(),
    }
}

fn available(center: &Entity<CallCenter>, me: &str, cx: &mut TestAppContext) -> bool {
    center.read_with(cx, |c, _| c.available() && &**c.self_id() == me)
}

/// Signed in as `me` with the engine connected to the call center.
fn online(
    rig: &Rig,
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    me: &str,
    cx: &mut TestAppContext,
) {
    rig.sign_in(store, me, cx);
    pump(store, cx, "the engine", |cx| available(center, me, cx));
}

/// In the guild voice channel, up to the point where the voice socket is being opened.
fn in_lounge(
    rig: &Rig,
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    connection: usize,
    me: &str,
    cx: &mut TestAppContext,
) {
    let sockets = lock(&rig.voice_hosts).len();
    send(center, join(lounge()), cx);
    pump(store, cx, "the join to be written", |_| {
        rig.wire
            .voice_states(connection)
            .iter()
            .any(|state| state["channel_id"] == ROOM)
    });
    rig.answer_join(connection, me);
    pump(store, cx, "the voice socket", |_| {
        lock(&rig.voice_hosts).len() > sockets
    });
    pump(store, cx, "the call to show", |cx| {
        snapshot(center, cx).call.is_some()
    });
}

fn ring(rig: &Rig, connection: usize) {
    rig.wire.push(
        connection,
        "CALL_CREATE",
        json!({
            "channel_id": DM,
            "ringing": [ME],
            "voice_states": [{ "user_id": PEER, "channel_id": DM, "session_id": "peer" }],
        }),
    );
}

// --- Tests ------------------------------------------------------------------------------

#[gpui::test]
fn one_engine_is_hooked_up_before_the_gateway_runs_and_sees_events_in_order(
    cx: &mut TestAppContext,
) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    // Nothing was awaited between connecting and installing the engine and its hook.
    assert_eq!(
        *lock(&rig.builds),
        [Build {
            gateway_connections: 0,
            open_microphone: None,
        }]
    );

    // Only an engine that saw READY first knows the DM and who we are.
    ring(&rig, 0);
    pump(&store, cx, "the ring", |cx| {
        snapshot(&center, cx).incoming.as_deref() == Some(DM)
    });

    // The voice server update only reaches the engine through the hook.
    in_lounge(&rig, &store, &center, 0, ME, cx);
    assert_eq!(*lock(&rig.voice_hosts), ["example.discord.media"]);
    assert_eq!(lock(&rig.builds).len(), 1);
}

#[gpui::test]
fn switching_accounts_leaves_the_call_before_the_next_account_connects(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    in_lounge(&rig, &store, &center, 0, ME, cx);

    lock(&rig.wire.accounts).push_back(ready(OTHER_ME, true));
    store.update(cx, |store, cx| {
        store
            .live_switch_account(
                Secret::new("synthetic"),
                "Other",
                Some(OTHER_ME.to_owned()),
                cx,
            )
            .expect("injected transports");
    });
    assert!(!center.read_with(cx, |c, _| c.available()));
    pump(&store, cx, "the next account", |cx| {
        available(&center, OTHER_ME, cx)
    });

    let states = rig.wire.voice_states(0);
    assert!(states.last().is_some_and(|s| s["channel_id"].is_null()));
    // The next engine was built before the next gateway existed.
    assert_eq!(lock(&rig.builds)[1].gateway_connections, 1);
    assert!(snapshot(&center, cx).call.is_none());
    assert!(rig.wire.voice_states(1).is_empty());
}

/// Joins the local rehearsal, unmutes, focuses, and holds the talk key so the mic opens.
fn open_local_mic(
    rig: &Rig,
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    cx: &mut TestAppContext,
) {
    store.update(cx, |store, _| store.set_call_focus(true));
    send(center, join(CallTarget::Local), cx);
    send(center, CallCmd::Mute(false), cx);
    send(center, CallCmd::Talk(true), cx);
    pump(store, cx, "the call and microphone", |cx| {
        rig.devices.mic().is_some() && snapshot(center, cx).call.is_some()
    });
}

#[gpui::test]
fn the_previous_calls_devices_are_closed_before_the_next_engine_exists(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    open_local_mic(&rig, &store, &center, cx);

    lock(&rig.wire.accounts).push_back(ready(OTHER_ME, true));
    store.update(cx, |store, cx| {
        store
            .live_switch_account(
                Secret::new("synthetic"),
                "Other",
                Some(OTHER_ME.to_owned()),
                cx,
            )
            .expect("injected transports");
    });
    pump(&store, cx, "the next account", |cx| {
        available(&center, OTHER_ME, cx)
    });

    assert_eq!(lock(&rig.builds)[1].open_microphone, None);
    assert_eq!((rig.devices.mic(), rig.devices.output()), (None, None));
}

#[gpui::test]
fn a_rejected_session_closes_the_call_and_its_devices(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    open_local_mic(&rig, &store, &center, cx);

    rig.wire.close(0, 4004);
    pump(&store, cx, "the rejection", |cx| {
        store.read_with(cx, |s, _| s.live().rejected_reason.is_some())
            && !center.read_with(cx, |c, _| c.available())
    });
    pump(&store, cx, "the devices to close", |_| {
        (rig.devices.mic(), rig.devices.output()) == (None, None)
    });
    assert!(snapshot(&center, cx).call.is_none());
    linger(&store, cx);
    assert!(!store.read_with(cx, |s, _| s.bridge().has_active_timer()));
}

#[gpui::test]
fn signing_out_disconnects_the_call_center_at_once(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    open_local_mic(&rig, &store, &center, cx);

    store.update(cx, |store, cx| store.live_disconnect(cx));
    assert!(!center.read_with(cx, |c, _| c.available()));
    pump(&store, cx, "the devices to close", |_| {
        (rig.devices.mic(), rig.devices.output()) == (None, None)
    });
    linger(&store, cx);
    assert!(!center.read_with(cx, |c, _| c.available()));
}

#[gpui::test]
fn mixer_volumes_are_saved_and_survive_later_preference_changes(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let path =
        std::env::temp_dir().join(format!("aaacord-call-volumes-{}.json", std::process::id()));
    let store = rig.store(Settings::default(), Some(path.clone()), cx);
    let center = attach(&store, cx);
    online(&rig, &store, &center, ME, cx);
    in_lounge(&rig, &store, &center, 0, ME, cx);
    let volume = |cx: &mut TestAppContext| {
        snapshot(&center, cx).call.as_ref().and_then(|call| {
            call.participants
                .iter()
                .find(|p| &*p.id == PEER)
                .map(|p| p.volume)
        })
    };
    pump(&store, cx, "the peer", |cx| volume(cx) == Some(100));

    // As the mixer does it: the layout first, then the engine.
    store.update(cx, |store, cx| {
        store.edit([], cx, |_, layout| {
            layout.volumes.insert(PEER.into(), 150);
        });
        assert!(store.has_pending_save());
    });
    send(
        &center,
        CallCmd::Volume {
            user: PEER.into(),
            percent: 150,
        },
        cx,
    );
    pump(&store, cx, "the volume", |cx| volume(cx) == Some(150));

    // A later settings message rebuilds everything from the actor's copy of the layout.
    store.update(cx, |store, cx| {
        store.live_set_presence(UserStatus::DoNotDisturb, cx)
    });
    linger(&store, cx);
    assert_eq!(volume(cx), Some(150));

    store.update(cx, |store, _| store.save_now().expect("temp file"));
    let saved = Settings::read(&path).expect("saved settings");
    let _ = std::fs::remove_file(&path);
    assert_eq!(saved.profiles[ME].volumes.get(PEER), Some(&150));
}

#[gpui::test]
fn lost_permission_and_a_removed_channel_end_the_call(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    in_lounge(&rig, &store, &center, 0, ME, cx);
    let channel = |deny: u64| {
        json!({
            "id": ROOM, "guild_id": GUILD, "type": 2, "name": "lounge", "position": 1,
            "permission_overwrites": [
                { "id": GUILD, "type": 0, "allow": "0", "deny": deny.to_string() },
            ],
        })
    };

    // Connect is denied.
    rig.wire.push(0, "CHANNEL_UPDATE", channel(1_048_576));
    pump(&store, cx, "the call to end", |cx| {
        snapshot(&center, cx).call.is_none()
    });
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.live().last_notice,
            Some(("Voice permissions changed. Audio stopped.".to_owned(), true))
        );
    });

    rig.wire.push(0, "CHANNEL_UPDATE", channel(0));
    linger(&store, cx);
    send(&center, join(lounge()), cx);
    pump(&store, cx, "the second call", |cx| {
        snapshot(&center, cx).call.is_some()
    });
    rig.wire.push(0, "CHANNEL_DELETE", channel(0));
    pump(&store, cx, "the channel to go", |cx| {
        snapshot(&center, cx).call.is_none()
    });
}

#[gpui::test]
fn focus_reaches_the_engine_in_order_with_talk_commands(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let mut settings = Settings::default();
    settings.audio.mode = MicMode::PushToTalk;
    let store = rig.store(settings, None, cx);
    let center = attach(&store, cx);
    // Focused before there is an engine: the next one is told.
    store.update(cx, |store, _| store.set_call_focus(true));
    online(&rig, &store, &center, ME, cx);
    send(&center, join(CallTarget::Local), cx);
    send(&center, CallCmd::Mute(false), cx);
    pump(&store, cx, "the call", |cx| {
        snapshot(&center, cx).call.is_some()
    });
    let speaking = |cx: &mut TestAppContext| {
        snapshot(&center, cx)
            .call
            .as_ref()
            .is_some_and(|c| c.speaking)
    };

    send(&center, CallCmd::Talk(true), cx);
    pump(&store, cx, "talking", speaking);
    store.update(cx, |store, _| store.set_call_focus(false));
    pump(&store, cx, "the release on blur", |cx| !speaking(cx));
    send(&center, CallCmd::Talk(true), cx);
    linger(&store, cx);
    assert!(!speaking(cx), "unfocused talk keys are ignored");
    store.update(cx, |store, _| store.set_call_focus(true));
    send(&center, CallCmd::Talk(true), cx);
    pump(&store, cx, "talking again", speaking);
}

#[gpui::test]
fn a_slow_ui_finds_one_wake_with_the_newest_levels(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    center.update(cx, |center, _| center.watch_meters(true));
    send(&center, join(CallTarget::Local), cx);
    pump(&store, cx, "the call", |cx| {
        snapshot(&center, cx).call.is_some()
    });

    // Several meter readings arrive while nothing is taken.
    std::thread::sleep(Duration::from_millis(600));
    let feeds: Vec<Arc<CallFeed>> = store.update(cx, |store, _| {
        std::iter::from_fn(|| store.bridge_mut().try_recv())
            .filter_map(|event| match event {
                BridgeEvent::CallUpdates(feed) => Some(feed),
                _ => None,
            })
            .collect()
    });
    assert_eq!(feeds.len(), 1);
    let levels = feeds[0]
        .take()
        .into_iter()
        .filter(|u| matches!(u, CallUpdate::Levels(_)))
        .count();
    assert_eq!(levels, 1);
}

#[test]
fn the_feed_keeps_the_newest_picture_and_levels_and_every_other_update_in_order() {
    let feed = CallFeed::default();
    let picture = |shade: u8| Picture::new(1, 1, vec![shade; 4]).expect("one pixel");
    let watched = |owner: &str, shade| CallUpdate::WatchedPicture {
        owner: owner.into(),
        picture: picture(shade),
    };
    let levels = |microphone| {
        CallUpdate::Levels(Levels {
            microphone,
            ..Levels::default()
        })
    };
    let wakes = [
        feed.push(CallUpdate::Notice("first".into())),
        feed.push(watched("a", 1)),
        feed.push(watched("b", 4)),
        feed.push(levels(1)),
        feed.push(CallUpdate::SharedPicture(picture(2))),
        feed.push(CallUpdate::Snapshot(Arc::default())),
        feed.push(levels(2)),
        feed.push(watched("a", 3)),
        feed.push(CallUpdate::Failed("second".into())),
        feed.push(CallUpdate::Memo {
            data: Arc::from([0u8]),
            seconds: 1.0,
            waveform: Arc::from([0u8]),
        }),
    ];
    assert_eq!(wakes.iter().filter(|&&wake| wake).count(), 1);
    assert!(wakes[0]);

    let kept: Vec<String> = feed
        .take()
        .iter()
        .map(|update| match update {
            CallUpdate::Notice(text) => format!("notice {text}"),
            CallUpdate::Failed(text) => format!("failed {text}"),
            CallUpdate::WatchedPicture { owner, picture } => {
                format!("watched {owner} {}", picture.bgra()[0])
            }
            CallUpdate::SharedPicture(p) => format!("shared {}", p.bgra()[0]),
            CallUpdate::Levels(l) => format!("levels {}", l.microphone),
            CallUpdate::Snapshot(_) => "snapshot".into(),
            CallUpdate::Memo { .. } => "memo".into(),
            _ => "other".into(),
        })
        .collect();
    assert_eq!(
        kept,
        [
            "notice first",
            "watched b 4",
            "shared 2",
            "snapshot",
            "levels 2",
            "watched a 3",
            "failed second",
            "memo",
        ]
    );
    // Taken, so the next one wakes again.
    assert!(feed.push(levels(3)));
}

#[gpui::test]
fn an_idle_account_arms_no_timer_and_wakes_nothing(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    linger(&store, cx);
    assert!(!store.read_with(cx, |s, _| s.bridge().has_active_timer()));
    std::thread::sleep(Duration::from_millis(300));
    assert_eq!(store.update(cx, |s, cx| s.drain_bridge_events(cx)), 0);

    // A call arms the engine's timer and leaving disarms it.
    send(&center, join(CallTarget::Local), cx);
    pump(&store, cx, "the timer", |cx| {
        store.read_with(cx, |s, _| s.bridge().has_active_timer())
    });
    send(&center, CallCmd::Leave, cx);
    pump(&store, cx, "the timer to stop", |cx| {
        !store.read_with(cx, |s, _| s.bridge().has_active_timer())
    });
}

#[gpui::test]
fn attaching_after_ready_connects_and_keeps_what_the_engine_said(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let store = rig.store(Settings::default(), None, cx);
    rig.sign_in(&store, ME, cx);
    pump(&store, cx, "ready", |cx| {
        store.read_with(cx, |s, _| s.workspace().room(ROOM).is_some())
    });
    ring(&rig, 0);
    pump(&store, cx, "the call", |cx| {
        store.read_with(cx, |s, _| {
            s.workspace().room(DM).is_some_and(|r| r.has_call)
        })
    });
    linger(&store, cx);

    let center = attach(&store, cx);
    cx.run_until_parked();
    assert!(available(&center, ME, cx));
    assert_eq!(snapshot(&center, cx).incoming.as_deref(), Some(DM));
}

#[gpui::test]
fn voice_participants_follow_the_gateway_and_start_over_on_a_new_ready(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);
    let listeners = |room: &str, cx: &mut TestAppContext| {
        store.read_with(cx, |s, _| {
            s.workspace()
                .room(room)
                .map(|r| (r.listeners.len(), r.has_call))
        })
    };
    assert_eq!(listeners(ROOM, cx), Some((1, false)));

    rig.wire.push(
        0,
        "VOICE_STATE_UPDATE",
        json!({ "guild_id": GUILD, "channel_id": null, "user_id": PEER, "session_id": "peer" }),
    );
    pump(&store, cx, "the peer to leave", |cx| {
        listeners(ROOM, cx) == Some((0, false))
    });
    rig.wire.push(
        0,
        "VOICE_STATE_UPDATE",
        json!({ "guild_id": GUILD, "channel_id": ROOM, "user_id": PEER, "session_id": "peer" }),
    );
    ring(&rig, 0);
    pump(&store, cx, "both calls", |cx| {
        listeners(ROOM, cx) == Some((1, false)) && listeners(DM, cx) == Some((1, true))
    });

    // RESUMED preserves live voice participants and private calls.
    rig.wire.push(0, "RESUMED", json!({}));
    linger(&store, cx);
    assert_eq!(listeners(ROOM, cx), Some((1, false)));
    assert_eq!(listeners(DM, cx), Some((1, true)));

    // A new READY on the same session: nobody is left over, and the call center keeps
    // the call in progress.
    send(&center, join(CallTarget::Local), cx);
    pump(&store, cx, "a call", |cx| {
        snapshot(&center, cx).call.is_some()
    });
    rig.wire.push(0, "READY", ready(ME, false));
    pump(&store, cx, "the new ready", |cx| {
        listeners(ROOM, cx) == Some((0, false)) && listeners(DM, cx) == Some((0, false))
    });
    linger(&store, cx);
    assert!(snapshot(&center, cx).call.is_some());
    assert_eq!(lock(&rig.builds).len(), 1);
}

#[gpui::test]
fn the_demo_and_an_offline_guard_build_no_engine(cx: &mut TestAppContext) {
    let demo = cx.new(|_| Store::demo(Settings::default(), None));
    let center = attach(&demo, cx);
    demo.update(cx, |store, _| store.set_call_focus(true));
    assert!(!center.read_with(cx, |c, _| c.available()));

    let rig = Rig::default();
    let (guard, factory) = (Arc::new(TransportGuard::offline()), rig.factory());
    let offline =
        cx.new(|_| Store::live_with_calls(Settings::default(), None, guard, None, factory));
    let center = attach(&offline, cx);
    offline.update(cx, |store, cx| {
        assert!(
            store
                .live_connect(Secret::new("synthetic"), "Me", None, cx)
                .is_err()
        );
        assert!(store.bridge_mut().take_event_rx().is_none(), "no thread");
    });
    assert!(!center.read_with(cx, |c, _| c.available()));
    assert!(lock(&rig.builds).is_empty());
}

#[gpui::test]
fn injected_transports_without_a_factory_get_no_engine(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let guard = rig.guard();
    assert!(default_deps(&guard).is_none());
    let store = cx.new(|_| Store::live_with_guard(Settings::default(), None, guard, None));
    let center = attach(&store, cx);
    rig.sign_in(&store, ME, cx);
    pump(&store, cx, "ready", |cx| {
        store.read_with(cx, |s, _| s.workspace().room(ROOM).is_some())
    });
    linger(&store, cx);
    assert!(!center.read_with(cx, |c, _| c.available()));
}

#[gpui::test]
fn stale_call_feed_clears_wake_flag_and_notices_reach_live_state(cx: &mut TestAppContext) {
    let rig = Rig::default();
    let (store, center) = rig.open(cx);
    online(&rig, &store, &center, ME, cx);

    let feed = CallFeed {
        epoch: 999,
        queue: Mutex::default(),
    };
    assert!(feed.push(CallUpdate::Notice("ignored stale".into())));
    store.update(cx, |store, cx| store.apply_call_updates_for_test(&feed, cx));
    // Taking cleared `waking`, so a subsequent push wakes again.
    assert!(feed.push(CallUpdate::Notice("after stale".into())));
    let _ = feed.take();

    let epoch = store.read_with(cx, |store, _| store.call_epoch().expect("linked"));
    let live_feed = CallFeed {
        epoch,
        queue: Mutex::default(),
    };
    assert!(live_feed.push(CallUpdate::Notice("Heads up.".into())));
    store.update(cx, |store, cx| {
        store.apply_call_updates_for_test(&live_feed, cx)
    });
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.live().last_notice,
            Some(("Heads up.".to_owned(), false))
        );
    });
    assert!(live_feed.push(CallUpdate::Failed("Audio failed.".into())));
    store.update(cx, |store, cx| {
        store.apply_call_updates_for_test(&live_feed, cx)
    });
    store.read_with(cx, |store, _| {
        assert_eq!(
            store.live().last_notice,
            Some(("Audio failed.".to_owned(), true))
        );
    });
}
