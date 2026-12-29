//! [`run`] on Tokio: a fake stream server with signaling in memory and media over
//! 127.0.0.1 UDP, with loss, duplicates, reordering and dropped sockets.

use crate::codec::{Fake, picture};
use crate::harness::{AUDIO, PUBLISHER, REPAIR, VIDEO, VIEWER, WATCHING, stream_credentials};
use crate::support::*;
use aaacord_voice::codec::Mixer;
use aaacord_voice::gateway::{SessionError, SocketError};
use aaacord_voice::packets::{Mode, PacketCrypto, RTX_PAYLOAD, VideoHeader, XCHACHA, is_control};
use aaacord_voice::stream::{
    PictureSlot, PublishOptions, SoundInput, StreamChannels, StreamControl, StreamRole,
    StreamStatus, run,
};
use aaacord_voice::transport::{Connector, Opening, SignalMessage, SignalSocket, Udp};
use futures_util::{Sink, Stream};
use serde_json::{Value, json};
use std::net::SocketAddr;
use std::pin::Pin;
use std::sync::{Arc, Mutex};
use std::task::{Context, Poll};
use std::time::Duration;
use tokio::net::UdpSocket;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::{sleep, timeout};
use url::Url;

const LIMIT: Duration = Duration::from_secs(10);

type Incoming = Result<SignalMessage, SocketError>;

struct FakeSocket {
    incoming: mpsc::UnboundedReceiver<Incoming>,
    outgoing: mpsc::UnboundedSender<SignalMessage>,
}

impl Stream for FakeSocket {
    type Item = Incoming;
    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Incoming>> {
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
    feed: mpsc::UnboundedSender<Incoming>,
    sent: mpsc::UnboundedReceiver<SignalMessage>,
}

/// Hands every socket the client opens to the server.
struct FakeConnector(mpsc::UnboundedSender<Wire>);

impl Connector for FakeConnector {
    fn open(&mut self, url: &Url) -> Opening {
        assert_eq!(url.host_str(), Some("stream.discord.media"));
        let (feed, incoming) = mpsc::unbounded_channel();
        let (outgoing, sent) = mpsc::unbounded_channel();
        let opened = self.0.send(Wire { feed, sent });
        Box::pin(async move {
            opened.map_err(|_| SocketError::Io)?;
            Ok(Box::new(FakeSocket { incoming, outgoing }) as Box<dyn SignalSocket>)
        })
    }
}

/// What the server has done, and what a test asks it to do.
#[derive(Default)]
struct Control {
    lose: bool,
    drop_socket: [bool; 2],
    sockets: [u32; 2],
    resumes: [u32; 2],
    video: u64,
    repairs: u64,
    audio: u64,
}

struct Peer {
    user: &'static str,
    source: u32,
    connector: mpsc::UnboundedReceiver<Wire>,
    wire: Option<Wire>,
    udp: UdpSocket,
    address: Option<SocketAddr>,
    crypto: PacketCrypto,
    secret: [u8; 32],
    package: Option<Vec<u8>>,
    selected: bool,
}

impl Peer {
    async fn new(user: &'static str, source: u32) -> (Self, FakeConnector) {
        let (connect, connector) = mpsc::unbounded_channel();
        let secret = random::<32>();
        let peer = Self {
            user,
            source,
            connector,
            wire: None,
            udp: UdpSocket::bind("127.0.0.1:0").await.unwrap(),
            address: None,
            crypto: PacketCrypto::new(1, Mode::XChaCha, &secret).unwrap(),
            secret,
            package: None,
            selected: false,
        };
        (peer, FakeConnector(connect))
    }

    fn text(&self, op: u8, d: Value) {
        if let Some(wire) = &self.wire {
            let message = json!({ "op": op, "d": d }).to_string();
            let _ = wire.feed.send(Ok(SignalMessage::Text(message)));
        }
    }

    fn binary(&self, sequence: u16, op: u8, body: &[u8]) {
        if let Some(wire) = &self.wire {
            let mut message = sequence.to_be_bytes().to_vec();
            message.push(op);
            message.extend_from_slice(body);
            let _ = wire.feed.send(Ok(SignalMessage::Binary(message)));
        }
    }

