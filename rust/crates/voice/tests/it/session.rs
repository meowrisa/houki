//! The voice gateway without I/O, then the whole transport over a memory signaling
//! socket and loopback UDP with a second encrypted peer.

use crate::support::*;
use aaacord_voice::audio::{AudioEngine, AudioGate, MicMode, VoiceOptions};
use aaacord_voice::codec::{MAX_OPUS, SILENCE, STEREO, level};
use aaacord_voice::dave::DaveError;
use aaacord_voice::devices::fake::FakeDevices;
use aaacord_voice::gateway::{
    Output, RESUME_HANDSHAKE_TIMEOUT, RESUME_WINDOW, SessionError, SocketError, Status, Talkers,
};
use aaacord_voice::packets::{discovery_request, is_control};
use aaacord_voice::transport::{
    Channels, Connector, Control, Opening, SignalMessage, SignalSocket, Udp, WsSocket, run,
};
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tokio::time::timeout;
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::protocol::{CloseFrame, Role};
use url::Url;

const SECOND: Duration = Duration::from_secs(1);

fn closed(code: u16) -> SessionError {
    SessionError::Socket(SocketError::Closed(code))
}

#[test]
fn identify_offers_only_dave_v1() {
    let mut rig = Rig::new();
    rig.open();
    let identify = &texts(&rig.out)[0];
    assert_eq!(identify["op"], 0);
    let d = &identify["d"];
    assert_eq!(d["max_dave_protocol_version"], 1);
    assert_eq!(
        (&d["server_id"], &d["channel_id"], &d["user_id"]),
        (&json!("100"), &json!("12345"), &json!("101"))
    );
    assert!(!format!("{:?}", credentials()).contains("fixture"));
}

#[test]
fn invalid_hello_and_self_disconnect_end_voice() {
    let mut rig = Rig::new();
    rig.open();
    assert_eq!(rig.text(8, json!({})), Err(SessionError::Hello));
    let mut rig = Rig::new();
    rig.open();
    assert_eq!(rig.binary(1, 25, &[0]), Err(SessionError::Hello));
    let mut rig = Rig::new();
    rig.hello();
    assert_eq!(
        rig.text(13, json!({ "user_id": "101" })),
        Err(SessionError::Disconnected)
    );
    assert!(!rig.session.status().connected);
}

#[test]
fn duplicate_discovery_is_kept_and_a_new_source_refused() {
    let mut rig = Rig::new();
    rig.hello();
    rig.text(2, select(55_555)).unwrap();
    assert!(matches!(rig.out[0], Output::ConnectUdp(address) if address.port() == 55_555));
    assert_eq!(datagrams(&rig.out)[0], discovery_request(SSRC));
    rig.text(2, select(55_555)).unwrap();
    assert!(rig.out.is_empty());
    let mut changed = select(55_555);
    changed["ssrc"] = json!(SSRC + 1);
    assert_eq!(rig.text(2, changed), Err(SessionError::Reselected));
}

#[test]
fn a_session_without_dave_is_refused() {
    let mut rig = Rig::new();
    rig.hello();
    rig.text(2, select(55_555)).unwrap();
    let reply = discovery_reply(datagrams(&rig.out)[0], 55_555);
    let secret = rig.remote.secret;
    assert_eq!(
        rig.text(4, description(&secret, 1)),
        Err(SessionError::Unexpected),
        "description before discovery finished"
    );
    rig.datagram(&reply).unwrap();
    assert_eq!(
        rig.text(4, description(&secret, 0)),
        Err(SessionError::NoDave)
    );
    assert!(!rig.session.ready());
    let mut packet = Vec::new();
    assert_eq!(
        rig.session.speak(&SILENCE, &mut rig.out, &mut packet),
        Ok(false)
    );
}

#[test]
fn bad_epochs_and_downgrades_end_voice() {
    let mut rig = Rig::new();
    rig.connect();
    assert_eq!(
        rig.text(24, json!({ "protocol_version": 1, "epoch": 0 })),
        Err(SessionError::Dave(DaveError::InvalidEpoch))
    );
    let error = rig
        .text(21, json!({ "protocol_version": 0, "transition_id": 0 }))
        .unwrap_err();
    assert_eq!(
        error.to_string(),
        "Voice protection changed. Left the call."
    );
    assert!(!error.transient());
}

