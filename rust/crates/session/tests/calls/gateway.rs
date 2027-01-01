//! The call engine on the real main-gateway code: in-memory sockets stand in for
//! Discord, so a connected call sees reconnects as it does in the app.

use crate::server::{Server, lock};
use crate::support::*;
use aaacord_net::gateway::{EventReceiver, event_channel};
use aaacord_net::transport::{
    BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Socket, SocketReceiver,
    SocketSender, SocketTransport, TransportError, Transports,
};
use aaacord_net::{Identity, Session, secret::Secret};
use aaacord_session::calls::contract::{CallCmd, Phase};
use aaacord_session::calls::{CallDeps, SessionSignal};
use aaacord_session::transport::TransportGuard;
use aaacord_voice::cues::Cue;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use tokio::sync::mpsc;

const GATEWAY_LOST: &str = "Disconnected. Rejoin voice to continue.";

struct NoHttp;

impl HttpTransport for NoHttp {
    fn send(
        &self,
        _: HttpRequest,
        _: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        panic!("no HTTP");
    }
}

#[derive(Clone, Default)]
struct Gateways(Arc<Mutex<VecDeque<Socket>>>);

impl SocketTransport for Gateways {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Headers,
        _: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        let next = lock(&self.0).pop_front().ok_or(TransportError::Connect);
        Box::pin(async move { next })
    }
}

struct Up(mpsc::UnboundedSender<Frame>);
struct Down(mpsc::UnboundedReceiver<Frame>);

impl SocketSender for Up {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        let sent = self.0.send(frame).map_err(|_| TransportError::Io);
        Box::pin(async move { sent })
    }
}

impl SocketReceiver for Down {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        Box::pin(async move { self.0.recv().await.ok_or(TransportError::Io) })
    }
}

/// Discord's end of one gateway connection.
struct Wire {
    down: mpsc::UnboundedSender<Frame>,
    up: mpsc::UnboundedReceiver<Frame>,
    sequence: i64,
}

impl Wire {
    fn send(&self, packet: Value) {
        let _ = self.down.send(Frame::Text(packet.to_string()));
    }

    fn dispatch(&mut self, kind: &str, data: Value) {
        self.sequence += 1;
        self.send(json!({ "op": 0, "t": kind, "s": self.sequence, "d": data }));
    }

    fn close(&self, code: u16) {
        let _ = self.down.send(Frame::Close(code));
    }

    /// What the client wrote since the last look, heartbeats aside.
    fn sent(&mut self) -> Vec<Value> {
        std::iter::from_fn(|| self.up.try_recv().ok())
            .filter_map(|frame| match frame {
                Frame::Text(text) => serde_json::from_str::<Value>(&text).ok(),
                _ => None,
            })
            .filter(|packet| packet["op"] != 1)
            .collect()
    }
}

/// The voice states among `packets`: which channel, and whether muted.
fn states(packets: &[Value]) -> Vec<(Option<&str>, bool)> {
    packets
        .iter()
        .filter(|p| p["op"] == 4)
        .map(|p| {
            let d = &p["d"];
            (d["channel_id"].as_str(), d["self_mute"] == true)
        })
        .collect()
}

fn tone() -> Vec<i16> {
    (0..960 * 5)
        .map(|i| if (i / 48) % 2 == 0 { 12_000 } else { -12_000 })
        .collect()
}

/// A client on a real gateway session, in a call with a peer.
struct Live {
    me: Client,
    peer: Client,
    server: Server,
    gateways: Gateways,
    events: EventReceiver,
    session: Arc<Session>,
}

impl Live {
    /// Queues the next gateway connection.
    fn socket(&self) -> Wire {
        let (down, receive) = mpsc::unbounded_channel();
        let (send, up) = mpsc::unbounded_channel();
        lock(&self.gateways.0).push_back(Socket {
            sender: Box::new(Up(send)),
            receiver: Box::new(Down(receive)),
        });
        let wire = Wire {
            down,
            up,
            sequence: 0,
        };
        wire.send(json!({ "op": 10, "d": { "heartbeat_interval": 150_000 } }));
        wire
    }