    async fn send(&self, data: &[u8]) {
        if let Some(address) = self.address {
            let _ = self.udp.send_to(data, address).await;
        }
    }
}

async fn signal(wire: &mut Option<Wire>) -> Option<SignalMessage> {
    match wire {
        Some(wire) => wire.sent.recv().await,
        None => std::future::pending().await,
    }
}

/// Publisher is peer 0, viewer peer 1.
struct Server {
    peers: [Peer; 2],
    mls: MediaServer,
    control: Arc<Mutex<Control>>,
    /// The publisher's opcodes 12 and 5, for the viewer.
    announced: [Option<Value>; 2],
    ready: u32,
    sequence: u16,
    count: u64,
    held: Option<Vec<u8>>,
}

enum Event {
    Wire(usize, Option<Wire>),
    Signal(usize, Option<SignalMessage>),
    Datagram(usize, usize, SocketAddr),
    Poll,
}

impl Server {
    async fn serve(mut self) {
        let mut buffers = [[0u8; 2048], [0u8; 2048]];
        let mut poll = tokio::time::interval(Duration::from_millis(5));
        loop {
            let [publisher, viewer] = &mut self.peers;
            let [first, second] = &mut buffers;
            let event = tokio::select! {
                wire = publisher.connector.recv() => Event::Wire(0, wire),
                wire = viewer.connector.recv() => Event::Wire(1, wire),
                message = signal(&mut publisher.wire) => Event::Signal(0, message),
                message = signal(&mut viewer.wire) => Event::Signal(1, message),
                Ok((length, from)) = publisher.udp.recv_from(first) => Event::Datagram(0, length, from),
                Ok((length, from)) = viewer.udp.recv_from(second) => Event::Datagram(1, length, from),
                _ = poll.tick() => Event::Poll,
            };
            match event {
                Event::Wire(who, Some(wire)) => {
                    self.peers[who].wire = Some(wire);
                    self.control.lock().unwrap().sockets[who] += 1;
                }
                Event::Wire(who, None) => {
                    // The client task is gone.
                    self.peers[who].wire = None;
                    if self.peers.iter().all(|p| p.connector.is_closed()) {
                        return;
                    }
                }
                Event::Signal(who, Some(SignalMessage::Text(text))) => {
                    let message: Value = serde_json::from_str(&text).unwrap();
                    self.message(who, message["op"].as_u64().unwrap(), &message["d"]);
                }
                Event::Signal(who, Some(SignalMessage::Binary(data))) => {
                    self.group(who, data[0], &data[1..]);
                }
                Event::Signal(who, None) => self.peers[who].wire = None,
                Event::Datagram(who, length, from) => {
                    let data = buffers[who][..length].to_vec();
                    self.datagram(who, &data, from).await;
                }
                Event::Poll => {
                    for who in 0..2 {
                        let drop =
                            std::mem::take(&mut self.control.lock().unwrap().drop_socket[who]);
                        if drop && let Some(wire) = &self.peers[who].wire {
                            let _ = wire.feed.send(Err(SocketError::Closed(4015)));
                        }
                    }
                }
            }
        }
    }

    fn message(&mut self, who: usize, op: u64, d: &Value) {
        let other = self.peers[1 - who].user;
        let external = self.mls.external();
        let peer = &self.peers[who];
        match op {
            0 => {
                let port = peer.udp.local_addr().unwrap().port();
                peer.text(8, json!({ "heartbeat_interval": 1500 }));
                peer.text(11, json!({ "user_ids": [other] }));
                peer.binary(1, 25, &external);
                peer.text(
                    2,
                    json!({ "ssrc": peer.source, "ip": "127.0.0.1", "port": port,
                        "modes": [XCHACHA], "streams": [{ "rid": "100",
                            "ssrc": peer.source + 1, "rtx_ssrc": peer.source + 2 }] }),
                );
            }
            1 => {
                peer.text(
                    4,
                    json!({ "mode": XCHACHA, "secret_key": peer.secret,
                        "dave_protocol_version": 1, "audio_codec": "opus",
                        "video_codec": "H264" }),
                );
                self.peers[who].selected = true;
                if who == 1 {
                    for (op, d) in [12, 5].into_iter().zip(&self.announced) {
                        if let Some(d) = d {
                            self.peers[1].text(op, d.clone());
                        }
                    }
                }
            }
            3 => peer.text(6, json!({ "t": d["t"] })),
            7 => {
                self.control.lock().unwrap().resumes[who] += 1;
                peer.text(8, json!({ "heartbeat_interval": 1500 }));
                peer.text(9, Value::Null);
            }
            5 | 12 if who == 0 => {
                let mut d = d.clone();
                d["user_id"] = json!(PUBLISHER);
                if self.peers[1].selected {
                    self.peers[1].text(op as u8, d.clone());
                }
                self.announced[usize::from(op == 5)] = Some(d);
            }
            23 => {
                self.ready += 1;
                if self.ready == 2 {
                    for peer in &self.peers {
                        peer.text(22, json!({ "transition_id": 6 }));
                    }
                }
            }
            _ => {}
        }
    }