#[test]
fn media_flows_only_with_an_encrypted_peer() {
    let mut rig = Rig::new();
    rig.connect();
    assert!(rig.session.status().connected && !rig.session.ready());
    let mut packet = Vec::new();
    rig.out.clear();
    assert_eq!(
        rig.session.speak(&SILENCE, &mut rig.out, &mut packet),
        Ok(false),
        "nothing is sent before the group"
    );

    let mut rig = Rig::new();
    rig.establish();
    let status = rig.session.status();
    assert_eq!(
        status.privacy_code.as_deref(),
        rig.remote.group.privacy_code()
    );

    let voice = rig.remote.packet(&[0xfc, 0xff, 0xfe]);
    rig.datagram(&voice).unwrap();
    assert!(rig.talkers.speaking("102", rig.now));
    assert!(!rig.talkers.speaking("102", rig.now + SECOND));
    assert_eq!(rig.mixer.lock().unwrap().speakers(), 1);

    rig.text(13, json!({ "user_id": "102" })).unwrap();
    assert!(!rig.session.ready() && rig.session.status().privacy_code.is_none());
    assert_eq!(rig.mixer.lock().unwrap().speakers(), 0);
    rig.text(21, json!({ "protocol_version": 1, "transition_id": 9 }))
        .unwrap();
    assert_eq!(texts(&rig.out)[0]["d"]["transition_id"], 9);
    rig.text(22, json!({ "transition_id": 9 })).unwrap();
    assert!(!rig.session.ready());
    rig.text(24, json!({ "protocol_version": 1, "epoch": 1 }))
        .unwrap();
    assert_eq!(binaries(&rig.out)[0][0], 26, "fresh key package");
    rig.text(24, json!({ "protocol_version": 1, "epoch": 2 }))
        .unwrap();
    assert!(rig.out.is_empty());
    rig.text(21, json!({ "protocol_version": 1, "transition_id": 0 }))
        .unwrap();
    assert!(!rig.session.ready());
}

#[test]
fn speaking_is_announced_and_ends_with_five_silent_frames() {
    let mut rig = Rig::new();
    rig.establish();
    let mut packet = Vec::new();
    rig.out.clear();
    let voice = [0xfc, 1, 2, 3];
    assert!(
        rig.session
            .speak(&voice, &mut rig.out, &mut packet)
            .unwrap()
    );
    let announced = texts(&rig.out);
    assert_eq!(announced[0]["op"], 5);
    assert_eq!(announced[0]["d"]["speaking"], 1);
    assert_eq!(rig.remote.open(&packet), voice);

    // New speech cancels a pending tail without repeating the announcement.
    rig.session.quiet(rig.now);
    rig.tick(Duration::ZERO).unwrap();
    assert_eq!(rig.remote.open(datagrams(&rig.out)[0]), SILENCE);
    rig.out.clear();
    assert!(
        rig.session
            .speak(&voice, &mut rig.out, &mut packet)
            .unwrap()
    );
    assert!(rig.out.is_empty());
    rig.remote.open(&packet);

    rig.session.quiet(rig.now);
    let mut trace = Vec::new();
    for _ in 0..8 {
        rig.tick(Duration::from_millis(20)).unwrap();
        for data in datagrams(&rig.out) {
            assert_eq!(rig.remote.open(data), SILENCE);
            trace.push("silence");
        }
        for text in texts(&rig.out) {
            assert_eq!(text["d"]["speaking"], 0);
            trace.push("off");
        }
    }
    assert_eq!(
        trace,
        ["silence", "silence", "silence", "silence", "silence", "off"]
    );
    assert!(!rig.session.speaking());
}

