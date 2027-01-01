//! Voice gateway v8 and the media path of one RTC connection, without I/O. Feed it
//! socket messages, datagrams and the clock; send whatever it returns.
//!
//! A v8 resume keeps the UDP socket, DAVE group and sequence counters. Only an
//! established session is retried, and it never identifies again. What a resume
//! cannot fix is reported by [`SessionError::loss`] so the call may join anew.

use super::Credentials;
use crate::audio::{lock, monotonic_ms};
use crate::call::Loss;
use crate::codec::{Mixer, SILENCE};
use crate::dave::{self, Dave, DaveError, MediaKind, PROTOCOL_VERSION, protocol::DaveProtocol};
use crate::packets::{self, Mode, PacketCrypto, PacketError, SsrcTable};
use crate::stream::{Media, Net, check_codecs};
use aaacord_types::Id;
use aaacord_types::diag::{self, DaveFault, Event, Fault};
use aaacord_types::json::Json;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use zeroize::Zeroize;

mod video;

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(25);
pub const RESUME_HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(12);
pub const RESUME_WINDOW: Duration = Duration::from_secs(60);
const DISCOVERY_TIMEOUT: Duration = Duration::from_secs(6);
/// UDP may drop the request or its answer.
const DISCOVERY_RESEND: Duration = Duration::from_secs(1);
const KEEPALIVE: Duration = Duration::from_secs(5);
const FRAME: Duration = Duration::from_millis(20);
const SPEAKING_HOLD: Duration = Duration::from_millis(300);
/// A heartbeat this late means we stalled, and the ACK may be waiting unread.
const LATE: Duration = Duration::from_secs(1);
/// How long a late heartbeat reads before it counts the ACK as missed.
const ACK_GRACE: Duration = Duration::from_secs(1);
/// Five silence frames end a talk spurt, then speaking is cleared.
const TAIL: u8 = 6;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SocketError {
    /// The WebSocket close code, or 0 when there was none.
    #[error("Voice disconnected ({0}). Try rejoining.")]
    Closed(u16),
    #[error("Lost connection to the voice server. Rejoin the call.")]
    Io,
    #[error("Voice connection timed out.")]
    Timeout,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    #[error("Invalid voice hello.")]
    Hello,
    #[error("Unreadable voice message.")]
    Message,
    #[error("Voice protocol already selected.")]
    Reselected,
    #[error("Unexpected voice session.")]
    Unexpected,
    #[error("This call didn’t negotiate DAVE v1.")]
    NoDave,
    #[error("Couldn’t confirm the voice connection resumed.")]
    Resume,
    #[error("You were disconnected from voice.")]
    Disconnected,
    #[error("Voice heartbeat timed out.")]
    Heartbeat,
    #[error("Voice handshake timed out.")]
    Timeout,
    #[error("Audio device disconnected.")]
    Device,
    /// The main gateway ended the join.
    #[error("{0}")]
    Ended(String),
    #[error(transparent)]
    Socket(#[from] SocketError),
    #[error(transparent)]
    Dave(#[from] DaveError),
    #[error(transparent)]
    Packet(#[from] PacketError),
}

impl SessionError {
    /// How the call may recover once this transport has given up. `None` ends it:
    /// refusals, downgrades, being removed and device failures are final.
    pub fn loss(&self) -> Option<Loss> {
        match self {
            // Removed, or the voice server changed: the main gateway may say which.
            Self::Socket(SocketError::Closed(4014 | 4022)) => Some(Loss::Evicted),
            // A refused resume, a session the server forgot and a group we lost.
            Self::Resume
            | Self::Socket(SocketError::Closed(4006 | 4009))
            | Self::Dave(
                DaveError::Unverified | DaveError::Transition | DaveError::Epoch | DaveError::Early,
            ) => Some(Loss::Rejoin),
            error => error.transient().then_some(Loss::Rejoin),
        }
    }

    /// The kind of failure, without any server text.
    pub fn fault(&self) -> Fault {
        match self {
            Self::Socket(SocketError::Closed(code)) => Fault::Closed(*code),
            Self::Socket(SocketError::Io) => Fault::Network,
            Self::Socket(SocketError::Timeout) | Self::Timeout => Fault::Timeout,
            Self::Heartbeat => Fault::HeartbeatTimeout,
            Self::Resume => Fault::ResumeRefused,
            Self::Disconnected => Fault::Removed,
            Self::NoDave => Fault::NoDave,
            Self::Device => Fault::Device,
            Self::Dave(error) => Fault::Dave(match error {
                DaveError::Downgrade => DaveFault::Downgrade,
                DaveError::Version | DaveError::Incompatible => DaveFault::Version,
                DaveError::Transition | DaveError::MissingTransition => DaveFault::Transition,
                DaveError::Epoch | DaveError::InvalidEpoch => DaveFault::Epoch,
                DaveError::Unverified => DaveFault::Unverified,
                DaveError::Early => DaveFault::Early,
                _ => DaveFault::Other,
            }),
            Self::Hello | Self::Message | Self::Reselected | Self::Unexpected | Self::Packet(_) => {
                Fault::Protocol
            }
            Self::Ended(_) => Fault::Other,
        }
    }

    /// Losses a resume may recover from.
    pub fn transient(&self) -> bool {
        matches!(
            self,
            Self::Heartbeat
                | Self::Timeout
                | Self::Socket(
                    SocketError::Io
                        | SocketError::Timeout
                        | SocketError::Closed(
                            0 | 1000 | 1001 | 1006 | 1011 | 1012 | 1013 | 4000 | 4015
                        )
                )
        )
    }
}

/// What to do on the sockets, in order.
#[derive(Clone, Debug, PartialEq)]
pub enum Output {
    Text(String),
    Binary(Vec<u8>),
    ConnectUdp(SocketAddr),
    Datagram(Vec<u8>),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    /// The session description arrived and signaling is up.
    pub connected: bool,
    /// Also has an encrypted peer: media flows. `false` while alone.
    pub ready: bool,
    pub resuming: bool,
    pub privacy_code: Option<String>,
    pub latency_ms: Option<u32>,
}

/// Who has sent audio in the last 300 ms. Cheap to clone for a UI thread.
#[derive(Clone, Default)]
pub struct Talkers(Arc<Mutex<HashMap<Id, Instant>>>);

impl Talkers {
    pub fn speaking(&self, user: &str, now: Instant) -> bool {
        lock(&self.0)
            .get(user)
            .is_some_and(|&at| now.saturating_duration_since(at) < SPEAKING_HOLD)
    }

    fn heard(&self, user: &Id, now: Instant) {
        let mut map = lock(&self.0);
        match map.get_mut(user) {
            Some(at) => *at = now,
            None => {
                map.insert(user.clone(), now);
            }
        }
    }

    fn forget(&self, user: &str) {
        lock(&self.0).remove(user);
    }

    fn clear(&self) {
        lock(&self.0).clear();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Closed,
    AwaitHello,
    AwaitResumed,
    Running,
}

pub struct VoiceSession {
    credentials: Credentials,
    dave: DaveProtocol,
    mixer: Arc<Mutex<Mixer>>,
    talkers: Talkers,
    ssrcs: SsrcTable,
    ssrc: u32,
    mode: Option<Mode>,
    transport: Option<PacketCrypto>,
    phase: Phase,
    sequence: i64,
    connected: bool,
    resuming: bool,
    can_resume: bool,
    server_muted: bool,
    server_deafened: bool,
    handshake_deadline: Option<Instant>,
    discovery_deadline: Option<Instant>,
    next_discovery: Instant,
    heartbeat_every: Duration,
    next_heartbeat: Option<Instant>,
    awaiting_ack: Option<i64>,
    /// The last heartbeat's nonce; the next is larger even if the clock steps back.
    nonce: i64,
    pulse_sent: Instant,
    latency: Option<u32>,
    next_keepalive: Option<Instant>,
    keepalives: u32,
    retry_deadline: Option<Instant>,
    retry_attempt: u32,
    speaking: bool,
    tail: u8,
    next_tail: Instant,
    // Reused every frame.
    sealed: Vec<u8>,
    clear: Vec<u8>,
    plain: Vec<u8>,
    /// `Some` for a stream connection, `None` for voice.
    media: Option<Box<Media>>,
}

fn text(op: u8, d: Value) -> Output {
    Output::Text(json!({ "op": op, "d": d }).to_string())
}

fn push_dave(sends: Vec<dave::protocol::Send>, out: &mut Vec<Output>) {
    for send in sends {
        out.push(match send {
            dave::protocol::Send::Binary { op, payload } => {
                let mut bytes = Vec::with_capacity(payload.len() + 1);
                bytes.push(op);
                bytes.extend_from_slice(&payload);
                Output::Binary(bytes)
            }
            dave::protocol::Send::Json { op, d } => text(op, d),
        });
    }
}

fn number(d: &Value, key: &str) -> Option<u32> {
    d.int(key).and_then(|v| u32::try_from(v).ok())
}

impl VoiceSession {
    pub fn new(
        credentials: Credentials,
        dave: Dave,
        mixer: Arc<Mutex<Mixer>>,
        talkers: Talkers,
        now: Instant,
    ) -> Self {
        Self {
            credentials,
            dave: DaveProtocol::new(dave),
            mixer,
            talkers,
            ssrcs: SsrcTable::default(),
            ssrc: 0,
            mode: None,
            transport: None,
            phase: Phase::Closed,
            sequence: -1,
            connected: false,
            resuming: false,
            can_resume: true,
            server_muted: false,
            server_deafened: false,
            handshake_deadline: None,
            discovery_deadline: None,
            next_discovery: now,
            heartbeat_every: Duration::from_secs(30),
            next_heartbeat: None,
            awaiting_ack: None,
            nonce: 0,
            pulse_sent: now,
            latency: None,
            next_keepalive: None,
            keepalives: 0,
            retry_deadline: None,
            retry_attempt: 0,
            speaking: false,
            tail: 0,
            next_tail: now,
            sealed: Vec::with_capacity(1600),
            clear: Vec::with_capacity(packets::MAX_DATAGRAM),
            plain: Vec::with_capacity(packets::MAX_DATAGRAM),
            media: None,
        }
    }

    pub fn status(&self) -> Status {
        Status {
            connected: self.connected,
            ready: self.ready(),
            resuming: self.resuming,
            privacy_code: self
                .dave
                .group()
                .and_then(|g| g.privacy_code())
                .map(str::to_owned),
            latency_ms: self.latency,
        }
    }

    pub fn ready(&self) -> bool {
        self.connected && self.dave.ready()
    }

    /// Automatic reconnection can be switched off for the account.
    pub fn set_can_resume(&mut self, allowed: bool) {
        self.can_resume = allowed;
    }

    pub fn set_restrictions(&mut self, muted: bool, deafened: bool) {
        self.server_muted = muted;
        self.server_deafened = deafened;
    }

    /// The signaling socket is open: identify, or resume an established session.
    pub fn socket_opened(&mut self, now: Instant, out: &mut Vec<Output>) {
        let c = &self.credentials;
        self.phase = Phase::AwaitHello;
        self.awaiting_ack = None;
        self.next_heartbeat = None;
        if self.resuming {
            self.handshake_deadline = Some(now + RESUME_HANDSHAKE_TIMEOUT);
            out.push(text(
                7,
                json!({
                    "server_id": &*c.server_id,
                    "session_id": &*c.session_id,
                    "token": &*c.token,
                    "seq_ack": self.sequence,
                }),
            ));
        } else {
            self.handshake_deadline = Some(now + HANDSHAKE_TIMEOUT);
            let mut identify = json!({
                "server_id": &*c.server_id,
                "channel_id": &*c.channel_id,
                "user_id": &*c.user_id,
                "session_id": &*c.session_id,
                "token": &*c.token,
                "max_dave_protocol_version": PROTOCOL_VERSION,
            });
            if self.media.is_some() {
                Media::identify(&mut identify);
            }
            out.push(text(0, identify));
        }
    }

    /// The signaling socket failed or could not open. Returns how long to wait before
    /// opening another, or the error that ends the call.
    pub fn socket_lost(
        &mut self,
        now: Instant,
        error: SessionError,
    ) -> Result<Duration, SessionError> {
        self.phase = Phase::Closed;
        self.handshake_deadline = None;
        self.next_heartbeat = None;
        let stream = self.media.is_some();
        diag::record(Event::VoiceLost {
            stream,
            fault: error.fault(),
        });
        if !(self.connected || self.resuming) || !self.can_resume || !error.transient() {
            return Err(error);
        }
        self.connected = false;
        self.resuming = true;
        self.latency = None;
        self.talkers.clear();
        let deadline = *self.retry_deadline.get_or_insert(now + RESUME_WINDOW);
        if now >= deadline {
            return Err(error);
        }
        let backoff = Duration::from_millis((100u64 << self.retry_attempt.min(5)).min(4000));
        self.retry_attempt += 1;
        diag::record(Event::VoiceResume {
            stream,
            attempt: self.retry_attempt,
        });
        Ok(backoff.min(deadline - now))
    }

    pub fn text(
        &mut self,
        now: Instant,
        message: &str,
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        let packet: Value = serde_json::from_str(message).map_err(|_| SessionError::Message)?;
        let op = packet.int("op").unwrap_or(-1);
        let d = packet.field("d");
        match self.phase {
            Phase::Closed => return Ok(()),
            Phase::AwaitHello => return self.hello(now, op, d),
            Phase::AwaitResumed if op == 9 => return self.resumed(out),
            // These start a session: the resume was not taken up.
            Phase::AwaitResumed if matches!(op, 2 | 4 | 8) => return Err(SessionError::Resume),
            // Anything else may be a missed message, replayed before op 9.
            Phase::AwaitResumed | Phase::Running => {}
        }
        if let Some(sequence) = packet.int("seq").filter(|&n| n >= 0) {
            self.sequence = sequence;
        }
        match op {
            2 => self.select(now, d, out)?,
            4 => self.description(now, d, out)?,
            5 => {
                if let Some(viewer) = self.media.as_deref_mut().and_then(Media::viewer) {
                    viewer.speaker(d);
                }
                let user = d.str_("user_id");
                if let Some(ssrc) = number(d, "ssrc").filter(|_| !user.is_empty()) {
                    self.ssrcs.set(ssrc, user);
                    if d.int("speaking") == Some(0) {
                        self.talkers.forget(user);
                    }
                }
            }
            6 => {
                if let Some(ack) = d.as_i64().or_else(|| d.int("t"))
                    && self.awaiting_ack == Some(ack)
                {
                    self.awaiting_ack = None;
                    let elapsed = now.saturating_duration_since(self.pulse_sent).as_millis();
                    self.latency = Some(u32::try_from(elapsed).unwrap_or(u32::MAX));
                }
            }
            11 => {
                for user in d.list("user_ids") {
                    if let Some(user) = user.as_str() {
                        self.dave.join(user)?;
                    }
                }
                // A new viewer needs the layer again, and a keyframe.
                if self.connected && self.media.as_ref().is_some_and(|m| m.publishing()) {
                    self.announce(out);
                }
            }
            12 if self.media.is_some() => {
                // A peer past the participant limit is left out, not fatal.
                let _ = self.dave.join(d.str_("user_id"));
                if let Some(viewer) = self.media.as_deref_mut().and_then(Media::viewer)
                    && viewer.video(d)
                    && self.connected
                {
                    out.push(text(15, viewer.wants()));
                }
            }
            13 => {
                let user = d.str_("user_id");
                self.dave.leave(user)?;
                self.ssrcs.remove_user(user);
                self.talkers.forget(user);
                if let Some(media) = &self.media {
                    // The mixer is the call's: a stream never removes its speakers.
                    if user == &*self.credentials.user_id || media.owner() == Some(user) {
                        return Err(SessionError::Ended("Stream ended.".into()));
                    }
                } else {
                    lock(&self.mixer).remove(user);
                    if user == &*self.credentials.user_id {
                        return Err(SessionError::Disconnected);
                    }
                }
            }
            14 if self.media.is_some() => check_codecs(d)?,
            15 => {
                if let Some(publisher) = self.media.as_deref_mut().and_then(Media::publisher)
                    && publisher.quality(d)
                    && self.connected
                {
                    self.announce(out);
                }
            }
            21 | 22 | 24 => {
                let mut sends = Vec::new();
                self.dave.json(op, d, &mut sends)?;
                push_dave(sends, out);
            }
            _ => {}
        }
        Ok(())
    }

    pub fn binary(&mut self, message: &[u8], out: &mut Vec<Output>) -> Result<(), SessionError> {
        match self.phase {
            Phase::Closed => return Ok(()),
            Phase::AwaitHello => return Err(SessionError::Hello),
            Phase::AwaitResumed | Phase::Running => {}
        }
        if message.len() < 4 {
            return Err(SessionError::Message);
        }
        self.sequence = i64::from(u16::from_be_bytes([message[0], message[1]]));
        let mut sends = Vec::new();
        self.dave.binary(message[2], &message[3..], &mut sends)?;
        push_dave(sends, out);
        Ok(())
    }

    fn hello(&mut self, now: Instant, op: i64, d: &Value) -> Result<(), SessionError> {
        let interval = d
            .field("heartbeat_interval")
            .as_f64()
            .filter(|ms| op == 8 && (1000.0..=180_000.0).contains(ms))
            .ok_or(SessionError::Hello)?;
        self.heartbeat_every = Duration::from_millis(interval as u64);
        self.next_heartbeat = Some(now + self.heartbeat_every);
        self.phase = if self.resuming {
            Phase::AwaitResumed
        } else {
            Phase::Running
        };
        Ok(())
    }

    fn resumed(&mut self, out: &mut Vec<Output>) -> Result<(), SessionError> {
        // Clear any speaking flag left by the lost connection before opening audio.
        self.speaking = false;
        self.tail = 0;
        if self.media.is_some() {
            self.announce(out);
        } else {
            out.push(self.speaking_message(false));
        }
        self.phase = Phase::Running;
        self.resuming = false;
        self.connected = true;
        self.handshake_deadline = None;
        self.retry_deadline = None;
        self.retry_attempt = 0;
        diag::record(Event::VoiceResumed {
            stream: self.media.is_some(),
        });
        Ok(())
    }

    fn speaking_message(&self, speaking: bool) -> Output {
        text(
            5,
            json!({ "speaking": u8::from(speaking), "delay": 0, "ssrc": self.ssrc }),
        )
    }

    /// Opcode 2: choose a transport, create the DAVE group and discover our address.
    fn select(
        &mut self,
        now: Instant,
        d: &Value,
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        let ssrc = number(d, "ssrc");
        if self.dave.group().is_some() {
            return match ssrc {
                Some(previous) if previous == self.ssrc => Ok(()),
                _ => Err(SessionError::Reselected),
            };
        }
        self.ssrc = ssrc.ok_or(SessionError::Message)?;
        let mode = Mode::choose(d.list("modes").iter().filter_map(Value::as_str))?;
        self.mode = Some(mode);
        self.dave.create(
            self.credentials.media_group,
            &self.credentials.user_id,
            self.ssrc,
        )?;
        if let (Some(media), Some(group)) = (&mut self.media, self.dave.group_mut()) {
            media.discover(d, self.ssrc, group)?;
        }
        let ip: IpAddr = d.str_("ip").parse().map_err(|_| SessionError::Message)?;
        let port = number(d, "port")
            .and_then(|p| u16::try_from(p).ok())
            .filter(|&p| p != 0)
            .ok_or(SessionError::Message)?;
        self.discovery_deadline = Some(now + DISCOVERY_TIMEOUT);
        out.push(Output::ConnectUdp(SocketAddr::new(ip, port)));
        self.discover(now, out);
        Ok(())
    }

    fn discover(&mut self, now: Instant, out: &mut Vec<Output>) {
        self.next_discovery = now + DISCOVERY_RESEND;
        out.push(Output::Datagram(
            packets::discovery_request(self.ssrc).to_vec(),
        ));
    }

    /// Opcode 4: the transport key. Publishes our MLS key package.
    fn description(
        &mut self,
        now: Instant,
        d: &Value,
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        let mode = self.mode.ok_or(SessionError::Unexpected)?;
        if self.transport.is_some()
            || d.str_("mode") != mode.name()
            || self.dave.group().is_none()
            || self.discovery_deadline.is_some()
        {
            return Err(SessionError::Unexpected);
        }
        if d.int("dave_protocol_version") != Some(i64::from(PROTOCOL_VERSION)) {
            return Err(SessionError::NoDave);
        }
        if self.media.is_some() {
            check_codecs(d)?;
        }
        let list = d.list("secret_key");
        let mut secret: Vec<u8> = Vec::with_capacity(list.len());
        secret.extend(
            list.iter()
                .filter_map(|v| v.as_u64().and_then(|b| u8::try_from(b).ok())),
        );
        let crypto = PacketCrypto::new(self.ssrc, mode, &secret);
        secret.zeroize();
        self.transport = Some(crypto?);
        push_dave(vec![self.dave.begin()?], out);
        self.announce(out);
        self.connected = true;
        self.handshake_deadline = None;
        self.next_keepalive.get_or_insert(now + KEEPALIVE);
        Ok(())
    }

    /// A datagram from the voice server: the discovery reply, then media.
    pub fn datagram(
        &mut self,
        now: Instant,
        data: &[u8],
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        if self.discovery_deadline.is_some() {
            // Anything else that reaches the port is not ours to fail on.
            let Ok(address) = packets::parse_discovery(self.ssrc, data) else {
                return Ok(());
            };
            let mode = self.mode.ok_or(SessionError::Unexpected)?;
            self.discovery_deadline = None;
            let mut select = json!({
                "protocol": "udp",
                "data": {
                    "address": address.ip().to_string(),
                    "port": address.port(),
                    "mode": mode.name(),
                },
            });
            if let Some(media) = &self.media {
                media.protocol(&mut select)?;
            }
            out.push(text(1, select));
            return Ok(());
        }
        if self.media.is_some() {
            let ready = self.ready();
            if let (true, Some(media), Some(crypto), Some(group)) = (
                ready,
                &mut self.media,
                &mut self.transport,
                self.dave.group_mut(),
            ) {
                media.receive(now, data, Net { crypto, group }, &mut self.clear)?;
            }
            return Ok(());
        }
        if !self.ready() || self.server_deafened {
            return Ok(());
        }
        let Some(transport) = &self.transport else {
            return Ok(());
        };
        let Some(packet) = transport.unpack(data, false, &mut self.clear) else {
            return Ok(());
        };
        let Some(user) = self.ssrcs.get(packet.ssrc) else {
            return Ok(());
        };
        let Some(group) = self.dave.group_mut() else {
            return Ok(());
        };
        if !group.decrypt(
            user,
            MediaKind::Audio,
            &self.clear[packet.payload],
            &mut self.plain,
        ) {
            return Ok(());
        }
        if self.plain != SILENCE {
            self.talkers.heard(user, now);
        }
        lock(&self.mixer).push(user, packet.sequence, &self.plain, monotonic_ms());
        Ok(())
    }

    /// Seals one Opus frame into `packet`. `false` means nothing may be sent.
    fn seal(&mut self, opus: &[u8], packet: &mut Vec<u8>) -> Result<bool, SessionError> {
        if !self.ready() || self.server_muted || self.server_deafened {
            return Ok(false);
        }
        let (Some(group), Some(transport)) = (self.dave.group_mut(), &mut self.transport) else {
            return Ok(false);
        };
        if !group.encrypt(MediaKind::Audio, opus, &mut self.sealed)? {
            return Ok(false);
        }
        transport.pack_audio(&self.sealed, packet)?;
        Ok(true)
    }

    /// One microphone frame. Speaking is announced on `out` before the first packet of
    /// a talk spurt. `true` means `packet` holds a datagram to send.
    pub fn speak(
        &mut self,
        opus: &[u8],
        out: &mut Vec<Output>,
        packet: &mut Vec<u8>,
    ) -> Result<bool, SessionError> {
        if !self.connected {
            return Ok(false);
        }
        self.tail = 0;
        if !self.speaking {
            self.speaking = true;
            out.push(self.speaking_message(true));
        }
        self.seal(opus, packet)
    }

    /// The talk spurt ended: [`VoiceSession::tick`] sends the closing silence.
    pub fn quiet(&mut self, now: Instant) {
        if self.speaking && self.tail == 0 {
            self.tail = TAIL;
            self.next_tail = now;
        }
    }

    pub fn speaking(&self) -> bool {
        self.speaking
    }

    /// When [`VoiceSession::tick`] next has work.
    pub fn next_tick(&self) -> Option<Instant> {
        [
            self.handshake_deadline,
            self.discovery_deadline,
            self.discovery_deadline.map(|_| self.next_discovery),
            self.next_heartbeat,
            self.next_keepalive,
            (self.tail > 0).then_some(self.next_tail),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    /// Runs whatever is due. A heartbeat or handshake error should go to
    /// [`VoiceSession::socket_lost`]; anything else ends the call.
    pub fn tick(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), SessionError> {
        let due = |at: Option<Instant>| at.is_some_and(|at| now >= at);
        if due(self.discovery_deadline) {
            self.discovery_deadline = None;
            return Err(SessionError::Timeout);
        }
        if self.discovery_deadline.is_some() && now >= self.next_discovery {
            self.discover(now, out);
        }
        if due(self.handshake_deadline) {
            self.handshake_deadline = None;
            return Err(SessionError::Timeout);
        }
        if due(self.next_keepalive) {
            // Preserves the UDP mapping while muted or alone. Its counter is
            // independent of the media and signaling sequences.
            let mut ping = vec![0u8; 8];
            ping[..4].copy_from_slice(&self.keepalives.to_le_bytes());
            self.keepalives = self.keepalives.wrapping_add(1);
            self.next_keepalive = Some(now + KEEPALIVE);
            out.push(Output::Datagram(ping));
        }
        if self.tail > 0 && now >= self.next_tail {
            self.tail -= 1;
            if self.tail > 0 && self.ready() {
                let mut packet = Vec::new();
                if self.seal(&SILENCE, &mut packet)? {
                    out.push(Output::Datagram(packet));
                }
                self.next_tail = now + FRAME;
            } else {
                self.tail = 0;
                self.speaking = false;
                if self.connected {
                    out.push(self.speaking_message(false));
                }
            }
        }
        if due(self.next_heartbeat) {
            if self.awaiting_ack.is_some() {
                if self.next_heartbeat.is_some_and(|at| now >= at + LATE) {
                    self.next_heartbeat = Some(now + ACK_GRACE);
                    return Ok(());
                }
                self.next_heartbeat = None;
                return Err(SessionError::Heartbeat);
            }
            let wall = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |d| d.as_millis() as i64);
            let time = wall.max(self.nonce + 1);
            self.nonce = time;
            self.pulse_sent = now;
            self.awaiting_ack = Some(time);
            self.next_heartbeat = Some(now + self.heartbeat_every);
            out.push(text(3, json!({ "t": time, "seq_ack": self.sequence })));
        }
        Ok(())
    }
}