    /// Lets time pass and hands the engine what the gateway queued, as the app does.
    async fn pass(&mut self, milliseconds: u64) {
        for _ in 0..milliseconds.div_ceil(500) {
            wait(500).await;
            while let Some(event) = self.events.try_recv() {
                self.me.calls.gateway(event);
            }
            settle().await;
        }
    }

    fn ready(wire: &mut Wire, session: &str) {
        let mut data = ready_payload(ME);
        data["session_id"] = session.into();
        data["resume_gateway_url"] = "wss://gateway.discord.gg".into();
        wire.dispatch("READY", data);
    }

    /// Answers a join as Discord does.
    fn allocate(wire: &mut Wire, session: &str, token: &str) {
        wire.dispatch(
            "VOICE_STATE_UPDATE",
            json!({ "guild_id": GUILD, "channel_id": ROOM, "user_id": ME, "session_id": session }),
        );
        wire.dispatch(
            "VOICE_SERVER_UPDATE",
            json!({ "guild_id": GUILD, "token": token, "endpoint": "example.discord.media" }),
        );
    }

    /// Ready, both in the channel, encrypted and unmuted.
    async fn start() -> (Self, Wire) {
        let server = server();
        let gateways = Gateways::default();
        let session = Arc::new(
            Session::new(
                Secret::new("synthetic-gateway-token"),
                Transports::new(NoHttp, gateways.clone()),
                Arc::new(Identity::default()),
            )
            .unwrap(),
        );
        session.set_refresh_build_number(false);
        let (sender, events) = event_channel(64);

        let guard = Arc::new(TransportGuard::injected(Transports::new(
            NoHttp,
            gateways.clone(),
        )));
        let (mut deps, parts): (CallDeps, _) = deps(&server, ME, guard.clone());
        deps.signal = Arc::new(SessionSignal(session.clone()));
        let setup = Setup {
            ready: false,
            ..Setup::default()
        };
        let me = Client::start(deps, parts, guard, setup);
        session.set_voice_hook(Some(me.calls.voice_hook()));
        let peer = Client::with(
            &server,
            Setup {
                user: PEER,
                ..Setup::default()
            },
        )
        .await;

        let mut live = Self {
            me,
            peer,
            server,
            gateways,
            events,
            session,
        };
        let mut wire = live.socket();
        let listening = live.session.clone();
        tokio::spawn(async move { listening.listen(sender).await });
        Self::ready(&mut wire, "gateway-one");
        live.pass(500).await;
        live.me.join(guild_room(ROOM)).await;
        assert_eq!(states(&wire.sent()), [(Some(ROOM), true)]);
        Self::allocate(&mut wire, "gateway-one", "fixture");
        live.peer.join(guild_room(ROOM)).await;
        let state = |user: &str| json!({ "guild_id": GUILD, "channel_id": ROOM, "user_id": user });
        wire.dispatch("VOICE_STATE_UPDATE", state(PEER));
        live.peer.signal.dispatch("VOICE_STATE_UPDATE", state(ME));
        live.pass(500).await;
        assert_eq!(
            live.me.phase(),
            Some(Phase::Ready),
            "{:?}",
            live.me.failures()
        );
        assert!(!live.me.muted());
        wire.sent();
        live.me.seen.clear();
        (live, wire)
    }

    fn voice_sockets(&self) -> (usize, usize) {
        let sockets = &self.me.sockets;
        (
            sockets.opened.load(Ordering::SeqCst),
            sockets.open.load(Ordering::SeqCst),
        )
    }

    fn cues(&self) -> usize {
        let played = self.me.cues.played();
        let ours = |c: &&Cue| matches!(c, Cue::Join | Cue::Leave | Cue::Disconnect);
        played.iter().filter(ours).count()
    }