#[test]
fn server_restrictions_stop_media() {
    let mut rig = Rig::new();
    rig.establish();
    let mut packet = Vec::new();
    rig.session.set_restrictions(true, false);
    assert_eq!(
        rig.session.speak(&SILENCE, &mut rig.out, &mut packet),
        Ok(false)
    );
    rig.session.set_restrictions(false, true);
    let voice = rig.remote.packet(&[0xfc, 0xff, 0xfe]);
    rig.datagram(&voice).unwrap();
    assert!(!rig.talkers.speaking("102", rig.now));
    assert_eq!(rig.mixer.lock().unwrap().speakers(), 0);
}

#[test]
fn heartbeats_carry_the_sequence_and_time_out() {
    let mut rig = Rig::new();
    rig.establish();
    let start = rig.now;
    rig.tick(Duration::from_secs(5)).unwrap();
    let ping = datagrams(&rig.out)[0].to_vec();
    assert_eq!(ping, [0; 8]);
    assert!(!is_control(&ping));
    rig.tick(Duration::from_secs(5)).unwrap();
    assert_eq!(datagrams(&rig.out)[0], [1, 0, 0, 0, 0, 0, 0, 0]);
    rig.now = start;
    rig.tick(Duration::from_secs(30)).unwrap();
    let beat = texts(&rig.out).remove(0);
    assert_eq!((&beat["op"], &beat["d"]["seq_ack"]), (&json!(3), &json!(4)));
    rig.now += Duration::from_millis(42);
    rig.text(6, json!({ "t": beat["d"]["t"] })).unwrap();
    assert_eq!(rig.session.status().latency_ms, Some(42));
    rig.tick(Duration::from_secs(30)).unwrap();
    assert_eq!(
        rig.tick(Duration::from_secs(30)),
        Err(SessionError::Heartbeat)
    );
}

#[test]
fn only_an_established_session_resumes() {
    let mut rig = Rig::new();
    rig.hello();
    assert_eq!(
        rig.session.socket_lost(rig.now, closed(4015)),
        Err(closed(4015))
    );

    for code in [4004, 4006, 4009, 4014, 4017, 4021, 4022] {
        assert!(!closed(code).transient(), "{code}");
    }
    assert!(closed(4015).transient() && SessionError::Timeout.transient());

    let mut rig = Rig::new();
    rig.establish();
    rig.session.set_can_resume(false);
    assert!(rig.session.socket_lost(rig.now, closed(4015)).is_err());

    let mut rig = Rig::new();
    rig.establish();
    assert_eq!(
        rig.session.socket_lost(rig.now, closed(4015)),
        Ok(Duration::from_millis(100))
    );
    let status = rig.session.status();
    assert!(status.resuming && !status.connected && !status.ready);
    rig.open();
    let resume = texts(&rig.out).remove(0);
    assert_eq!(resume["op"], 7);
    assert_eq!(resume["d"]["session_id"], "voice");
    assert_eq!(resume["d"]["seq_ack"], 4);
    assert_eq!(
        rig.tick(RESUME_HANDSHAKE_TIMEOUT),
        Err(SessionError::Timeout)
    );
    assert_eq!(
        rig.session.socket_lost(rig.now, SessionError::Timeout),
        Ok(Duration::from_millis(200))
    );
    rig.hello();
    rig.text(9, json!({})).unwrap();
    assert_eq!(texts(&rig.out)[0]["d"]["speaking"], 0);
    let status = rig.session.status();
    assert!(status.connected && status.ready && !status.resuming);
    assert_eq!(
        status.privacy_code.as_deref(),
        rig.remote.group.privacy_code()
    );

    // A refused resume is final.
    rig.session.socket_lost(rig.now, closed(1006)).unwrap();
    rig.hello();
    assert_eq!(rig.text(2, select(1)), Err(SessionError::Resume));
    assert!(rig.session.socket_lost(rig.now, closed(4006)).is_err());

    let mut rig = Rig::new();
    rig.establish();
    let mut waits = Vec::new();
    for _ in 0..8 {
        waits.push(
            rig.session
                .socket_lost(rig.now, closed(1006))
                .unwrap()
                .as_millis(),
        );
    }
    assert_eq!(waits, [100, 200, 400, 800, 1600, 3200, 3200, 3200]);
    assert!(
        rig.session
            .socket_lost(rig.now + RESUME_WINDOW, closed(1006))
            .is_err(),
        "the window is bounded"
    );
}

