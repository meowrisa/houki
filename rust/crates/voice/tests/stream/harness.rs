//! A publisher and a viewer driven by hand on one virtual clock, with a fake server
//! between them that can lose, repeat and delay packets.

use crate::alloc;
use crate::codec::{Fake, picture};
use crate::support::*;
use aaacord_voice::codec::Mixer;
use aaacord_voice::gateway::{Credentials, Output, SessionError, VoiceJoin};
use aaacord_voice::packets::{
    H264_PAYLOAD, Mode, PacketCrypto, RTX_PAYLOAD, VideoHeader, XCHACHA, is_control,
};
use aaacord_voice::stream::{
    DecodeWorker, EncodeWorker, PictureSlot, PublishOptions, SoundInput, StreamControl, StreamJoin,
    StreamProgress, StreamRole, StreamSession,
};
use serde_json::{Value, json};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub const PUBLISHER: &str = "101";
pub const VIEWER: &str = "102";
pub const AUDIO: u32 = 701;
pub const VIDEO: u32 = 702;
pub const REPAIR: u32 = 703;
pub const WATCHING: u32 = 801;
pub const MS: Duration = Duration::from_millis(1);

/// The call `user` is in.
pub fn parent(user: &str) -> Credentials {
    let mut join = VoiceJoin::new(Some("100".into()), "555".into(), user.into());
    join.receive(
        "VOICE_STATE_UPDATE",
        &json!({ "guild_id": "100", "channel_id": "555", "user_id": user,
            "session_id": format!("voice-{user}") }),
    );
    join.receive(
        "VOICE_SERVER_UPDATE",
        &json!({ "guild_id": "100", "token": "call", "endpoint": "example.discord.media" }),
    );
    join.credentials().unwrap()
}

/// Stream credentials the way the app gets them.
pub fn stream_credentials(user: &str) -> Credentials {
    let mut join = StreamJoin::new(&parent(user), PUBLISHER.into()).unwrap();
    let key = join.key().to_owned();
    join.receive(
        "STREAM_CREATE",
        &json!({ "stream_key": key, "rtc_server_id": "12346", "rtc_channel_id": "12347" }),
    );
    match join.receive(
        "STREAM_SERVER_UPDATE",
        &json!({ "stream_key": key, "token": format!("stream-{user}"),
            "endpoint": "stream.discord.media" }),
    ) {
        StreamProgress::Connect(credentials) => *credentials,
        other => panic!("{other:?}"),
    }
}

/// What the server does with one packet on its way to the viewer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Fate {
    Deliver,
    Drop,
    Twice,
    Late(u64),
}

#[derive(Clone, Copy)]
pub struct Forwarded {
    pub rtx: bool,
    pub video: bool,
    /// The original sequence number.
    pub sequence: u16,
}

/// What the calls into one session cost on this thread.
#[derive(Clone, Copy, Default)]
pub struct Cost {
    pub time: Duration,
    /// Allocations while moving one datagram.
    pub packet_allocations: u64,
    pub packets: u64,
    /// Allocations in the per-frame calls: ticks and codec hand-offs.
    pub frame_allocations: u64,
}

fn measured<R>(time: &mut Duration, allocations: &mut u64, call: impl FnOnce() -> R) -> R {
    let (before, start) = (alloc::count(), Instant::now());
    let result = call();
    *time += start.elapsed();
    *allocations += alloc::count() - before;
    result
}

pub struct Side {
    pub session: StreamSession,
    pub sent: Vec<Value>,
    pub binary: Vec<Vec<u8>>,
    /// Opens what this client sends, and seals what it receives.
    pub server: PacketCrypto,
    secret: [u8; 32],
    sequence: u16,
    encoder: Option<EncodeWorker>,
    decoder: Option<DecodeWorker>,
    out: Vec<Output>,
    packet: Vec<u8>,
    pub cost: Cost,
}

impl Side {
    fn new(user: &str, role: StreamRole, codecs: &Fake, now: Instant) -> Self {
        let secret = random::<32>();
        let publishing = matches!(role, StreamRole::Publish { .. });
        let mut session = StreamSession::new(stream_credentials(user), dave(), role, now);
        let decoder = session
            .decode_version()
            .map(|v| DecodeWorker::new(Arc::new(codecs.clone()), v));
        Self {
            session,
            sent: Vec::new(),
            binary: Vec::new(),
            server: PacketCrypto::new(1, Mode::XChaCha, &secret).unwrap(),
            secret,
            sequence: 0,
            encoder: publishing.then(|| EncodeWorker::new(Arc::new(codecs.clone()))),
            decoder,
            out: Vec::new(),
            packet: Vec::new(),
            cost: Cost::default(),
        }
    }

