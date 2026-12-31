//! Wire framing for Discord's local IPC transport.

use serde_json::{Value, json};
use tokio::io::{AsyncRead, AsyncReadExt};

pub const HEADER_LEN: usize = 8;
pub const MAX_FRAME_LEN: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Opcode {
    Handshake = 0,
    Frame = 1,
    Close = 2,
    Ping = 3,
    Pong = 4,
}

impl Opcode {
    pub fn from_u32(value: u32) -> Option<Self> {
        match value {
            0 => Some(Self::Handshake),
            1 => Some(Self::Frame),
            2 => Some(Self::Close),
            3 => Some(Self::Ping),
            4 => Some(Self::Pong),
            _ => None,
        }
    }
}

pub mod close_code {
    pub const NORMAL: u16 = 1000;
    pub const UNSUPPORTED: u16 = 1003;
    pub const INVALID_CLIENT_ID: u16 = 4000;
    pub const INVALID_VERSION: u16 = 4004;
}

pub mod error_code {
    pub const INVALID_PAYLOAD: u16 = 4000;
    pub const INVALID_COMMAND: u16 = 4002;
    pub const INVALID_EVENT: u16 = 4004;
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FrameError {
    UnknownOpcode(u32),
    TooLarge(usize),
    InvalidJson,
}

impl FrameError {
    pub fn message(&self) -> &'static str {
        match self {
            Self::UnknownOpcode(_) => "Unknown opcode",
            Self::TooLarge(_) => "Frame exceeds maximum length",
            Self::InvalidJson => "Invalid JSON payload",
        }
    }
}

#[derive(Debug)]
pub enum ReadFrameError {
    Io,
    Frame(FrameError),
}

#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub opcode: Opcode,
    pub payload: Value,
}

/// Validates an 8-byte little-endian IPC header before allocating for the payload.
pub fn parse_header(header: [u8; HEADER_LEN]) -> Result<(Opcode, usize), FrameError> {
    let raw_op = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
    let len = u32::from_le_bytes([header[4], header[5], header[6], header[7]]) as usize;
    let opcode = Opcode::from_u32(raw_op).ok_or(FrameError::UnknownOpcode(raw_op))?;
    if len > MAX_FRAME_LEN {
        return Err(FrameError::TooLarge(len));
    }
    Ok((opcode, len))
}

/// Encodes an opcode and JSON payload into an IPC wire frame.
pub fn encode_frame(opcode: Opcode, payload: &Value) -> Vec<u8> {
    let body = serde_json::to_vec(payload).unwrap_or_default();
    let len = u32::try_from(body.len()).unwrap_or(u32::MAX);
    let mut out = Vec::with_capacity(HEADER_LEN + body.len());
    out.extend_from_slice(&(opcode as u32).to_le_bytes());
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&body);
    out
}

/// Encodes a CLOSE control frame.
pub fn encode_close(code: u16, message: &str) -> Vec<u8> {
    encode_frame(
        Opcode::Close,
        &json!({
            "code": code,
            "message": message,
        }),
    )
}

fn parse_payload(opcode: Opcode, bytes: &[u8]) -> Result<Value, FrameError> {
    if opcode == Opcode::Close && bytes.is_empty() {
        return Ok(Value::Null);
    }
    match serde_json::from_slice(bytes) {
        Ok(value) => Ok(value),
        Err(_) if opcode == Opcode::Close => Ok(Value::Null),
        Err(_) => Err(FrameError::InvalidJson),
    }
}

/// Reads one IPC frame from an async reader. Returns `Ok(None)` on clean EOF at a frame boundary.
pub async fn read_frame<R: AsyncRead + Unpin>(
    reader: &mut R,
) -> Result<Option<Frame>, ReadFrameError> {
    let mut header = [0u8; HEADER_LEN];
    let mut filled = 0;
    while filled < HEADER_LEN {
        let n = reader
            .read(&mut header[filled..])
            .await
            .map_err(|_| ReadFrameError::Io)?;
        if n == 0 {
            if filled == 0 {
                return Ok(None);
            }
            return Err(ReadFrameError::Io);
        }
        filled += n;
    }

    let (opcode, len) = parse_header(header).map_err(ReadFrameError::Frame)?;
    let mut body = vec![0u8; len];
    if len > 0 {
        reader
            .read_exact(&mut body)
            .await
            .map_err(|_| ReadFrameError::Io)?;
    }

    let payload = parse_payload(opcode, &body).map_err(ReadFrameError::Frame)?;
    Ok(Some(Frame { opcode, payload }))
}