#[test]
fn a_late_heartbeat_reads_what_arrived_before_giving_up() {
    // The computer slept: the answer is waiting on the socket.
    for answered in [true, false] {
        let mut rig = Rig::new();
        rig.establish();
        rig.tick(Duration::from_secs(30)).unwrap();
        let nonce = texts(&rig.out).remove(0)["d"]["t"].clone();
        assert_eq!(rig.tick(Duration::from_secs(90)), Ok(()));
        if answered {
            rig.text(6, json!({ "t": nonce })).unwrap();
            rig.tick(SECOND).unwrap();
            assert_eq!(texts(&rig.out)[0]["op"], 3);
        } else {
            assert_eq!(rig.tick(SECOND), Err(SessionError::Heartbeat));
        }
    }
}

/// A server message carrying a sequence number.
fn numbered(rig: &mut Rig, sequence: u32, op: u8, d: Value) -> Result<(), SessionError> {
    rig.out.clear();
    let message = json!({ "op": op, "d": d, "seq": sequence }).to_string();
    rig.session.text(rig.now, &message, &mut rig.out)
}

/// Established, dropped and reconnected up to the server's hello.
fn resuming() -> Rig {
    let mut rig = Rig::new();
    rig.establish();
    rig.session.socket_lost(rig.now, closed(1006)).unwrap();
    rig.hello();
    rig
}

#[test]
fn missed_messages_replayed_during_a_resume_are_handled() {
    let mut rig = resuming();
    numbered(
        &mut rig,
        5,
        5,
        json!({ "user_id": "102", "ssrc": REMOTE_SSRC, "speaking": 1 }),
    )
    .unwrap();
    numbered(&mut rig, 6, 11, json!({ "user_ids": ["102"] })).unwrap();
    numbered(
        &mut rig,
        7,
        21,
        json!({ "protocol_version": 1, "transition_id": 9 }),
    )
    .unwrap();
    assert_eq!(texts(&rig.out)[0]["op"], 23, "answered before op 9");
    numbered(&mut rig, 8, 22, json!({ "transition_id": 9 })).unwrap();
    let external = rig.remote.server.external();
    rig.binary(9, 25, &external).unwrap();
    assert!(!rig.session.status().connected && !rig.session.ready());
    let mut packet = Vec::new();
    assert_eq!(
        rig.session.speak(&SILENCE, &mut rig.out, &mut packet),
        Ok(false)
    );
    rig.session.socket_lost(rig.now, closed(1006)).unwrap();
    rig.open();
    assert_eq!(texts(&rig.out)[0]["d"]["seq_ack"], 9);
    rig.text(8, json!({ "heartbeat_interval": 30_000 }))
        .unwrap();
    rig.text(9, Value::Null).unwrap();
    assert!(rig.session.status().connected && rig.session.ready());

    // Only a message that starts a new session refuses the resume.
    for (op, d) in [
        (2, select(55_555)),
        (4, description(&[0; 32], 1)),
        (8, json!({ "heartbeat_interval": 30_000 })),
    ] {
        let mut rig = resuming();
        assert_eq!(rig.text(op, d), Err(SessionError::Resume), "{op}");
    }
}

#[test]
fn a_normal_or_unknown_error_close_resumes() {
    for code in [1000, 4000] {
        let mut rig = Rig::new();
        rig.establish();
        assert!(
            rig.session.socket_lost(rig.now, closed(code)).is_ok(),
            "{code}"
        );
    }
}

#[test]
fn a_bare_integer_acknowledges_a_heartbeat() {
    let mut rig = Rig::new();
    rig.establish();
    rig.tick(Duration::from_secs(30)).unwrap();
    let nonce = texts(&rig.out).remove(0)["d"]["t"].clone();
    rig.now += Duration::from_millis(7);
    rig.text(6, nonce).unwrap();
    assert_eq!(rig.session.status().latency_ms, Some(7));
    rig.tick(Duration::from_secs(30) - Duration::from_millis(7))
        .unwrap();
}