    /// The last message sent with `op`.
    pub fn last(&self, op: u8) -> Option<&Value> {
        self.sent
            .iter()
            .rev()
            .find(|m| m["op"] == op)
            .map(|m| &m["d"])
    }

    pub fn count(&self, op: u8) -> usize {
        self.sent.iter().filter(|m| m["op"] == op).count()
    }

    /// Files outputs, answering discovery the way the server does.
    fn collect(&mut self, now: Instant) -> Result<(), SessionError> {
        while !self.out.is_empty() {
            for output in std::mem::take(&mut self.out) {
                match output {
                    Output::Text(text) => self.sent.push(serde_json::from_str(&text).unwrap()),
                    Output::Binary(data) => self.binary.push(data),
                    Output::Datagram(data) if data.len() == 74 && data[1] == 1 => {
                        let reply = discovery_reply(&data, 55_555);
                        self.session.datagram(now, &reply, &mut self.out)?;
                    }
                    Output::Datagram(_) | Output::ConnectUdp(_) => {}
                }
            }
        }
        Ok(())
    }

    pub fn open(&mut self, now: Instant) {
        self.session.socket_opened(now, &mut self.out);
        self.collect(now).unwrap();
    }

    pub fn text(&mut self, now: Instant, op: u8, d: Value) -> Result<(), SessionError> {
        let message = json!({ "op": op, "d": d }).to_string();
        self.session.text(now, &message, &mut self.out)?;
        self.collect(now)
    }

    pub fn binary(&mut self, now: Instant, op: u8, body: &[u8]) -> Result<(), SessionError> {
        self.sequence += 1;
        let mut message = self.sequence.to_be_bytes().to_vec();
        message.push(op);
        message.extend_from_slice(body);
        self.session.binary(now, &message, &mut self.out)?;
        self.collect(now)
    }

    pub fn control(&mut self, now: Instant, control: StreamControl) -> Result<(), SessionError> {
        self.session.control(now, control, &mut self.out)?;
        self.collect(now)
    }

    pub fn datagram(&mut self, now: Instant, data: &[u8]) -> Result<(), SessionError> {
        let cost = &mut self.cost;
        cost.packets += 1;
        measured(&mut cost.time, &mut cost.packet_allocations, || {
            self.session.datagram(now, data, &mut self.out)
        })?;
        self.collect(now)
    }

    fn tick(&mut self, now: Instant) -> Result<(), SessionError> {
        if self.session.next_tick().is_some_and(|at| at <= now) {
            let cost = &mut self.cost;
            measured(&mut cost.time, &mut cost.frame_allocations, || {
                self.session.tick(now, &mut self.out)
            })?;
            self.collect(now)?;
        }
        Ok(())
    }

    /// Runs codec jobs inline and returns the datagrams this client wants sent.
    fn pump(&mut self, now: Instant, sent: &mut Vec<Vec<u8>>) -> Result<(), SessionError> {
        let mut cost = self.cost;
        loop {
            let mut busy = false;
            let job = measured(&mut cost.time, &mut cost.frame_allocations, || {
                self.session.encode_job()
            });
            if let Some(job) = job {
                let done = self.encoder.as_mut().unwrap().run(job);
                measured(&mut cost.time, &mut cost.frame_allocations, || {
                    self.session.encoded(now, done)
                })?;
                busy = true;
            }
            while let Some(job) = measured(&mut cost.time, &mut cost.frame_allocations, || {
                self.session.decode_job()
            }) {
                let done = self.decoder.as_mut().unwrap().run(job);
                measured(&mut cost.time, &mut cost.frame_allocations, || {
                    self.session.decoded(now, done)
                })?;
                busy = true;
            }
            while measured(&mut cost.time, &mut cost.packet_allocations, || {
                self.session.next_datagram(now, &mut self.packet)
            })? {
                cost.packets += 1;
                sent.push(self.packet.clone());
                busy = true;
            }
            if !busy {
                self.cost = cost;
                return Ok(());
            }
        }
    }
}

pub struct Options {
    pub height: u32,
    pub sound: bool,
    pub tiny: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            height: 360,
            sound: false,
            tiny: false,
        }
    }
}

pub struct Harness {
    pub now: Instant,
    pub server: MediaServer,
    pub publisher: Side,
    pub viewer: Side,
    pub codecs: Fake,
    pub source: PictureSlot,
    pub screen: PictureSlot,
    pub sound: Option<SoundInput>,
    pub mixer: Arc<Mutex<Mixer>>,
    pub fate: Box<dyn FnMut(&Forwarded) -> Fate>,
    delayed: Vec<(Instant, Vec<u8>)>,
    wire: Vec<Vec<u8>>,
    clear: Vec<u8>,
    /// Everything the clients sent: video, repairs, audio and reports.
    pub video_packets: u64,
    pub repairs: u64,
    pub audio_packets: u64,
    pub viewer_reports: Vec<Vec<u8>>,
    pub publisher_reports: Vec<Vec<u8>>,
    /// Reports from the viewer stop reaching the publisher.
    pub viewer_unheard: bool,
}

