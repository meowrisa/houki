//! The MLS group for one RTC connection: recognised users, staged epochs and the
//! media encryptor and decryptors.

use super::{Dave, DaveError, PROTOCOL_VERSION, ffi};
use aaacord_types::Id;
use std::collections::{HashMap, HashSet};
use std::ffi::CString;
use zeroize::Zeroize;

const CODEC_OPUS: i32 = 1;
const CODEC_H264: i32 = 4;
const MAX_PARTICIPANTS: usize = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Audio,
    Video,
}

impl MediaKind {
    fn native(self) -> i32 {
        match self {
            Self::Audio => 0,
            Self::Video => 1,
        }
    }
}

/// What a commit or welcome did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Outcome {
    /// Ask the gateway to reset the group.
    Invalid,
    Ignored,
    /// Reception is staged; sending switches on the matching execute.
    Prepared,
    Applied,
}

struct Staged {
    sender: ffi::Ratchet,
    code: String,
}

fn parse_user(id: &str) -> Option<CString> {
    let digits = (1..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit());
    (digits && id.parse::<u64>().is_ok_and(|n| n > 0))
        .then(|| CString::new(id).ok())
        .flatten()
}

/// Group state for one channel. Field order matters: media handles drop before the session.
pub struct DaveGroup {
    staged: HashMap<u16, Staged>,
    decoders: HashMap<Id, ffi::Decryptor>,
    encoder: ffi::Encryptor,
    session: ffi::Session,
    api: std::sync::Arc<ffi::Api>,
    self_id: Id,
    self_native: CString,
    channel: u64,
    ssrc: u32,
    video_ssrc: u32,
    prepared: HashSet<u16>,
    connected: HashMap<Id, CString>,
    ready: bool,
    established: bool,
    privacy_code: Option<String>,
}

impl DaveGroup {
    pub fn new(dave: &Dave, channel: u64, self_id: &str, ssrc: u32) -> Result<Self, DaveError> {
        let self_native = parse_user(self_id)
            .filter(|_| channel != 0)
            .ok_or(DaveError::Identity)?;
        let session = ffi::Session::new(&dave.api).ok_or(DaveError::Init)?;
        let mut encoder = ffi::Encryptor::new(&dave.api).ok_or(DaveError::Init)?;
        encoder.assign(ssrc, CODEC_OPUS);
        Ok(Self {
            staged: HashMap::new(),
            decoders: HashMap::new(),
            encoder,
            session,
            api: dave.api.clone(),
            self_id: self_id.into(),
            self_native,
            channel,
            ssrc,
            video_ssrc: 0,
            prepared: HashSet::new(),
            connected: HashMap::new(),
            ready: false,
            established: false,
            privacy_code: None,
        })
    }

    /// Media may be sent and received.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// A commit or welcome has been accepted in this session.
    pub fn established(&self) -> bool {
        self.established
    }

    /// Six five-digit groups that match on every member of the epoch.
    pub fn privacy_code(&self) -> Option<&str> {
        self.privacy_code.as_deref()
    }

    /// Registers or forgets a participant. Self and non-numeric ids are ignored.
    pub fn member(&mut self, id: &str, joined: bool) -> Result<(), DaveError> {
        if *self.self_id == *id {
            return Ok(());
        }
        let Some(native) = parse_user(id) else {
            return Ok(());
        };
        if joined {
            if self.connected.contains_key(id) {
                return Ok(());
            }
            if self.connected.len() >= MAX_PARTICIPANTS {
                return Err(DaveError::Participants);
            }
            self.session.add_user(&native);
            self.connected.insert(id.into(), native);
        } else if let Some(native) = self.connected.remove(id) {
            self.session.remove_user(&native);
            self.decoders.remove(id);
            if self.connected.is_empty() {
                self.ready = false;
                self.privacy_code = None;
            }
        }
        Ok(())
    }

    pub fn external_sender(&mut self, bytes: &[u8]) {
        self.session.set_external_sender(bytes);
    }

    /// Starts a fresh MLS session and returns the key package to publish.
    pub fn begin(&mut self) -> Result<Vec<u8>, DaveError> {
        self.reset_media();
        self.session
            .init(PROTOCOL_VERSION, self.channel, &self.self_native);
        let package = self.session.key_package()?;
        if package.is_empty() {
            return Err(DaveError::KeyPackage);
        }
        Ok(package)
    }

    /// Returns the commit and welcome to send, or nothing.
    pub fn propose(&mut self, proposals: &[u8]) -> Result<Vec<u8>, DaveError> {
        self.session.proposals(proposals)
    }