#[test]
fn heartbeat_nonces_never_repeat() {
    let mut rig = Rig::new();
    rig.establish();
    let mut last = 0;
    for _ in 0..50 {
        rig.tick(Duration::from_secs(30)).unwrap();
        let nonce = texts(&rig.out).remove(0)["d"]["t"].as_i64().unwrap();
        assert!(nonce > last, "{nonce} after {last}");
        last = nonce;
        rig.text(6, json!({ "t": nonce })).unwrap();
    }
}

#[test]
fn discovery_ignores_strays_and_is_sent_again() {
    let mut rig = Rig::new();
    rig.hello();
    rig.text(2, select(55_555)).unwrap();
    let request = datagrams(&rig.out)[0].to_vec();
    rig.datagram(&[1, 2, 3]).unwrap();
    let mut stray = discovery_reply(&request, 55_555);
    stray[7] ^= 1;
    rig.datagram(&stray).unwrap();
    assert!(rig.out.is_empty());
    for _ in 0..3 {
        rig.tick(SECOND).unwrap();
        assert_eq!(datagrams(&rig.out), [&request[..]]);
    }
    rig.datagram(&discovery_reply(&request, 55_555)).unwrap();
    assert_eq!(texts(&rig.out)[0]["op"], 1);
    rig.tick(SECOND).unwrap();
    assert!(datagrams(&rig.out).is_empty());
}

#[test]
fn a_transition_we_reset_or_ignored_may_still_execute_once() {
    // A commit we could not apply: we answer with op 31, then the server executes it.
    let mut rig = Rig::new();
    rig.establish();
    rig.binary(5, 29, &[0, 8, 1, 2, 3]).unwrap();
    assert_eq!(texts(&rig.out)[0]["op"], 31);
    assert_eq!(rig.text(22, json!({ "transition_id": 8 })), Ok(()));
    assert_eq!(
        rig.text(22, json!({ "transition_id": 8 })),
        Err(SessionError::Dave(DaveError::Transition)),
        "once"
    );
    let mut rig = Rig::new();
    rig.establish();
    rig.binary(5, 29, &[0, 8, 1, 2, 3]).unwrap();
    assert_eq!(
        rig.text(22, json!({ "transition_id": 12 })),
        Err(SessionError::Dave(DaveError::Transition)),
        "no other id"
    );
}

#[test]
fn handshake_and_discovery_time_out() {
    let mut rig = Rig::new();
    rig.open();
    assert_eq!(rig.tick(Duration::from_secs(24)), Ok(()));
    assert_eq!(rig.tick(SECOND), Err(SessionError::Timeout));
    let mut rig = Rig::new();
    rig.hello();
    rig.text(2, select(55_555)).unwrap();
    assert_eq!(rig.tick(Duration::from_secs(6)), Err(SessionError::Timeout));
}

// The async transport.

struct FakeSocket {
    incoming: mpsc::UnboundedReceiver<Result<SignalMessage, SocketError>>,
    outgoing: mpsc::UnboundedSender<SignalMessage>,
}

impl Stream for FakeSocket {
    type Item = Result<SignalMessage, SocketError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.incoming.poll_recv(cx)
    }
}

impl Sink<SignalMessage> for FakeSocket {
    type Error = SocketError;

    fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn start_send(self: Pin<&mut Self>, item: SignalMessage) -> Result<(), SocketError> {
        self.outgoing.send(item).map_err(|_| SocketError::Io)
    }

    fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }

    fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Poll::Ready(Ok(()))
    }
}

/// The server's end of one signaling socket.
struct Wire {
    feed: mpsc::UnboundedSender<Result<SignalMessage, SocketError>>,
    sent: mpsc::UnboundedReceiver<SignalMessage>,
}

fn wire() -> (Wire, FakeSocket) {
    let (feed, incoming) = mpsc::unbounded_channel();
    let (outgoing, sent) = mpsc::unbounded_channel();
    (Wire { feed, sent }, FakeSocket { incoming, outgoing })
}