impl Harness {
    pub fn new(options: Options) -> Self {
        let now = Instant::now();
        let codecs = Fake {
            tiny: options.tiny,
            ..Fake::default()
        };
        let source = PictureSlot::new();
        let screen = PictureSlot::new();
        let sound = options.sound.then(|| SoundInput::new().unwrap());
        let mixer = Arc::new(Mutex::new(Mixer::new()));
        let publisher = Side::new(
            PUBLISHER,
            StreamRole::Publish {
                options: PublishOptions::live(options.height, 30),
                pictures: source.clone(),
                sound: sound.clone(),
            },
            &codecs,
            now,
        );
        let viewer = Side::new(
            VIEWER,
            StreamRole::Watch {
                owner: PUBLISHER.into(),
                pictures: screen.clone(),
                mixer: mixer.clone(),
                volume: 100,
            },
            &codecs,
            now,
        );
        Self {
            now,
            server: MediaServer::new(),
            publisher,
            viewer,
            codecs,
            source,
            screen,
            sound,
            mixer,
            fate: Box::new(|_| Fate::Deliver),
            delayed: Vec::new(),
            wire: Vec::new(),
            clear: Vec::new(),
            video_packets: 0,
            repairs: 0,
            audio_packets: 0,
            viewer_reports: Vec::new(),
            publisher_reports: Vec::new(),
            viewer_unheard: false,
        }
    }

    pub fn offer(&mut self, width: u32, height: u32, colour: u8) {
        self.source.offer(picture(width, height, colour));
        self.publisher.session.poll(self.now);
    }

    /// The colour of the picture the viewer holds.
    pub fn colour(&self) -> Option<u8> {
        self.screen.latest().map(|p| p.bgra()[0])
    }

    /// Hello, participants, transport and keys for both, stopping before DAVE runs.
    pub fn negotiate(&mut self) {
        let now = self.now;
        let external = self.server.external();
        for (side, peer, source) in [
            (&mut self.publisher, VIEWER, AUDIO),
            (&mut self.viewer, PUBLISHER, WATCHING),
        ] {
            side.open(now);
            side.text(now, 8, json!({ "heartbeat_interval": 180_000 }))
                .unwrap();
            side.text(now, 11, json!({ "user_ids": [peer] })).unwrap();
            side.binary(now, 25, &external).unwrap();
            side.text(
                now,
                2,
                json!({ "ssrc": source, "ip": "127.0.0.1", "port": 55_555, "modes": [XCHACHA],
                    "streams": [{ "rid": "100", "ssrc": source + 1, "rtx_ssrc": source + 2 }] }),
            )
            .unwrap();
            let secret = side.secret;
            side.text(
                now,
                4,
                json!({ "mode": XCHACHA, "secret_key": secret, "dave_protocol_version": 1,
                    "audio_codec": "opus", "video_codec": "H264" }),
            )
            .unwrap();
        }
    }

    fn package(side: &Side) -> Vec<u8> {
        side.binary.iter().rev().find(|b| b[0] == 26).unwrap()[1..].to_vec()
    }

    /// Commits the viewer into the publisher's group and executes the transition.
    pub fn verify(&mut self) {
        let now = self.now;
        let add = self.server.add(CHANNEL, &Self::package(&self.viewer));
        self.publisher.binary(now, 27, &add).unwrap();
        let proposed = self.publisher.binary.last().unwrap().clone();
        assert_eq!(proposed[0], 28);
        let (commit, welcome) = split(&proposed[1..]);
        let mut body = vec![0, 6];
        body.extend_from_slice(commit);
        self.publisher.binary(now, 29, &body).unwrap();
        let mut body = vec![0, 6];
        body.extend_from_slice(welcome);
        self.viewer.binary(now, 30, &body).unwrap();
        for side in [&mut self.publisher, &mut self.viewer] {
            assert_eq!(side.last(23).unwrap()["transition_id"], 6);
            assert!(!side.session.status().ready, "no media before execute");
            side.text(now, 22, json!({ "transition_id": 6 })).unwrap();
            assert!(side.session.status().ready);
        }
    }