    /// Sound goes both ways, now: anything queued earlier is drained first.
    async fn audio_flows(&mut self) {
        let sent = |server: &Server| lock(server).media.iter().filter(|u| *u == ME).count();
        let mut heard = vec![0i16; 960 * 2 * 50];
        self.peer.devices.listen(&mut heard);
        self.me.devices.listen(&mut heard);
        let before = sent(&self.server);
        self.me.devices.speak(&tone());
        settle().await;
        assert!(
            sent(&self.server) > before,
            "our microphone reaches the server"
        );
        self.peer.devices.listen(&mut heard);
        assert!(heard.iter().any(|&s| s != 0), "the peer hears us");
        self.me.devices.listen(&mut heard);
        self.peer.devices.speak(&tone());
        settle().await;
        self.me.devices.listen(&mut heard);
        assert!(heard.iter().any(|&s| s != 0), "we hear the peer");
    }

    /// The call is the one it was: nothing ended, nothing announced.
    fn untouched(&mut self, cues: usize) {
        assert_eq!(
            self.me.phase(),
            Some(Phase::Ready),
            "{:?}",
            self.me.failures()
        );
        assert_eq!(self.voice_sockets(), (1, 1), "the same voice connection");
        assert_eq!(self.cues(), cues);
        assert!(self.me.snapshots().iter().all(|s| s.call.is_some()));
        assert!(self.me.failures().is_empty());
        assert!(!self.me.notices().iter().any(|n| n == "Left voice"));
    }
}

#[derive(Clone, Copy, Debug)]
enum Loss {
    Reconnect,
    Close(u16),
}

impl Loss {
    fn apply(self, wire: &Wire) {
        match self {
            Self::Reconnect => wire.send(json!({ "op": 7 })),
            Self::Close(code) => wire.close(code),
        }
    }
}

#[tokio::test(start_paused = true)]
async fn a_call_carries_on_through_a_resumed_gateway() {
    for loss in [Loss::Reconnect, Loss::Close(1001)] {
        let (mut live, wire) = Live::start().await;
        live.audio_flows().await;
        let cues = live.cues();

        loss.apply(&wire);
        live.pass(1000).await;
        live.audio_flows().await;
        live.untouched(cues);

        let mut next = live.socket();
        next.dispatch("RESUMED", json!({}));
        live.pass(5000).await;
        let sent = next.sent();
        assert_eq!(sent[0]["op"], 6, "{loss:?}");
        assert_eq!(states(&sent), [(Some(ROOM), false)], "{loss:?}: no leave");
        live.pass(90_000).await;
        live.audio_flows().await;
        live.untouched(cues);
    }
}

#[tokio::test(start_paused = true)]
async fn a_new_gateway_session_rejoins_without_leaving() {
    let (mut live, wire) = Live::start().await;
    let cues = live.cues();
    let mut refused = live.socket();
    Loss::Reconnect.apply(&wire);
    refused.send(json!({ "op": 9, "d": false }));
    live.pass(4000).await;
    assert_eq!(refused.sent()[0]["op"], 6);

    let mut next = live.socket();
    Live::ready(&mut next, "gateway-two");
    live.pass(15_000).await;
    let sent = next.sent();
    assert_eq!(sent[0]["op"], 2);
    assert_eq!(states(&sent), [(Some(ROOM), true)]);
    Live::allocate(&mut next, "gateway-two", "fixture-two");
    live.pass(1000).await;
    assert_eq!(
        live.me.phase(),
        Some(Phase::Ready),
        "{:?}",
        live.me.failures()
    );
    assert_eq!(live.voice_sockets(), (2, 1));
    assert_eq!(live.cues(), cues);
    assert!(live.me.muted() && live.me.devices.mic().is_none());
    assert!(live.me.snapshots().iter().all(|s| s.call.is_some()));
    assert!(live.me.failures().is_empty());
    // Both were left alone for a moment, so both are muted until they say otherwise.
    live.me.send(CallCmd::Mute(false)).await;
    live.peer.send(CallCmd::Mute(false)).await;
    live.audio_flows().await;
}