impl Wire {
    fn text(&self, op: u8, seq: Option<u32>, d: Value) {
        let mut message = json!({ "op": op, "d": d });
        if let Some(seq) = seq {
            message["seq"] = json!(seq);
        }
        self.feed
            .send(Ok(SignalMessage::Text(message.to_string())))
            .unwrap();
    }

    fn binary(&self, sequence: u16, op: u8, body: &[u8]) {
        let mut message = sequence.to_be_bytes().to_vec();
        message.push(op);
        message.extend_from_slice(body);
        self.feed.send(Ok(SignalMessage::Binary(message))).unwrap();
    }

    fn drop_with(&self, code: u16) {
        self.feed.send(Err(SocketError::Closed(code))).unwrap();
    }

    async fn next(&mut self) -> SignalMessage {
        timeout(Duration::from_secs(5), self.sent.recv())
            .await
            .expect("no voice message")
            .expect("voice socket closed")
    }

    async fn expect(&mut self, op: u8) -> Value {
        match self.next().await {
            SignalMessage::Text(text) => {
                let message: Value = serde_json::from_str(&text).unwrap();
                assert_eq!(message["op"], op, "{message}");
                message["d"].clone()
            }
            SignalMessage::Binary(data) => panic!("expected opcode {op}, got {}", data[0]),
        }
    }

    async fn expect_binary(&mut self, op: u8) -> Vec<u8> {
        match self.next().await {
            SignalMessage::Binary(data) => {
                assert_eq!(data[0], op);
                data[1..].to_vec()
            }
            SignalMessage::Text(text) => panic!("expected binary {op}, got {text}"),
        }
    }
}

struct FakeConnector(VecDeque<FakeSocket>);

impl Connector for FakeConnector {
    fn open(&mut self, url: &Url) -> Opening {
        assert_eq!(url.host_str(), Some("example.discord.media"));
        let next = self.0.pop_front();
        Box::pin(async move {
            next.map(|s| Box::new(s) as Box<dyn SignalSocket>)
                .ok_or(SocketError::Io)
        })
    }
}

async fn status(watch: &mut watch::Receiver<Status>, want: impl Fn(&Status) -> bool) -> Status {
    timeout(Duration::from_secs(5), watch.wait_for(|s| want(s)))
        .await
        .expect("voice status")
        .expect("transport stopped")
        .clone()
}

/// A media datagram from the transport, skipping keepalives.
async fn media(server: &UdpSocket) -> Vec<u8> {
    let mut buffer = vec![0u8; MAX_OPUS * 2];
    loop {
        let length = timeout(Duration::from_secs(5), server.recv(&mut buffer))
            .await
            .expect("no media")
            .unwrap();
        if length != 8 {
            return buffer[..length].to_vec();
        }
    }
}

struct Loopback {
    server: UdpSocket,
    first: Wire,
    backup: Wire,
    remote: Remote,
    devices: FakeDevices,
    engine: AudioEngine,
    gate: AudioGate,
    status: watch::Receiver<Status>,
    control: mpsc::Sender<Control>,
    talkers: Talkers,
    task: tokio::task::JoinHandle<Result<(), SessionError>>,
}

impl Loopback {
    /// Applies the transport status to the gate, as the call layer does.
    async fn follow(&mut self, want: impl Fn(&Status) -> bool) -> Status {
        let now = status(&mut self.status, want).await;
        self.gate = self.gate.connection(now.ready, now.resuming, false, false);
        self.engine.configure(self.gate.clone()).unwrap();
        now
    }