/// Incremental byte-buffer decoder for platform-independent frame parsing tests.
#[cfg(test)]
#[derive(Default)]
pub struct FrameDecoder {
    buf: Vec<u8>,
}

#[cfg(test)]
impl FrameDecoder {
    pub fn push(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
    }

    pub fn next_frame(&mut self) -> Result<Option<Frame>, FrameError> {
        if self.buf.len() < HEADER_LEN {
            return Ok(None);
        }
        let header: [u8; HEADER_LEN] = self.buf[..HEADER_LEN].try_into().unwrap_or([0; HEADER_LEN]);
        let (opcode, len) = parse_header(header)?;
        if self.buf.len() < HEADER_LEN + len {
            return Ok(None);
        }
        let payload = parse_payload(opcode, &self.buf[HEADER_LEN..HEADER_LEN + len])?;
        self.buf.drain(..HEADER_LEN + len);
        Ok(Some(Frame { opcode, payload }))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_and_joined_frames() {
        let f1 = encode_frame(Opcode::Handshake, &json!({"v": 1, "client_id": "123456"}));
        let f2 = encode_frame(Opcode::Ping, &json!(42));

        let mut combined = Vec::new();
        combined.extend_from_slice(&f1);
        combined.extend_from_slice(&f2);

        let mut dec = FrameDecoder::default();
        dec.push(&combined[..3]);
        assert_eq!(dec.next_frame().unwrap(), None);
        dec.push(&combined[3..10]);
        assert_eq!(dec.next_frame().unwrap(), None);
        dec.push(&combined[10..]);

        let first = dec.next_frame().unwrap().unwrap();
        assert_eq!(first.opcode, Opcode::Handshake);
        assert_eq!(first.payload, json!({"v": 1, "client_id": "123456"}));

        let second = dec.next_frame().unwrap().unwrap();
        assert_eq!(second.opcode, Opcode::Ping);
        assert_eq!(second.payload, json!(42));

        assert_eq!(dec.next_frame().unwrap(), None);
    }

    #[test]
    fn rejects_oversized_and_unknown_opcode_before_body() {
        let mut big = Vec::new();
        big.extend_from_slice(&(Opcode::Frame as u32).to_le_bytes());
        big.extend_from_slice(&((MAX_FRAME_LEN + 1) as u32).to_le_bytes());
        let mut dec = FrameDecoder::default();
        dec.push(&big);
        assert_eq!(
            dec.next_frame(),
            Err(FrameError::TooLarge(MAX_FRAME_LEN + 1))
        );

        let mut bad_op = Vec::new();
        bad_op.extend_from_slice(&99u32.to_le_bytes());
        bad_op.extend_from_slice(&2u32.to_le_bytes());
        bad_op.extend_from_slice(b"{}");
        let mut dec = FrameDecoder::default();
        dec.push(&bad_op);
        assert_eq!(dec.next_frame(), Err(FrameError::UnknownOpcode(99)));
    }

    #[test]
    fn rejects_invalid_json() {
        let mut raw = Vec::new();
        raw.extend_from_slice(&(Opcode::Frame as u32).to_le_bytes());
        raw.extend_from_slice(&5u32.to_le_bytes());
        raw.extend_from_slice(b"{bad!");
        let mut dec = FrameDecoder::default();
        dec.push(&raw);
        assert_eq!(dec.next_frame(), Err(FrameError::InvalidJson));
    }

    #[test]
    fn allows_exact_max_frame_length() {
        let header_bytes = {
            let mut h = [0u8; HEADER_LEN];
            h[..4].copy_from_slice(&(Opcode::Frame as u32).to_le_bytes());
            h[4..].copy_from_slice(&(MAX_FRAME_LEN as u32).to_le_bytes());
            h
        };
        assert_eq!(
            parse_header(header_bytes),
            Ok((Opcode::Frame, MAX_FRAME_LEN))
        );
    }
}
