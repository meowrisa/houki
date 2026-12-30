use aaacord_voice::codec::{Mixer, SAMPLES};
use aaacord_voice::dave::{DLL_SHA256, Dave, DaveGroup, MediaKind, Outcome};
use aaacord_voice::gateway::{Credentials, Output, SessionError, Talkers, VoiceJoin, VoiceSession};
use aaacord_voice::packets::{Mode, PacketCrypto, XCHACHA};
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
#[cfg(not(target_os = "linux"))]
use std::path::Path;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub const CHANNEL: u64 = 12345;

/// The pinned library from the build environment, checked before it is loaded.
pub fn dave() -> Dave {
    static DAVE: OnceLock<Dave> = OnceLock::new();
    DAVE.get_or_init(|| {
        #[cfg(not(target_os = "linux"))]
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../.tools/dave-1.3.0/bin/libdave.dll");
        #[cfg(target_os = "linux")]
        let path = std::path::PathBuf::from(
            std::env::var_os("HOUKI_DEV_LIBDAVE").expect("run the voice tests in nix develop"),
        );
        Dave::load_verified(&path, DLL_SHA256).expect("install the pinned libdave test fixture")
    })
    .clone()
}

pub fn tone(frames: usize, hz: f64) -> Vec<i16> {
    (0..frames * SAMPLES)
        .map(|i| (12_000.0 * (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin()) as i16)
        .collect()
}

pub fn random<const N: usize>() -> [u8; N] {
    let mut bytes = [0u8; N];
    getrandom::fill(&mut bytes).unwrap();
    bytes
}

fn vector(bytes: &[u8]) -> Vec<u8> {
    assert!(bytes.len() < 16_384, "test fixture too large");
    let mut out = Vec::with_capacity(bytes.len() + 2);
    if bytes.len() < 64 {
        out.push(bytes.len() as u8);
    } else {
        out.push(0x40 | (bytes.len() >> 8) as u8);
        out.push(bytes.len() as u8);
    }
    out.extend_from_slice(bytes);
    out
}

/// A local RFC 9420 external sender, equivalent to libdave's
/// `cpp/test/external_sender.cpp`, with a fresh ephemeral credential.
pub struct MediaServer(SigningKey);

impl MediaServer {
    pub fn new() -> Self {
        loop {
            if let Ok(key) = SigningKey::from_slice(&random::<32>()) {
                return Self(key);
            }
        }
    }

    pub fn external(&self) -> Vec<u8> {
        let point = self.0.verifying_key().to_encoded_point(false);
        let mut out = vector(point.as_bytes());
        out.extend_from_slice(&[0, 1, 4, 0, 1, 1, 0]);
        out
    }

    /// An add proposal for the member that published `package`.
    pub fn add(&self, channel: u64, package: &[u8]) -> Vec<u8> {
        let mut content = vec![0, 1, 0, 1];
        content.extend(vector(&channel.to_be_bytes()));
        content.extend_from_slice(&[0; 8]);
        content.extend_from_slice(&[2, 0, 0, 0, 0, 0, 2, 0, 1]);
        content.extend_from_slice(package);
        let mut signed = vector(b"MLS 1.0 FramedContentTBS");
        signed.extend(vector(&content));
        let signature: Signature = self.0.sign(&signed);
        content.extend(vector(signature.to_der().as_bytes()));
        let mut out = vec![0];
        out.extend(vector(&content));
        out
    }
}

/// The group has one new member. Locate its P256 welcome by validating both
/// length-prefixed vectors rather than depending on the DER signature size.
pub fn split(message: &[u8]) -> (&[u8], &[u8]) {
    fn end(bytes: &[u8], mut offset: usize) -> usize {
        let Some(&first) = bytes.get(offset) else {
            return usize::MAX;
        };
        offset += 1;
        if first < 64 {
            return offset + usize::from(first);
        }
        match bytes.get(offset) {
            Some(&second) if first < 128 => {
                offset + 1 + (usize::from(first & 63) << 8) + usize::from(second)
            }
            _ => usize::MAX,
        }
    }
    for i in 40..message.len().saturating_sub(8) {
        if message[i] == 0
            && message[i + 1] == 2
            && message[i + 4] == 32
            && end(message, end(message, i + 2)) == message.len()
        {
            return message.split_at(i);
        }
    }
    panic!("missing MLS welcome");
}

pub struct Pair {
    pub server: MediaServer,
    pub host: DaveGroup,
    pub peer: DaveGroup,
}

impl Pair {
    /// Two members that know each other, with nothing committed yet.
    pub fn new() -> Self {
        let server = MediaServer::new();
        let mut host = DaveGroup::new(&dave(), CHANNEL, "101", 701).unwrap();
        let peer = DaveGroup::new(&dave(), CHANNEL, "102", 702).unwrap();
        host.external_sender(&server.external());
        host.begin().unwrap();
        Self { server, host, peer }
    }

    /// Commits the peer into the host's group under `transition` and returns both
    /// outcomes.
    pub fn commit(&mut self, transition: u16) -> (Outcome, Outcome) {
        let package = self.peer.begin().unwrap();
        self.peer.external_sender(&self.server.external());
        self.host.member("102", true).unwrap();
        self.peer.member("101", true).unwrap();
        let messages = self
            .host
            .propose(&self.server.add(CHANNEL, &package))
            .unwrap();
        assert!(!messages.is_empty(), "DAVE generated a commit and welcome");
        let (commit, welcome) = split(&messages);
        (
            self.host.commit(transition, false, commit).unwrap(),
            self.peer.commit(transition, true, welcome).unwrap(),
        )
    }

    /// Both members ready to exchange media.
    pub fn ready() -> Self {
        let mut pair = Self::new();
        assert_eq!(pair.commit(0), (Outcome::Applied, Outcome::Applied));
        pair
    }
}

pub const SSRC: u32 = 701;
pub const REMOTE_SSRC: u32 = 702;

/// A guild join that has received both gateway events.
pub fn credentials() -> Credentials {
    let mut join = VoiceJoin::new(Some("100".into()), "12345".into(), "101".into());
    join.receive(
        "VOICE_STATE_UPDATE",
        &json!({ "guild_id": "100", "channel_id": "12345", "user_id": "101", "session_id": "voice" }),
    );
    join.receive(
        "VOICE_SERVER_UPDATE",
        &json!({ "guild_id": "100", "token": "fixture", "endpoint": "example.discord.media" }),
    );
    join.credentials().unwrap()
}

pub fn select(port: u16) -> Value {
    json!({ "ssrc": SSRC, "ip": "127.0.0.1", "port": port, "modes": [XCHACHA] })
}

pub fn description(secret: &[u8], dave_version: u8) -> Value {
    json!({ "mode": XCHACHA, "secret_key": secret, "dave_protocol_version": dave_version })
}

pub fn discovery_reply(request: &[u8], port: u16) -> Vec<u8> {
    let mut reply = request.to_vec();
    reply[1] = 2;
    reply[8..17].copy_from_slice(b"127.0.0.1");
    reply[72..74].copy_from_slice(&port.to_be_bytes());
    reply
}

/// The other participant and the voice server's side of the group.
pub struct Remote {
    pub server: MediaServer,
    pub group: DaveGroup,
    pub crypto: PacketCrypto,
    pub secret: [u8; 32],
}

impl Remote {
    pub fn new() -> Self {
        let server = MediaServer::new();
        let secret = random::<32>();
        Self {
            group: DaveGroup::new(&dave(), CHANNEL, "102", REMOTE_SSRC).unwrap(),
            crypto: PacketCrypto::new(REMOTE_SSRC, Mode::XChaCha, &secret).unwrap(),
            server,
            secret,
        }
    }

    /// Answers our external sender setup with an add proposal.
    pub fn propose(&mut self) -> Vec<u8> {
        self.group.external_sender(&self.server.external());
        self.group.member("101", true).unwrap();
        let package = self.group.begin().unwrap();
        self.server.add(CHANNEL, &package)
    }

    /// Seals one Opus frame as a media datagram.
    pub fn packet(&mut self, opus: &[u8]) -> Vec<u8> {
        let (mut protected, mut wire) = (Vec::new(), Vec::new());
        assert!(
            self.group
                .encrypt(MediaKind::Audio, opus, &mut protected)
                .unwrap()
        );
        self.crypto.pack_audio(&protected, &mut wire).unwrap();
        wire
    }

    /// Opens a datagram we sent.
    pub fn open(&mut self, datagram: &[u8]) -> Vec<u8> {
        let (mut clear, mut opus) = (Vec::new(), Vec::new());
        let packet = self.crypto.unpack(datagram, false, &mut clear).unwrap();
        assert_eq!(packet.ssrc, SSRC);
        assert!(
            self.group
                .decrypt("101", MediaKind::Audio, &clear[packet.payload], &mut opus)
        );
        opus
    }
}

pub fn texts(out: &[Output]) -> Vec<Value> {
    out.iter()
        .filter_map(|o| match o {
            Output::Text(text) => Some(serde_json::from_str(text).unwrap()),
            _ => None,
        })
        .collect()
}

pub fn binaries(out: &[Output]) -> Vec<&[u8]> {
    out.iter()
        .filter_map(|o| match o {
            Output::Binary(data) => Some(&data[..]),
            _ => None,
        })
        .collect()
}

pub fn datagrams(out: &[Output]) -> Vec<&[u8]> {
    out.iter()
        .filter_map(|o| match o {
            Output::Datagram(data) => Some(&data[..]),
            _ => None,
        })
        .collect()
}

/// A [`VoiceSession`] driven by hand.
pub struct Rig {
    pub session: VoiceSession,
    pub remote: Remote,
    pub mixer: Arc<Mutex<Mixer>>,
    pub talkers: Talkers,
    pub now: Instant,
    pub out: Vec<Output>,
}

impl Rig {
    pub fn new() -> Self {
        let mixer = Arc::new(Mutex::new(Mixer::new()));
        let talkers = Talkers::default();
        let now = Instant::now();
        Self {
            session: VoiceSession::new(credentials(), dave(), mixer.clone(), talkers.clone(), now),
            remote: Remote::new(),
            mixer,
            talkers,
            now,
            out: Vec::new(),
        }
    }

    pub fn open(&mut self) {
        self.out.clear();
        self.session.socket_opened(self.now, &mut self.out);
    }

    pub fn text(&mut self, op: u8, d: Value) -> Result<(), SessionError> {
        self.out.clear();
        self.session.text(
            self.now,
            &json!({ "op": op, "d": d }).to_string(),
            &mut self.out,
        )
    }

    pub fn binary(&mut self, sequence: u16, op: u8, body: &[u8]) -> Result<(), SessionError> {
        self.out.clear();
        let mut message = sequence.to_be_bytes().to_vec();
        message.push(op);
        message.extend_from_slice(body);
        self.session.binary(&message, &mut self.out)
    }

    pub fn datagram(&mut self, data: &[u8]) -> Result<(), SessionError> {
        self.out.clear();
        self.session.datagram(self.now, data, &mut self.out)
    }

    pub fn tick(&mut self, after: Duration) -> Result<(), SessionError> {
        self.now += after;
        self.out.clear();
        self.session.tick(self.now, &mut self.out)
    }

    pub fn hello(&mut self) {
        self.open();
        self.text(8, json!({ "heartbeat_interval": 30_000 }))
            .unwrap();
    }

    /// Through the session description: connected but alone.
    pub fn connect(&mut self) {
        self.hello();
        self.text(2, select(55_555)).unwrap();
        let reply = discovery_reply(datagrams(&self.out)[0], 55_555);
        self.datagram(&reply).unwrap();
        assert_eq!(texts(&self.out)[0]["op"], 1);
        let secret = self.remote.secret;
        self.text(4, description(&secret, 1)).unwrap();
        assert_eq!(binaries(&self.out)[0][0], 26);
    }

    /// With an encrypted peer: media flows.
    pub fn establish(&mut self) {
        self.connect();
        self.text(11, json!({ "user_ids": ["102"] })).unwrap();
        let external = self.remote.server.external();
        self.binary(2, 25, &external).unwrap();
        let add = self.remote.propose();
        self.binary(3, 27, &add).unwrap();
        let proposed = binaries(&self.out)[0].to_vec();
        assert_eq!(proposed[0], 28);
        let (commit, welcome) = split(&proposed[1..]);
        let mut body = vec![0, 6];
        body.extend_from_slice(commit);
        self.binary(4, 29, &body).unwrap();
        assert_eq!(texts(&self.out)[0]["d"]["transition_id"], 6);
        assert!(!self.session.ready());
        self.remote.group.commit(6, true, welcome).unwrap();
        self.remote.group.execute(6).unwrap();
        self.text(22, json!({ "transition_id": 6 })).unwrap();
        self.text(
            5,
            json!({ "user_id": "102", "ssrc": REMOTE_SSRC, "speaking": 1 }),
        )
        .unwrap();
        assert!(self.session.ready());
    }
}