    async fn start() -> Self {
        let server = UdpSocket::bind("127.0.0.1:0").await.unwrap();
        let port = server.local_addr().unwrap().port();
        let (mut first, first_socket) = wire();
        let (backup, backup_socket) = wire();
        let remote = Remote::new();
        let devices = FakeDevices::new();
        let engine = AudioEngine::new(Arc::new(devices.clone()));
        let (control, commands) = mpsc::channel(8);
        let (publish, watched) = watch::channel(Status::default());
        let talkers = Talkers::default();
        let task = tokio::spawn(run(
            credentials(),
            dave(),
            FakeConnector(VecDeque::from([first_socket, backup_socket])),
            Udp::default(),
            engine.link(),
            Channels {
                control: commands,
                status: publish,
                talkers: talkers.clone(),
            },
        ));
        assert_eq!(first.expect(0).await["max_dave_protocol_version"], 1);
        first.text(8, None, json!({ "v": 8, "heartbeat_interval": 1700 }));
        first.text(11, Some(1), json!({ "user_ids": ["102"] }));
        first.binary(2, 25, &remote.server.external());
        first.text(2, None, select(port));
        let mut buffer = [0u8; 100];
        let (length, client) = timeout(Duration::from_secs(5), server.recv_from(&mut buffer))
            .await
            .expect("no discovery")
            .unwrap();
        assert_eq!(&buffer[..length], discovery_request(SSRC));
        server
            .send_to(&discovery_reply(&buffer[..length], client.port()), client)
            .await
            .unwrap();
        server.connect(client).await.unwrap();
        let selected = first.expect(1).await;
        assert_eq!(selected["protocol"], "udp");
        assert_eq!(selected["data"]["port"], client.port());
        let gate = AudioGate::new(VoiceOptions {
            mode: MicMode::Open,
            ..VoiceOptions::default()
        });
        Self {
            server,
            first,
            backup,
            remote,
            devices,
            engine,
            gate,
            status: watched,
            control,
            talkers,
            task,
        }
    }

    async fn establish(&mut self) {
        let secret = self.remote.secret;
        self.first.text(4, None, description(&secret, 1));
        self.first.expect_binary(26).await;
        assert!(!self.status.borrow().ready);
        assert!(self.devices.mic().is_none() && self.gate.wire_muted());
        self.first.binary(3, 27, &self.remote.propose());
        let proposed = self.first.expect_binary(28).await;
        let (commit, welcome) = split(&proposed);
        let mut body = vec![0, 6];
        body.extend_from_slice(commit);
        self.first.binary(4, 29, &body);
        assert_eq!(self.first.expect(23).await["transition_id"], 6);
        self.remote.group.commit(6, true, welcome).unwrap();
        self.remote.group.execute(6).unwrap();
        self.first.text(22, Some(5), json!({ "transition_id": 6 }));
    }
}

