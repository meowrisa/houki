//! A voice server for up to a handful of clients, without I/O: the voice gateway
//! protocol, the DAVE external sender and media forwarding.

use aaacord_voice::dave::{DLL_SHA256, Dave};
use aaacord_voice::packets::XCHACHA;
use p256::ecdsa::signature::Signer;
use p256::ecdsa::{Signature, SigningKey};
use serde_json::{Value, json};
#[cfg(not(target_os = "linux"))]
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, PoisonError};
use tokio::sync::mpsc;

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

/// A local RFC 9420 external sender, as in the voice crate's tests, with a fixed key.
struct External(SigningKey);

impl External {
    fn new() -> Self {
        Self(SigningKey::from_slice(&[7; 32]).unwrap())
    }

    fn package(&self) -> Vec<u8> {
        let point = self.0.verifying_key().to_encoded_point(false);
        let mut out = vector(point.as_bytes());
        out.extend_from_slice(&[0, 1, 4, 0, 1, 1, 0]);
        out
    }

    fn add(&self, channel: u64, epoch: u64, package: &[u8]) -> Vec<u8> {
        let mut proposal = vec![0, 1];
        proposal.extend_from_slice(package);
        self.propose(channel, epoch, &proposal)
    }

    fn remove(&self, channel: u64, epoch: u64, leaf: u32) -> Vec<u8> {
        let mut proposal = vec![0, 3];
        proposal.extend_from_slice(&leaf.to_be_bytes());
        self.propose(channel, epoch, &proposal)
    }

    fn propose(&self, channel: u64, epoch: u64, proposal: &[u8]) -> Vec<u8> {
        let mut content = vec![0, 1, 0, 1];
        content.extend(vector(&channel.to_be_bytes()));
        content.extend_from_slice(&epoch.to_be_bytes());
        content.extend_from_slice(&[2, 0, 0, 0, 0, 0, 2]);
        content.extend_from_slice(proposal);
        let mut signed = vector(b"MLS 1.0 FramedContentTBS");
        signed.extend(vector(&content));
        let signature: Signature = self.0.sign(&signed);
        content.extend(vector(signature.to_der().as_bytes()));
        let mut out = vec![0];
        out.extend(vector(&content));
        out
    }
}