    /// Applies a welcome or commit for `transition`. Transition 0 executes at once.
    pub fn commit(
        &mut self,
        transition: u16,
        welcome: bool,
        message: &[u8],
    ) -> Result<Outcome, DaveError> {
        if welcome {
            if self.session.welcome(message).is_none() {
                return Ok(Outcome::Invalid);
            }
        } else {
            let Some(result) = self.session.commit(message) else {
                return Ok(Outcome::Invalid);
            };
            if result.ignored() {
                return Ok(Outcome::Ignored);
            }
            if result.failed() {
                return Ok(Outcome::Invalid);
            }
        }

        if self.staged.len() >= 8 || self.staged.contains_key(&transition) {
            return Ok(Outcome::Invalid);
        }
        let code = self.display_code()?;
        let Some(sender) = self.session.key_ratchet(&self.self_native) else {
            return Ok(Outcome::Invalid);
        };
        // Gather every ratchet and decryptor before touching any, so a failure
        // leaves the previous epoch intact.
        let mut keys = Vec::with_capacity(self.connected.len());
        for (id, native) in &self.connected {
            let Some(key) = self.session.key_ratchet(native) else {
                return Ok(Outcome::Invalid);
            };
            keys.push((id.clone(), key));
        }
        let mut created = Vec::new();
        for (id, _) in &keys {
            if self.decoders.contains_key(id) {
                continue;
            }
            let Some(decoder) = ffi::Decryptor::new(&self.api) else {
                return Ok(Outcome::Invalid);
            };
            created.push((id.clone(), decoder));
        }
        self.decoders.extend(created);
        // Peers can switch epochs before we receive execute. Stage reception now and
        // keep sending with the old ratchet until the gateway authorizes it.
        for (id, key) in &keys {
            if let Some(decoder) = self.decoders.get_mut(id) {
                decoder.transition(key);
            }
        }
        self.staged.insert(transition, Staged { sender, code });
        self.prepared.remove(&transition);
        self.established = true;
        if transition != 0 {
            return Ok(Outcome::Prepared);
        }
        self.execute(transition)?;
        Ok(Outcome::Applied)
    }

    /// Records an announced transition so a later execute is accepted.
    pub fn prepare(&mut self, transition: u16) {
        if transition != 0 && self.prepared.len() < 16 {
            self.prepared.insert(transition);
        }
    }

    /// Switches sending to the staged epoch. Transition 0 is an initialisation or
    /// reset and is accepted even with nothing staged.
    pub fn execute(&mut self, transition: u16) -> Result<(), DaveError> {
        let Some(pending) = self.staged.remove(&transition) else {
            if transition == 0 || self.prepared.remove(&transition) {
                return Ok(());
            }
            return Err(DaveError::Transition);
        };
        self.prepared.remove(&transition);
        self.encoder.set_ratchet(Some(&pending.sender));
        self.ready = true;
        self.privacy_code = Some(pending.code);
        Ok(())
    }

    fn display_code(&mut self) -> Result<String, DaveError> {
        let mut data = self.session.authenticator()?;
        let code = (data.len() >= 30).then(|| {
            let groups: Vec<String> = data[..30]
                .as_chunks::<5>()
                .0
                .iter()
                .map(|chunk| {
                    let value = chunk.iter().fold(0u64, |v, b| (v << 8) | u64::from(*b));
                    format!("{:05}", value % 100_000)
                })
                .collect();
            groups.join(" ")
        });
        data.zeroize();
        code.ok_or(DaveError::Epoch)
    }

    /// Adds the screen-share source to the same encryptor.
    pub fn assign_video(&mut self, ssrc: u32) -> Result<(), DaveError> {
        if ssrc == 0 || ssrc == self.ssrc {
            return Err(DaveError::VideoSource);
        }
        self.video_ssrc = ssrc;
        self.encoder.assign(ssrc, CODEC_H264);
        Ok(())
    }

    /// Protects a complete codec frame into `out`, replacing its contents. `Ok(false)`
    /// means the group is not ready and nothing may be sent.
    pub fn encrypt(
        &mut self,
        kind: MediaKind,
        frame: &[u8],
        out: &mut Vec<u8>,
    ) -> Result<bool, DaveError> {
        out.clear();
        if !self.ready {
            return Ok(false);
        }
        let ssrc = match kind {
            MediaKind::Audio => self.ssrc,
            MediaKind::Video if self.video_ssrc != 0 => self.video_ssrc,
            MediaKind::Video => return Err(DaveError::VideoSource),
        };
        let size = self.encoder.max_ciphertext(kind.native(), frame.len());
        if size > 8 * 1024 * 1024 {
            return Err(DaveError::Oversized);
        }
        out.resize(size, 0);
        let written = self
            .encoder
            .encrypt(kind.native(), ssrc, frame, out)
            .ok_or(DaveError::Encrypt)?;
        out.truncate(written);
        Ok(true)
    }

    /// Opens a frame from `id` into `out`. `false` drops the frame: not ready, unknown
    /// sender, bad authentication or a repeated nonce.
    pub fn decrypt(&mut self, id: &str, kind: MediaKind, data: &[u8], out: &mut Vec<u8>) -> bool {
        out.clear();
        if !self.ready || data.is_empty() {
            return false;
        }
        let Some(decoder) = self.decoders.get_mut(id) else {
            return false;
        };
        out.resize(data.len(), 0);
        match decoder.decrypt(kind.native(), data, out) {
            Some(written) => {
                out.truncate(written);
                true
            }
            None => {
                out.clear();
                false
            }
        }
    }

    fn reset_media(&mut self) {
        self.ready = false;
        self.established = false;
        self.privacy_code = None;
        self.encoder.set_ratchet(None);
        self.staged.clear();
        self.decoders.clear();
        self.prepared.clear();
    }
}