#[tokio::test]
async fn two_peers_exchange_audio_over_loopback_and_resume() {
    let mut call = Loopback::start().await;
    call.establish().await;
    let ready = call.follow(|s| s.ready).await;
    assert_eq!(
        ready.privacy_code.as_deref(),
        call.remote.group.privacy_code()
    );
    assert!(call.devices.output().is_some());
    assert_eq!(call.devices.captures(), 0, "muted join keeps capture off");

    call.gate.muted = false;
    call.engine.configure(call.gate.clone()).unwrap();
    assert!(call.devices.mic().is_some());
    call.devices.speak(&tone(1, 440.0));
    assert_eq!(call.first.expect(5).await["speaking"], 1, "before RTP");
    let opus = call.remote.open(&media(&call.server).await);
    assert!(opus.len() > 3);

    call.first.text(
        5,
        Some(6),
        json!({ "user_id": "102", "ssrc": REMOTE_SSRC, "speaking": 1 }),
    );
    let beat = call.first.expect(3).await;
    assert_eq!(beat["seq_ack"], 6);
    call.first.text(6, None, json!({ "t": beat["t"] }));
    let status_now = status(&mut call.status, |s| s.latency_ms.is_some()).await;
    assert!(status_now.connected);
    for _ in 0..4 {
        let packet = call.remote.packet(&opus);
        call.server.send(&packet).await.unwrap();
    }
    timeout(Duration::from_secs(5), async {
        while !call.talkers.speaking("102", std::time::Instant::now()) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("verified inbound speaker");
    let mut pcm = vec![0i16; 4 * STEREO];
    call.devices.listen(&mut pcm);
    assert!(level(&pcm) > 0, "loopback playback");

    call.first.drop_with(4015);
    let resume = call.backup.expect(7).await;
    assert_eq!(
        (&resume["seq_ack"], &resume["session_id"]),
        (&json!(6), &json!("voice"))
    );
    call.follow(|s| s.resuming).await;
    assert!(call.devices.mic().is_none() && call.devices.output().is_none());
    call.backup
        .text(8, None, json!({ "v": 8, "heartbeat_interval": 10_000 }));
    call.backup.text(9, None, json!({}));
    assert_eq!(call.backup.expect(5).await["speaking"], 0);
    let resumed = call.follow(|s| s.ready && !s.resuming).await;
    assert!(call.gate.muted && call.devices.mic().is_none());
    assert_eq!(resumed.privacy_code, ready.privacy_code);
    assert!(call.devices.output().is_some());

    call.backup.text(13, Some(7), json!({ "user_id": "102" }));
    call.follow(|s| !s.ready).await;
    assert!(call.devices.mic().is_none());
    call.backup.text(
        21,
        Some(8),
        json!({ "protocol_version": 1, "transition_id": 9 }),
    );
    assert_eq!(call.backup.expect(23).await["transition_id"], 9);
    call.backup.text(22, Some(9), json!({ "transition_id": 9 }));
    call.backup
        .text(24, Some(10), json!({ "protocol_version": 1, "epoch": 1 }));
    call.backup.expect_binary(26).await;
    assert!(!call.task.is_finished());

    call.backup.drop_with(4014);
    let ended = timeout(Duration::from_secs(5), call.task).await.unwrap();
    assert_eq!(ended.unwrap(), Err(closed(4014)));
    call.engine.close();
    assert!(call.devices.output().is_none() && call.devices.mic().is_none());
}

#[tokio::test]
async fn a_refused_resume_never_retries_or_unmutes() {
    let mut call = Loopback::start().await;
    call.establish().await;
    call.follow(|s| s.ready).await;
    call.first.drop_with(4015);
    call.backup.expect(7).await;
    call.follow(|s| s.resuming).await;
    call.backup
        .text(8, None, json!({ "v": 8, "heartbeat_interval": 10_000 }));
    call.backup.drop_with(4006);
    let ended = timeout(Duration::from_secs(5), call.task).await.unwrap();
    assert_eq!(ended.unwrap(), Err(closed(4006)));
    assert!(call.gate.muted && call.devices.mic().is_none());
}

#[tokio::test]
async fn the_transport_stops_on_request() {
    let call = Loopback::start().await;
    call.control
        .send(Control::End(
            "Left or moved out of the voice channel.".into(),
        ))
        .await
        .unwrap();
    let ended = timeout(Duration::from_secs(5), call.task).await.unwrap();
    assert!(matches!(ended.unwrap(), Err(SessionError::Ended(_))));

    let call = Loopback::start().await;
    drop(call.control);
    let ended = timeout(Duration::from_secs(5), call.task).await.unwrap();
    assert_eq!(ended.unwrap(), Ok(()));
}

#[tokio::test]
async fn websocket_adapter_maps_messages_and_close_codes() {
    let (near, far) = tokio::io::duplex(4096);
    let mut client = WsSocket(WebSocketStream::from_raw_socket(near, Role::Client, None).await);
    let mut server = WebSocketStream::from_raw_socket(far, Role::Server, None).await;
    client.send(SignalMessage::Text("hi".into())).await.unwrap();
    assert_eq!(server.next().await.unwrap().unwrap(), Message::text("hi"));
    server
        .send(Message::Ping(Default::default()))
        .await
        .unwrap();
    server.send(Message::binary(vec![1, 2])).await.unwrap();
    assert_eq!(
        client.next().await,
        Some(Ok(SignalMessage::Binary(vec![1, 2])))
    );
    let close = CloseFrame {
        code: 4015.into(),
        reason: Default::default(),
    };
    server.send(Message::Close(Some(close))).await.unwrap();
    assert_eq!(client.next().await, Some(Err(SocketError::Closed(4015))));
}
