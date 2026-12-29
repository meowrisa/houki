//! RTP framing and the `*_rtpsize` AEAD transport modes of voice gateway v8, IP
//! discovery, and the SSRC to user table.
//!
//! The transport authenticates the RTP header and carries DAVE-protected media. Each
//! RTC connection has its own key and nonce counter. There is no RTP replay window:
//! DAVE rejects repeated frames and the jitter buffer handles order.

use aaacord_types::Id;
use aes_gcm::Aes256Gcm;
use aes_gcm::aead::{AeadInOut, KeyInit};
use chacha20poly1305::XChaCha20Poly1305;
use std::collections::HashMap;
use std::net::{IpAddr, SocketAddr};
use std::ops::Range;

pub const AES: &str = "aead_aes256_gcm_rtpsize";
pub const XCHACHA: &str = "aead_xchacha20_poly1305_rtpsize";

pub const OPUS_PAYLOAD: u8 = 120;
pub const H264_PAYLOAD: u8 = 103;
pub const RTX_PAYLOAD: u8 = 104;

/// Tag plus the appended four-byte nonce.
const OVERHEAD: usize = 20;
const TAG: usize = 16;
/// Largest datagram accepted.
pub const MAX_DATAGRAM: usize = 4096;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum PacketError {
    #[error("No supported voice transport offered.")]
    NoMode,
    #[error("Unknown voice transport.")]
    UnknownMode,
    #[error("Voice transport key has the wrong length.")]
    Key,
    #[error("Voice transport key expired.")]
    Expired,
    #[error("Invalid voice discovery response.")]
    Discovery,
    #[error("Voice packet could not be built.")]
    Encode,
    #[error("No random numbers available.")]
    Random,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode {
    Aes,
    XChaCha,
}

impl Mode {
    /// AES-GCM when offered, otherwise XChaCha.
    pub fn choose<'a>(offered: impl IntoIterator<Item = &'a str>) -> Result<Self, PacketError> {
        let mut chosen = None;
        for mode in offered {
            match mode {
                AES => return Ok(Self::Aes),
                XCHACHA => chosen = Some(Self::XChaCha),
                _ => {}
            }
        }
        chosen.ok_or(PacketError::NoMode)
    }

    pub fn parse(name: &str) -> Result<Self, PacketError> {
        match name {
            AES => Ok(Self::Aes),
            XCHACHA => Ok(Self::XChaCha),
            _ => Err(PacketError::UnknownMode),
        }
    }

    pub fn name(self) -> &'static str {
        match self {
            Self::Aes => AES,
            Self::XChaCha => XCHACHA,
        }
    }
}

enum Cipher {
    Aes(Box<Aes256Gcm>),
    XChaCha(Box<XChaCha20Poly1305>),
}

impl Cipher {
    /// Encrypts `buffer` in place and writes the tag to `tag`.
    fn seal(&self, counter: [u8; 4], aad: &[u8], buffer: &mut [u8], tag: &mut [u8]) -> bool {
        match self {
            Self::Aes(cipher) => {
                let mut nonce = [0u8; 12];
                nonce[..4].copy_from_slice(&counter);
                cipher
                    .encrypt_inout_detached(&nonce.into(), aad, buffer.into())
                    .map(|t| tag.copy_from_slice(&t))
                    .is_ok()
            }
            Self::XChaCha(cipher) => {
                let mut nonce = [0u8; 24];
                nonce[..4].copy_from_slice(&counter);
                cipher
                    .encrypt_inout_detached(&nonce.into(), aad, buffer.into())
                    .map(|t| tag.copy_from_slice(&t))
                    .is_ok()
            }
        }
    }