#[tokio::test(start_paused = true)]
async fn a_gateway_that_does_not_come_back_ends_the_call() {
    let (mut live, wire) = Live::start().await;
    Loss::Close(1001).apply(&wire);
    live.pass(55_000).await;
    live.audio_flows().await;
    live.pass(6000).await;
    assert!(live.me.call().is_none());
    assert_eq!(live.me.failures(), [GATEWAY_LOST]);
    assert_eq!(live.voice_sockets(), (1, 0));
    assert!(live.me.devices.mic().is_none() && live.me.devices.output().is_none());

    // Once it is back, Discord is told we left. Nothing joins again.
    let mut next = live.socket();
    next.dispatch("RESUMED", json!({}));
    live.pass(70_000).await;
    assert_eq!(states(&next.sent()), [(None, true)]);
    assert!(live.me.call().is_none());
}

/// The log's events are typed, so nothing identifying can be put into one. This runs
/// each kind of loss and checks what would have been written.
#[tokio::test(start_paused = true)]
async fn the_connection_log_says_why_and_holds_no_secrets_or_ids() {
    static LINES: Mutex<Vec<String>> = Mutex::new(Vec::new());
    // Other tests running here add to it, with the same fixtures.
    aaacord_types::diag::install(|event| lock(&LINES).push(format!("{event:?}")));

    // op 7, a close, then op 9 and a new session.
    let (mut live, wire) = Live::start().await;
    let mut next = live.socket();
    next.dispatch("RESUMED", json!({}));
    Loss::Reconnect.apply(&wire);
    live.pass(5000).await;
    let mut refused = live.socket();
    Loss::Close(1001).apply(&next);
    refused.send(json!({ "op": 9, "d": false }));
    live.pass(8000).await;
    refused.sent();
    let mut next = live.socket();
    Live::ready(&mut next, "gateway-two");
    live.pass(12_000).await;
    Live::allocate(&mut next, "gateway-two", "fixture-two");
    live.pass(1000).await;

    // The voice side: a resume, a move and a rejoin.
    lock(&live.server).interrupt(ME);
    live.pass(1000).await;
    next.dispatch(
        "VOICE_SERVER_UPDATE",
        json!({ "guild_id": GUILD, "token": "token-two", "endpoint": "moved.discord.media" }),
    );
    live.pass(1000).await;
    lock(&live.server).close(ME, 4006);
    live.pass(8000).await;
    Live::allocate(&mut next, "gateway-two", "token-three");
    live.pass(1000).await;

    // The two messages: the voice connection's, and the gateway's.
    lock(&live.server).close(ME, 4016);
    live.pass(1000).await;
    assert_eq!(
        live.me.failures(),
        ["Voice disconnected (4016). Try rejoining."]
    );
    // A silent connection times out, then stays away.
    let (mut live, wire) = Live::start().await;
    live.pass(320_000).await;
    drop(wire);
    live.pass(70_000).await;

    let lines = lock(&LINES).clone();
    for expected in [
        "GatewayLogin { resume: false }",
        "GatewayLogin { resume: true }",
        "GatewayReconnectRequested",
        "GatewayClosed { code: 1001 }",
        "GatewayInvalidSession { resumable: false }",
        "GatewayHeartbeatTimeout",
        "GatewayBackoff",
        "GatewayDropped { in_call: true }",
        "VoiceJoining",
        "VoiceConnected",
        "VoiceResume {",
        "VoiceServerMoved",
        "VoiceLost { stream: false, fault: Closed(4006) }",
        "VoiceRejoin { attempt: 2 }",
        "VoiceRecovered",
        "VoiceEnded { reason: Voice(Closed(4016)), asked: false }",
        "VoiceEnded { reason: GatewayLost, asked: false }",
    ] {
        assert!(
            lines.iter().any(|l| l.contains(expected)),
            "{expected}: {lines:?}"
        );
    }
    let secrets = [
        "synthetic",
        "fixture",
        "token-",
        "gateway-",
        "discord",
        "media",
        "127.0",
    ];
    let ids = [GUILD, ROOM, OTHER_ROOM, DM, ME, PEER, "55555", "55556"];
    for line in &lines {
        assert!(!secrets.iter().any(|s| line.contains(s)), "{line}");
        let mut words = line.split(|c: char| !c.is_ascii_alphanumeric());
        assert!(!words.any(|word| ids.contains(&word)), "{line}");
    }
}