    /// MLS: add the viewer to the publisher's group once both published a package.
    fn group(&mut self, who: usize, op: u8, body: &[u8]) {
        match op {
            26 => {
                self.peers[who].package = Some(body.to_vec());
                if self.peers.iter().all(|p| p.package.is_some()) {
                    let package = self.peers[1].package.as_ref().unwrap();
                    let add = self.mls.add(CHANNEL, package);
                    self.sequence += 1;
                    self.peers[0].binary(self.sequence + 1, 27, &add);
                }
            }
            28 => {
                let (commit, welcome) = split(body);
                let mut message = vec![0, 6];
                message.extend_from_slice(commit);
                self.peers[0].binary(10, 29, &message);
                let mut message = vec![0, 6];
                message.extend_from_slice(welcome);
                self.peers[1].binary(10, 30, &message);
            }
            _ => {}
        }
    }

    async fn datagram(&mut self, who: usize, data: &[u8], from: SocketAddr) {
        self.peers[who].address = Some(from);
        if data.len() == 74 && data[1] == 1 {
            let reply = discovery_reply(data, from.port());
            self.peers[who].send(&reply).await;
            return;
        }
        if data.len() == 8 {
            return;
        }
        let mut clear = Vec::new();
        let mut out = Vec::new();
        let [publisher, viewer] = &mut self.peers;
        let (from_peer, to_peer) = if who == 0 {
            (publisher, viewer)
        } else {
            (viewer, publisher)
        };
        if is_control(data) {
            assert!(from_peer.crypto.unpack_control(data, &mut clear));
            to_peer.crypto.pack_control(&clear, &mut out).unwrap();
            to_peer.send(&out).await;
            return;
        }
        assert_eq!(who, 0, "a viewer only sends reports");
        let packet = from_peer
            .crypto
            .unpack(data, true, &mut clear)
            .expect("the publisher's packet opens");
        let payload = &clear[packet.payload.clone()];
        if packet.transport_sequence.is_none() {
            let mut header = [0u8; 12];
            header.copy_from_slice(&data[..12]);
            to_peer.crypto.seal(&header, &[payload], &mut out).unwrap();
            self.control.lock().unwrap().audio += 1;
            to_peer.send(&out).await;
            return;
        }
        let rtx = packet.payload_type == RTX_PAYLOAD;
        let header = VideoHeader {
            ssrc: if rtx { VIDEO } else { packet.ssrc },
            sequence: if rtx {
                u16::from_be_bytes([payload[0], payload[1]])
            } else {
                packet.sequence
            },
            timestamp: packet.timestamp,
            marker: packet.marker,
        };
        let repair = rtx.then_some((packet.ssrc, packet.sequence));
        let body = if rtx { &payload[2..] } else { payload };
        to_peer
            .crypto
            .pack_video(header, body, repair, &mut out)
            .unwrap();
        let lose = {
            let mut control = self.control.lock().unwrap();
            if rtx {
                control.repairs += 1;
            } else {
                control.video += 1;
            }
            control.lose
        };
        self.count += 1;
        if lose && self.count % 11 == 0 {
            return;
        }
        if lose && self.count % 7 == 0 {
            self.held = Some(out);
            return;
        }
        to_peer.send(&out).await;
        if lose && self.count % 13 == 0 {
            to_peer.send(&out).await;
        }
        if let Some(held) = self.held.take() {
            to_peer.send(&held).await;
        }
    }
}

struct Client {
    control: mpsc::Sender<StreamControl>,
    status: watch::Receiver<StreamStatus>,
    task: JoinHandle<Result<(), SessionError>>,
}

impl Client {
    fn start(user: &str, connector: FakeConnector, role: StreamRole, codecs: &Fake) -> Self {
        let (control, commands) = mpsc::channel(8);
        let (publish, status) = watch::channel(StreamStatus::default());
        let task = tokio::spawn(run(
            stream_credentials(user),
            dave(),
            connector,
            Udp::default(),
            role,
            Arc::new(codecs.clone()),
            StreamChannels {
                control: commands,
                status: publish,
            },
        ));
        Self {
            control,
            status,
            task,
        }
    }