    fn open(&self, counter: [u8; 4], aad: &[u8], buffer: &mut [u8], tag: &[u8]) -> bool {
        let Ok(tag) = <[u8; TAG]>::try_from(tag) else {
            return false;
        };
        match self {
            Self::Aes(cipher) => {
                let mut nonce = [0u8; 12];
                nonce[..4].copy_from_slice(&counter);
                cipher
                    .decrypt_inout_detached(&nonce.into(), aad, buffer.into(), &tag.into())
                    .is_ok()
            }
            Self::XChaCha(cipher) => {
                let mut nonce = [0u8; 24];
                nonce[..4].copy_from_slice(&counter);
                cipher
                    .decrypt_inout_detached(&nonce.into(), aad, buffer.into(), &tag.into())
                    .is_ok()
            }
        }
    }
}

/// A received media packet. Its payload is `clear[payload]`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Received {
    pub ssrc: u32,
    pub sequence: u16,
    pub timestamp: u32,
    pub payload_type: u8,
    pub marker: bool,
    /// Transport-wide sequence number from a video header extension.
    pub transport_sequence: Option<u16>,
    pub payload: Range<usize>,
}

/// Largest H.264 payload [`PacketCrypto::pack_video`] accepts.
pub const MAX_VIDEO_PAYLOAD: usize = 1400;

/// The RTP fields of one video packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct VideoHeader {
    pub ssrc: u32,
    pub sequence: u16,
    pub timestamp: u32,
    pub marker: bool,
}

/// Seals and opens the packets of one RTC connection.
pub struct PacketCrypto {
    cipher: Cipher,
    ssrc: u32,
    counter: u64,
    sequence: u16,
    clock: u32,
    transport_sequence: u16,
}

impl PacketCrypto {
    /// `secret` is the 32-byte key from the session description. The caller zeroizes it.
    pub fn new(audio_ssrc: u32, mode: Mode, secret: &[u8]) -> Result<Self, PacketError> {
        let cipher = match mode {
            Mode::Aes => Cipher::Aes(Box::new(
                Aes256Gcm::new_from_slice(secret).map_err(|_| PacketError::Key)?,
            )),
            Mode::XChaCha => Cipher::XChaCha(Box::new(
                XChaCha20Poly1305::new_from_slice(secret).map_err(|_| PacketError::Key)?,
            )),
        };
        let mut random = [0u8; 8];
        getrandom::fill(&mut random).map_err(|_| PacketError::Random)?;
        Ok(Self {
            cipher,
            ssrc: audio_ssrc,
            counter: 0,
            sequence: u16::from_be_bytes([random[0], random[1]]),
            clock: u32::from_be_bytes([random[2], random[3], random[4], random[5]]),
            transport_sequence: u16::from_be_bytes([random[6], random[7]]),
        })
    }

    /// Frames a protected Opus frame as the next 20 ms RTP packet. `out` is replaced.
    /// The audio writer owns the 48 kHz clock; video has its own 90 kHz clock.
    pub fn pack_audio(&mut self, frame: &[u8], out: &mut Vec<u8>) -> Result<(), PacketError> {
        let mut header = [0u8; 12];
        header[0] = 0x80;
        header[1] = OPUS_PAYLOAD;
        header[2..4].copy_from_slice(&self.sequence.to_be_bytes());
        header[4..8].copy_from_slice(&self.clock.to_be_bytes());
        header[8..].copy_from_slice(&self.ssrc.to_be_bytes());
        self.seal(&header, &[frame], out)?;
        self.sequence = self.sequence.wrapping_add(1);
        self.clock = self.clock.wrapping_add(960);
        Ok(())
    }

    /// Seals any RTP or RTCP packet: `header` stays clear and authenticated, the
    /// concatenated `payload` parts are encrypted. Video and retransmission framing
    /// build on this and share the one nonce counter.
    pub fn seal(
        &mut self,
        header: &[u8],
        payload: &[&[u8]],
        out: &mut Vec<u8>,
    ) -> Result<(), PacketError> {
        let next = self.counter + 1;
        let counter = u32::try_from(next).map_err(|_| PacketError::Expired)?;
        self.counter = next;
        let counter = counter.to_be_bytes();
        out.clear();
        out.extend_from_slice(header);
        for part in payload {
            out.extend_from_slice(part);
        }
        let clear_end = out.len();
        out.resize(clear_end + TAG, 0);
        let (head, rest) = out.split_at_mut(header.len());
        let (body, tag) = rest.split_at_mut(clear_end - header.len());
        if !self.cipher.seal(counter, head, body, tag) {
            out.clear();
            return Err(PacketError::Encode);
        }
        out.extend_from_slice(&counter);
        Ok(())
    }