    /// The publisher's opcode 12 and 5 as the server relays them.
    pub fn relay_video(&mut self) {
        let mut d = self.publisher.last(12).unwrap().clone();
        d["user_id"] = json!(PUBLISHER);
        self.viewer.text(self.now, 12, d).unwrap();
        if let Some(mut d) = self.publisher.last(5).cloned() {
            d["user_id"] = json!(PUBLISHER);
            self.viewer.text(self.now, 5, d).unwrap();
        }
    }

    pub fn connect(&mut self) {
        self.negotiate();
        self.verify();
        self.relay_video();
    }

    fn forward(&mut self, data: &[u8]) {
        if is_control(data) {
            assert!(self.publisher.server.unpack_control(data, &mut self.clear));
            self.publisher_reports.push(self.clear.clone());
            let mut out = Vec::new();
            self.viewer
                .server
                .pack_control(&self.clear, &mut out)
                .unwrap();
            self.viewer.datagram(self.now, &out).unwrap();
            return;
        }
        let packet = self
            .publisher
            .server
            .unpack(data, true, &mut self.clear)
            .expect("the publisher's packet opens");
        assert!(data.len() <= 1200, "media fits one datagram");
        let payload = &self.clear[packet.payload.clone()];
        let rtx = packet.payload_type == RTX_PAYLOAD;
        let video = rtx || packet.payload_type == H264_PAYLOAD;
        let sequence = if rtx {
            u16::from_be_bytes([payload[0], payload[1]])
        } else {
            packet.sequence
        };
        let mut out = Vec::new();
        if video {
            assert!(packet.transport_sequence.is_some());
            let header = VideoHeader {
                ssrc: if rtx { VIDEO } else { packet.ssrc },
                sequence,
                timestamp: packet.timestamp,
                marker: packet.marker,
            };
            let repair = rtx.then_some((packet.ssrc, packet.sequence));
            let body = if rtx { &payload[2..] } else { payload };
            self.viewer
                .server
                .pack_video(header, body, repair, &mut out)
                .unwrap();
            if rtx {
                self.repairs += 1;
            } else {
                self.video_packets += 1;
            }
        } else {
            // The server keeps the publisher's audio source.
            let mut header = [0u8; 12];
            header.copy_from_slice(&data[..12]);
            self.viewer
                .server
                .seal(&header, &[payload], &mut out)
                .unwrap();
            self.audio_packets += 1;
        }
        let fate = (self.fate)(&Forwarded {
            rtx,
            video,
            sequence,
        });
        match fate {
            Fate::Deliver => self.viewer.datagram(self.now, &out).unwrap(),
            Fate::Drop => {}
            Fate::Twice => {
                self.viewer.datagram(self.now, &out).unwrap();
                self.viewer.datagram(self.now, &out).unwrap();
            }
            Fate::Late(ms) => self.delayed.push((self.now + ms as u32 * MS, out)),
        }
    }

    fn answer(&mut self, data: &[u8]) {
        assert!(is_control(data), "a viewer only sends reports");
        assert!(self.viewer.server.unpack_control(data, &mut self.clear));
        self.viewer_reports.push(self.clear.clone());
        if self.viewer_unheard {
            return;
        }
        let report = std::mem::take(&mut self.clear);
        self.report(&report);
        self.clear = report;
    }

    /// Delivers one plain RTCP packet to the publisher.
    pub fn report(&mut self, report: &[u8]) {
        let mut out = Vec::new();
        self.publisher
            .server
            .pack_control(report, &mut out)
            .unwrap();
        self.publisher.datagram(self.now, &out).unwrap();
    }

    pub fn step(&mut self) -> Result<(), SessionError> {
        self.now += MS;
        let now = self.now;
        let mut due = 0;
        while due < self.delayed.len() {
            if self.delayed[due].0 <= now {
                let (_, data) = self.delayed.remove(due);
                self.viewer.datagram(now, &data)?;
            } else {
                due += 1;
            }
        }
        let mut wire = std::mem::take(&mut self.wire);
        self.publisher.tick(now)?;
        self.publisher.pump(now, &mut wire)?;
        for data in wire.drain(..) {
            self.forward(&data);
        }
        self.viewer.tick(now)?;
        self.viewer.pump(now, &mut wire)?;
        for data in wire.drain(..) {
            self.answer(&data);
        }
        self.wire = wire;
        Ok(())
    }

    pub fn run(&mut self, ms: u64) {
        for _ in 0..ms {
            self.step().unwrap();
        }
    }

    /// Runs until `done`, failing after `limit` virtual milliseconds.
    pub fn until(&mut self, limit: u64, what: &str, done: impl Fn(&Self) -> bool) {
        for _ in 0..limit {
            if done(self) {
                return;
            }
            self.step().unwrap();
        }
        assert!(done(self), "{what}");
    }
}