    async fn status(&mut self, what: &str, want: impl Fn(&StreamStatus) -> bool) -> StreamStatus {
        timeout(LIMIT, self.status.wait_for(|s| want(s)))
            .await
            .unwrap_or_else(|_| panic!("{what}"))
            .expect("the stream stopped")
            .clone()
    }

    /// Closes the control channel and waits for the task.
    async fn stop(self) -> (Result<(), SessionError>, StreamStatus) {
        drop(self.control);
        let result = timeout(LIMIT, self.task)
            .await
            .expect("the stream does not stop")
            .unwrap();
        (result, self.status.borrow().clone())
    }
}

async fn until(what: &str, mut done: impl FnMut() -> bool) {
    timeout(LIMIT, async {
        while !done() {
            sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .unwrap_or_else(|_| panic!("{what}"));
}

fn colour(screen: &PictureSlot) -> Option<u8> {
    screen.latest().map(|p| p.bgra()[0])
}

/// New pictures 30 times a second in the colours `from..=to`.
async fn play(source: &PictureSlot, from: u8, to: u8) {
    for colour in from..=to {
        source.offer(picture(640, 360, colour));
        sleep(Duration::from_millis(33)).await;
    }
}

#[tokio::test]
async fn publisher_and_viewer_over_loopback() {
    let (publisher, publisher_connector) = Peer::new(PUBLISHER, AUDIO).await;
    let (viewer, viewer_connector) = Peer::new(VIEWER, WATCHING).await;
    assert_eq!((AUDIO + 1, AUDIO + 2), (VIDEO, REPAIR));
    let control = Arc::new(Mutex::new(Control::default()));
    let server = tokio::spawn(
        Server {
            peers: [publisher, viewer],
            mls: MediaServer::new(),
            control: control.clone(),
            announced: [None, None],
            ready: 0,
            sequence: 1,
            count: 0,
            held: None,
        }
        .serve(),
    );
    let codecs = Fake::default();
    let (source, screen) = (PictureSlot::new(), PictureSlot::new());
    let sound = SoundInput::new().unwrap();
    let mixer = Arc::new(Mutex::new(Mixer::new()));
    // A static window: its only frame arrives before the stream is up.
    source.offer(picture(640, 360, 1));
    let mut live = Client::start(
        PUBLISHER,
        publisher_connector,
        StreamRole::Publish {
            options: PublishOptions::live(360, 30),
            pictures: source.clone(),
            sound: Some(sound.clone()),
        },
        &codecs,
    );
    let mut watching = Client::start(
        VIEWER,
        viewer_connector,
        StreamRole::Watch {
            owner: PUBLISHER.into(),
            pictures: screen.clone(),
            mixer: mixer.clone(),
            volume: 100,
        },
        &codecs,
    );
    let mine = live
        .status("publisher ready", |s| s.ready && s.showing && s.sound)
        .await;
    let theirs = watching
        .status("viewer ready", |s| s.ready && s.showing)
        .await;
    assert_eq!(mine.privacy_code, theirs.privacy_code);
    assert_eq!(mine.size, Some((640, 360)));
    until("the static picture", || colour(&screen) == Some(1)).await;

    let pcm = tone(1, 440.0);
    for _ in 0..5 {
        sound.push(&pcm);
        sleep(Duration::from_millis(20)).await;
    }
    until("stream sound", || mixer.lock().unwrap().speakers() == 1).await;

    control.lock().unwrap().lose = true;
    play(&source, 2, 60).await;
    until("the picture despite loss", || colour(&screen) == Some(60)).await;
    control.lock().unwrap().lose = false;
    let repairs = control.lock().unwrap().repairs;
    assert!(repairs > 0, "lost packets were retransmitted");

    // Both signaling sockets drop and resume; UDP and keys survive.
    for who in [0, 1] {
        control.lock().unwrap().drop_socket[who] = true;
        until("a resume", || control.lock().unwrap().resumes[who] == 1).await;
    }
    live.status("publisher resumed", |s| s.ready && !s.resuming)
        .await;
    watching
        .status("viewer resumed", |s| s.ready && !s.resuming)
        .await;
    play(&source, 61, 75).await;
    until("the picture after resuming", || colour(&screen) == Some(75)).await;
    assert_eq!(control.lock().unwrap().sockets, [2, 2]);
    live.status("latency", |s| s.latency_ms.is_some()).await;

    live.control.send(StreamControl::Pause(true)).await.unwrap();
    live.status("paused", |s| s.paused && !s.sound).await;
    watching
        .control
        .send(StreamControl::SourcePaused(true))
        .await
        .unwrap();
    watching
        .status("source paused", |s| s.paused && !s.showing)
        .await;
    until("a cleared screen", || colour(&screen).is_none()).await;
    let sent = control.lock().unwrap().video;
    play(&source, 76, 90).await;
    assert_eq!(control.lock().unwrap().video, sent);
    assert!(colour(&screen).is_none());
    live.control
        .send(StreamControl::Pause(false))
        .await
        .unwrap();
    watching
        .control
        .send(StreamControl::SourcePaused(false))
        .await
        .unwrap();
    live.status("unpaused", |s| !s.paused).await;
    play(&source, 91, 110).await;
    until("the picture after the pause", || {
        colour(&screen) == Some(110)
    })
    .await;

    let (result, last) = watching.stop().await;
    assert_eq!((result, last), (Ok(()), StreamStatus::default()));
    assert_eq!(mixer.lock().unwrap().speakers(), 0);
    assert!(colour(&screen).is_none());
    let (result, last) = live.stop().await;
    assert_eq!((result, last), (Ok(()), StreamStatus::default()));
    until("the server stops", || server.is_finished()).await;
    let (decoders, dropped, wrong) = codecs.log(|l| (l.decoders, l.dropped, l.wrong_thread));
    assert!(decoders >= 1);
    assert_eq!(wrong, 0, "codecs never leave their thread");
    let encoders = codecs.log(|l| l.encoders.len() as u64);
    assert_eq!(dropped, encoders + decoders, "every codec was dropped");
}

/// A publisher whose server never answers.
fn silent() -> (Client, mpsc::UnboundedReceiver<Wire>) {
    let (connect, wires) = mpsc::unbounded_channel();
    let client = Client::start(
        PUBLISHER,
        FakeConnector(connect),
        StreamRole::Publish {
            options: PublishOptions::live(720, 30),
            pictures: PictureSlot::new(),
            sound: None,
        },
        &Fake::default(),
    );
    (client, wires)
}

#[tokio::test(start_paused = true)]
async fn a_silent_server_times_out() {
    let (client, mut wires) = silent();
    let started = tokio::time::Instant::now();
    let _wire = wires.recv().await.unwrap();
    assert_eq!(client.task.await.unwrap(), Err(SessionError::Timeout));
    assert!(started.elapsed() >= Duration::from_secs(25));
}

#[tokio::test(start_paused = true)]
async fn a_failed_or_refused_stream_reports_why() {
    let (client, mut wires) = silent();
    let wire = wires.recv().await.unwrap();
    wire.feed.send(Err(SocketError::Closed(4006))).unwrap();
    assert_eq!(
        client.task.await.unwrap(),
        Err(SessionError::Socket(SocketError::Closed(4006)))
    );

    let (client, mut wires) = silent();
    let _wire = wires.recv().await.unwrap();
    client
        .control
        .send(StreamControl::End("This stream is full.".into()))
        .await
        .unwrap();
    assert_eq!(
        client.task.await.unwrap(),
        Err(SessionError::Ended("This stream is full.".into()))
    );

    // Closing while the socket is still opening is a clean stop.
    let (client, _wires) = silent();
    assert_eq!(client.stop().await.0, Ok(()));
}