    /// Frames one H.264 packet. With `repair` (its SSRC and sequence number) it is an
    /// RTX retransmission of `video`. `out` is replaced.
    pub fn pack_video(
        &mut self,
        video: VideoHeader,
        payload: &[u8],
        repair: Option<(u32, u16)>,
        out: &mut Vec<u8>,
    ) -> Result<(), PacketError> {
        if payload.is_empty() || payload.len() > MAX_VIDEO_PAYLOAD {
            return Err(PacketError::Encode);
        }
        let (ssrc, sequence, kind) = match repair {
            Some((ssrc, sequence)) => (ssrc, sequence, RTX_PAYLOAD),
            None => (video.ssrc, video.sequence, H264_PAYLOAD),
        };
        let mut header = [0u8; 16];
        header[0] = 0x90;
        header[1] = kind | if video.marker { 0x80 } else { 0 };
        header[2..4].copy_from_slice(&sequence.to_be_bytes());
        header[4..8].copy_from_slice(&video.timestamp.to_be_bytes());
        header[8..12].copy_from_slice(&ssrc.to_be_bytes());
        // The extension preamble is authenticated in the clear. The extensions are
        // encrypted, including the RID announced in voice opcode 12.
        header[12..].copy_from_slice(&[0xBE, 0xDE, 0, 4]);
        self.transport_sequence = self.transport_sequence.wrapping_add(1);
        let mut extensions = [0u8; 16];
        extensions[0] = 0x51;
        extensions[1..3].copy_from_slice(&self.transport_sequence.to_be_bytes());
        extensions[3] = 0x62; // playout delay, 0 to 500 ms
        extensions[6] = 50;
        extensions[7] = 0x70;
        extensions[8] = 1; // screen content
        extensions[9] = if repair.is_some() { 0xC2 } else { 0xB2 };
        extensions[10..13].copy_from_slice(b"100");
        let original = video.sequence.to_be_bytes();
        let original: &[u8] = if repair.is_some() { &original } else { &[] };
        self.seal(&header, &[&extensions, original, payload], out)
    }

    /// Seals an RTCP report whose first eight bytes are the header.
    pub fn pack_control(&mut self, report: &[u8], out: &mut Vec<u8>) -> Result<(), PacketError> {
        if report.len() < 8 {
            return Err(PacketError::Encode);
        }
        self.seal(&report[..8], &[&report[8..]], out)
    }

    fn open(&self, data: &[u8], header: usize, clear: &mut Vec<u8>) -> bool {
        let end = data.len() - 4;
        let Ok(counter) = <[u8; 4]>::try_from(&data[end..]) else {
            return false;
        };
        let (body, tag) = data[header..end].split_at(end - header - TAG);
        clear.extend_from_slice(body);
        let start = clear.len() - body.len();
        self.cipher
            .open(counter, &data[..header], &mut clear[start..], tag)
    }

    /// Opens an RTCP report into `clear`, header included.
    pub fn unpack_control(&self, data: &[u8], clear: &mut Vec<u8>) -> bool {
        clear.clear();
        if !is_control(data) {
            return false;
        }
        clear.extend_from_slice(&data[..8]);
        let opened = self.open(data, 8, clear);
        if !opened {
            clear.clear();
        }
        opened
    }