/// Splits a commit from its P256 welcome by validating both length-prefixed vectors.
fn split(message: &[u8]) -> (&[u8], &[u8]) {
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

pub enum Down {
    Text(String),
    Binary(Vec<u8>),
    Close(u16),
}

struct Peer {
    down: Option<mpsc::UnboundedSender<Down>>,
    media: Option<mpsc::UnboundedSender<Vec<u8>>>,
    user: String,
    session: String,
    ssrc: u32,
    seq: u16,
    package: Vec<u8>,
    joined: bool,
    speaking: Option<u64>,
    /// The last opcode 12, for members who join later.
    video: Option<Value>,
}

impl Peer {
    fn text(&self, op: u8, d: Value) {
        if let Some(down) = &self.down {
            let _ = down.send(Down::Text(json!({ "op": op, "d": d }).to_string()));
        }
    }

    fn binary(&mut self, op: u8, body: &[u8]) {
        self.seq += 1;
        let mut message = self.seq.to_be_bytes().to_vec();
        message.push(op);
        message.extend_from_slice(body);
        if let Some(down) = &self.down {
            let _ = down.send(Down::Binary(message));
        }
    }
}

struct Transition {
    id: u16,
    ready: usize,
}

pub struct VoiceServer {
    external: External,
    channel: u64,
    peers: Vec<Peer>,
    transitions: u16,
    pending: Option<Transition>,
    /// The group's epoch and who holds each leaf.
    epoch: u64,
    leaves: Vec<Option<String>>,
    /// The UDP port announced to clients.
    pub port: u16,
    /// Every text opcode received, per user.
    pub received: Vec<(String, i64)>,
    /// Media datagrams received, per user.
    pub media: Vec<String>,
    /// Where stream connections go, with a group of their own.
    pub streams: Option<Server>,
}

pub type Server = Arc<Mutex<VoiceServer>>;

pub fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

impl VoiceServer {
    /// One voice channel, whose id is the encrypted group's id.
    pub fn new(channel: u64) -> Server {
        Arc::new(Mutex::new(Self {
            external: External::new(),
            channel,
            peers: Vec::new(),
            transitions: 0,
            pending: None,
            epoch: 0,
            leaves: Vec::new(),
            port: 55_555,
            received: Vec::new(),
            media: Vec::new(),
            streams: None,
        }))
    }

    pub fn connect(&mut self, down: mpsc::UnboundedSender<Down>) -> usize {
        let index = self.peers.len();
        self.peers.push(Peer {
            down: Some(down),
            media: None,
            user: String::new(),
            session: String::new(),
            ssrc: 700 + index as u32,
            seq: 0,
            package: Vec::new(),
            joined: false,
            speaking: None,
            video: None,
        });
        self.peers[index].text(8, json!({ "heartbeat_interval": 30_000 }));
        index
    }

    /// The users connected right now.
    pub fn users(&self) -> Vec<String> {
        self.peers
            .iter()
            .filter(|p| p.down.is_some() && !p.user.is_empty())
            .map(|p| p.user.clone())
            .collect()
    }

    pub fn count(&self, user: &str, op: i64) -> usize {
        self.received
            .iter()
            .filter(|(u, o)| u == user && *o == op)
            .count()
    }

    fn find(&self, user: &str) -> Option<usize> {
        self.peers
            .iter()
            .position(|p| p.down.is_some() && p.user == user)
    }

    /// What `user` last announced as speaking.
    pub fn speaking(&self, user: &str) -> Option<u64> {
        self.find(user).and_then(|i| self.peers[i].speaking)
    }

    /// Drops a client's socket with a resumable close.
    pub fn interrupt(&mut self, user: &str) {
        if let Some(i) = self.find(user)
            && let Some(down) = self.peers[i].down.take()
        {
            let _ = down.send(Down::Close(4015));
        }
    }

    /// Ends a client's connection with `code`, as the server does when it will not
    /// take it back.
    pub fn close(&mut self, user: &str, code: u16) {
        if let Some(i) = self.find(user)
            && let Some(down) = self.peers[i].down.take()
        {
            let _ = down.send(Down::Close(code));
            self.depart(i);
        }
    }

    /// The client closed its socket. Ignored after [`VoiceServer::interrupt`].
    pub fn closed(&mut self, index: usize) {
        // A resumed socket belongs to the member that first identified.
        let index = self.resolve(index);
        if self.peers[index].down.take().is_some() {
            self.depart(index);
        }
    }

    fn depart(&mut self, index: usize) {
        let user = self.peers[index].user.clone();
        self.peers[index].user.clear();
        self.peers[index].package.clear();
        if self.peers[index].joined {
            self.peers[index].joined = false;
            for peer in self.peers.iter().filter(|p| p.joined) {
                peer.text(13, json!({ "user_id": user }));
            }
            // And have whoever stays commit the removal.
            let leaf = self.leaves.iter().position(|l| l.as_ref() == Some(&user));
            let host = self.peers.iter().position(|p| p.joined);
            if let Some((leaf, host)) = leaf.zip(host) {
                self.leaves[leaf] = None;
                let proposal = self.external.remove(self.channel, self.epoch, leaf as u32);
                self.peers[host].binary(27, &proposal);
            } else if host.is_none() {
                self.epoch = 0;
                self.leaves.clear();
            }
        }
    }

    pub fn text(&mut self, index: usize, message: &str) {
        let packet: Value = serde_json::from_str(message).unwrap();
        let op = packet["op"].as_i64().unwrap();
        let d = &packet["d"];
        if op == 0 {
            self.peers[index].user = d["user_id"].as_str().unwrap().into();
            self.peers[index].session = d["session_id"].as_str().unwrap().into();
        }
        // A resume arrives on a new socket, before we know whose it is.
        let sender = match op {
            7 => self
                .peers
                .iter()
                .find(|p| d["session_id"] == p.session.as_str() && !p.user.is_empty())
                .map(|p| p.user.clone())
                .unwrap_or_default(),
            _ => self.peers[index].user.clone(),
        };
        self.received.push((sender, op));
        match op {
            0 => {
                let ssrc = self.peers[index].ssrc;
                let port = self.port;
                self.peers[index].text(
                    2,
                    json!({
                        "ssrc": ssrc, "ip": "127.0.0.1", "port": port, "modes": [XCHACHA],
                        "streams": [{ "rid": "100", "ssrc": ssrc + 100, "rtx_ssrc": ssrc + 200 }],
                    }),
                );
            }
            7 => {
                let session = d["session_id"].as_str().unwrap();
                let old = self
                    .peers
                    .iter()
                    .position(|p| p.session == session && !p.user.is_empty())
                    .expect("a session to resume");
                let down = self.peers[index].down.take();
                let previous = &mut self.peers[old];
                previous.down = down;
                previous.text(9, Value::Null);
                // Later messages on the new socket belong to the old member.
                self.peers[index].session = format!("moved:{old}");
            }
            1 => self.peer(index).text(
                4,
                json!({ "mode": XCHACHA, "secret_key": vec![9u8; 32], "dave_protocol_version": 1 }),
            ),
            3 => {
                let t = d["t"].clone();
                self.peer(index).text(6, json!({ "t": t }));
            }
            5 => {
                let index = self.resolve(index);
                self.peers[index].speaking = d["speaking"].as_u64();
                let (user, ssrc) = (self.peers[index].user.clone(), self.peers[index].ssrc);
                let speaking = d["speaking"].clone();
                for (i, peer) in self.peers.iter().enumerate() {
                    if i != index && peer.joined {
                        peer.text(
                            5,
                            json!({ "user_id": user, "ssrc": ssrc, "speaking": speaking }),
                        );
                    }
                }
            }
            12 => {
                let index = self.resolve(index);
                let mut video = d.clone();
                video["user_id"] = self.peers[index].user.clone().into();
                for (i, peer) in self.peers.iter().enumerate() {
                    if i != index && peer.joined {
                        peer.text(12, video.clone());
                    }
                }
                self.peers[index].video = Some(video);
            }
            23 => {
                let members = self.peers.iter().filter(|p| p.joined).count();
                let done = self.pending.as_mut().is_some_and(|t| {
                    t.ready += usize::from(d["transition_id"] == t.id);
                    t.ready >= members
                });
                if done && let Some(transition) = self.pending.take() {
                    for peer in self.peers.iter().filter(|p| p.joined) {
                        peer.text(22, json!({ "transition_id": transition.id }));
                    }
                }
            }
            _ => {}
        }
    }

    fn resolve(&self, index: usize) -> usize {
        self.peers[index]
            .session
            .strip_prefix("moved:")
            .and_then(|old| old.parse().ok())
            .unwrap_or(index)
    }

    fn peer(&mut self, index: usize) -> &mut Peer {
        let index = self.resolve(index);
        &mut self.peers[index]
    }

    pub fn binary(&mut self, index: usize, message: &[u8]) {
        let index = self.resolve(index);
        match message[0] {
            // A key package: give the client our external sender, and have the group
            // that is already there add it.
            26 => {
                self.peers[index].package = message[1..].to_vec();
                let external = self.external.package();
                let user = self.peers[index].user.clone();
                let host = self.peers.iter().position(|p| p.joined);
                if let Some(host) = host.filter(|&h| h != index) {
                    let other = self.peers[host].user.clone();
                    self.peers[index].text(11, json!({ "user_ids": [other] }));
                    self.peers[index].binary(25, &external);
                    let proposal = self.external.add(self.channel, self.epoch, &message[1..]);
                    self.peers[host].text(11, json!({ "user_ids": [user] }));
                    self.peers[host].binary(27, &proposal);
                } else {
                    self.peers[index].binary(25, &external);
                    self.peers[index].joined = true;
                    self.leaves = vec![Some(user)];
                }
            }
            // The commit and welcome for the member waiting to join.
            28 => {
                let newcomer = self
                    .peers
                    .iter()
                    .position(|p| p.down.is_some() && !p.joined && !p.package.is_empty());
                // A commit without a newcomer removes someone and has no welcome.
                let (commit, welcome) = match newcomer {
                    Some(_) => split(&message[1..]),
                    None => (&message[1..], &message[..0]),
                };
                self.transitions += 1;
                self.epoch += 1;
                let id = self.transitions;
                self.pending = Some(Transition { id, ready: 0 });
                let mut body = id.to_be_bytes().to_vec();
                body.extend_from_slice(commit);
                self.peers[index].binary(29, &body);
                let Some(newcomer) = newcomer else {
                    return;
                };
                let user = self.peers[newcomer].user.clone();
                match self.leaves.iter().position(Option::is_none) {
                    Some(free) => self.leaves[free] = Some(user),
                    None => self.leaves.push(Some(user)),
                }
                let mut body = id.to_be_bytes().to_vec();
                body.extend_from_slice(welcome);
                self.peers[newcomer].binary(30, &body);
                self.peers[newcomer].joined = true;
                // Who is speaking already.
                let known: Vec<Value> = self
                    .peers
                    .iter()
                    .enumerate()
                    .filter(|&(i, p)| i != newcomer && p.joined)
                    .filter_map(|(_, p)| {
                        p.speaking
                            .map(|s| json!({ "user_id": p.user, "ssrc": p.ssrc, "speaking": s }))
                    })
                    .collect();
                let videos: Vec<Value> = self
                    .peers
                    .iter()
                    .enumerate()
                    .filter(|&(i, p)| i != newcomer && p.joined)
                    .filter_map(|(_, p)| p.video.clone())
                    .collect();
                for video in videos {
                    self.peers[newcomer].text(12, video);
                }
                for speaking in known {
                    self.peers[newcomer].text(5, speaking);
                }
            }
            _ => {}
        }
    }

    /// Answers IP discovery and forwards media to everyone else. `reply` is how to reach
    /// the sender.
    pub fn datagram(&mut self, data: &[u8], reply: &mpsc::UnboundedSender<Vec<u8>>) {
        if data.len() == 74 && data[..2] == [0, 1] {
            let ssrc = u32::from_be_bytes(data[4..8].try_into().unwrap());
            if let Some(peer) = self.peers.iter_mut().find(|p| p.ssrc == ssrc) {
                peer.media = Some(reply.clone());
                let mut answer = data.to_vec();
                answer[1] = 2;
                answer[8..17].copy_from_slice(b"127.0.0.1");
                answer[72..74].copy_from_slice(&self.port.to_be_bytes());
                let _ = reply.send(answer);
            }
        } else if data.len() > 12 && data[0] >> 6 == 2 && !(200..=206).contains(&data[1]) {
            let ssrc = u32::from_be_bytes(data[8..12].try_into().unwrap());
            let Some(sender) = self.peers.iter().position(|p| {
                [p.ssrc, p.ssrc + 100, p.ssrc + 200].contains(&ssrc) && p.down.is_some()
            }) else {
                return;
            };
            self.media.push(self.peers[sender].user.clone());
            for (i, peer) in self.peers.iter().enumerate() {
                if i != sender
                    && peer.joined
                    && let Some(media) = &peer.media
                {
                    let _ = media.send(data.to_vec());
                }
            }
        }
    }
}