    /// Authenticates and decrypts a media packet into `clear`. Video payload types are
    /// accepted only when `video` is set.
    pub fn unpack(&self, data: &[u8], video: bool, clear: &mut Vec<u8>) -> Option<Received> {
        clear.clear();
        if !(33..=MAX_DATAGRAM).contains(&data.len()) || data[0] >> 6 != 2 {
            return None;
        }
        let payload_type = data[1] & 127;
        if payload_type != OPUS_PAYLOAD
            && !(video && matches!(payload_type, H264_PAYLOAD | RTX_PAYLOAD))
        {
            return None;
        }
        let mut header = 12 + 4 * usize::from(data[0] & 15);
        let mut extensions = 0;
        if data[0] & 0x10 != 0 {
            header += 4;
            if header >= data.len() - OVERHEAD {
                return None;
            }
            extensions = usize::from(u16::from_be_bytes([data[header - 2], data[header - 1]])) * 4;
        }
        let mut length = data.len().checked_sub(header + OVERHEAD)?;
        if length <= extensions || !self.open(data, header, clear) {
            clear.clear();
            return None;
        }
        if data[0] & 0x20 != 0 {
            let padding = usize::from(*clear.last()?);
            if padding == 0 || padding >= length - extensions {
                return None;
            }
            length -= padding;
        }
        let mut transport_sequence = None;
        if video && extensions > 0 && data[header - 4..header - 2] == [0xBE, 0xDE] {
            let mut offset = 0;
            while offset < extensions {
                let item = clear[offset];
                offset += 1;
                if item == 0 {
                    continue;
                }
                if item >> 4 == 15 {
                    break;
                }
                let size = usize::from(item & 15) + 1;
                if offset + size > extensions {
                    return None;
                }
                if item == 0x51 {
                    transport_sequence =
                        Some(u16::from_be_bytes([clear[offset], clear[offset + 1]]));
                }
                offset += size;
            }
        }
        Some(Received {
            ssrc: u32::from_be_bytes(data[8..12].try_into().ok()?),
            sequence: u16::from_be_bytes([data[2], data[3]]),
            timestamp: u32::from_be_bytes(data[4..8].try_into().ok()?),
            payload_type,
            marker: data[1] & 128 != 0,
            transport_sequence,
            payload: extensions..length,
        })
    }
}

/// An RTCP packet multiplexed on the media socket.
pub fn is_control(data: &[u8]) -> bool {
    (28..=MAX_DATAGRAM).contains(&data.len()) && data[0] >> 6 == 2 && (192..=223).contains(&data[1])
}

/// The 74-byte IP discovery request.
pub fn discovery_request(ssrc: u32) -> [u8; 74] {
    let mut request = [0u8; 74];
    request[1] = 1;
    request[3] = 70;
    request[4..8].copy_from_slice(&ssrc.to_be_bytes());
    request
}

/// Our public address from the discovery reply for `ssrc`.
pub fn parse_discovery(ssrc: u32, reply: &[u8]) -> Result<SocketAddr, PacketError> {
    let parse = || {
        if reply.len() != 74 || reply[..4] != [0, 2, 0, 70] || reply[4..8] != ssrc.to_be_bytes() {
            return None;
        }
        let field = &reply[8..72];
        let end = field.iter().position(|&b| b == 0).filter(|&n| n > 0)?;
        let ip: IpAddr = std::str::from_utf8(&field[..end]).ok()?.parse().ok()?;
        let port = u16::from_be_bytes([reply[72], reply[73]]);
        (port != 0).then(|| SocketAddr::new(ip, port))
    };
    parse().ok_or(PacketError::Discovery)
}

/// Which user each SSRC belongs to.
#[derive(Default)]
pub struct SsrcTable {
    users: HashMap<u32, Id>,
}

impl SsrcTable {
    pub const LIMIT: usize = 1024;

    /// Ignored once the table is full.
    pub fn set(&mut self, ssrc: u32, user: &str) {
        if self.users.len() < Self::LIMIT && !user.is_empty() {
            self.users.insert(ssrc, user.into());
        }
    }

    pub fn get(&self, ssrc: u32) -> Option<&Id> {
        self.users.get(&ssrc)
    }

    pub fn remove_user(&mut self, user: &str) {
        self.users.retain(|_, id| &**id != user);
    }
}
