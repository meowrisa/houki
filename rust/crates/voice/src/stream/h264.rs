//! RFC 6184 non-interleaved H.264: single NAL, STAP-A and FU-A. libdave normalizes
//! Annex B start codes to four bytes, and reassembly rebuilds exactly those
//! boundaries before a frame goes back to it.
//!
//! Both directions keep their packets in fixed rings, so the steady path does not
//! allocate.

use crate::packets::{H264_PAYLOAD, RTX_PAYLOAD};

/// Largest RTP payload sent.
pub const MAX_PAYLOAD: usize = 1120;
/// Packets held for retransmission, and the widest reorder window.
pub const WINDOW: usize = 1024;
/// Largest reassembled frame.
pub const MAX_FRAME: usize = 4 * 1024 * 1024;
/// Largest payload accepted from a peer.
const MAX_INCOMING: usize = 4096;
/// Sequence numbers asked for in one request.
pub const MAX_NACK: usize = 64;
const GIVE_UP_MS: u64 = 550;
const ASK_EVERY_MS: u64 = 95;
const START: [u8; 4] = [0, 0, 0, 1];

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum H264Error {
    #[error("Expected Annex B video.")]
    NotAnnexB,
    #[error("Invalid video unit.")]
    Unit,
}

/// Whether an Annex B access unit holds a NAL unit of `kind`.
pub fn contains_unit(mut data: &[u8], kind: u8) -> bool {
    while data.len() >= 4 {
        let Some(start) = data.windows(3).position(|w| w == [0, 0, 1]) else {
            return false;
        };
        let Some(&header) = data.get(start + 3) else {
            return false;
        };
        if header & 31 == kind {
            return true;
        }
        data = &data[start + 4..];
    }
    false
}

/// One RTP payload of a frame being sent.
#[derive(Debug)]
pub struct Fragment {
    used: bool,
    pub sequence: u16,
    pub timestamp: u32,
    /// Last packet of the access unit.
    pub marker: bool,
    pub payload: Vec<u8>,
}

/// Where [`Packetizer::next`] is inside a frame. Start each frame with the default.
#[derive(Clone, Copy, Debug, Default)]
pub struct Cursor {
    offset: usize,
    /// End of the unit being fragmented, or zero between units.
    end: usize,
    nal: u8,
    started: bool,
}

/// Splits frames into packets and keeps the last [`WINDOW`] of them.
pub struct Packetizer {
    sent: Vec<Fragment>,
    sequence: u16,
    repair: u16,
}

impl Packetizer {
    /// Sequence numbers start at `seed`.
    pub fn new(seed: [u16; 2]) -> Self {
        Self {
            sent: (0..WINDOW)
                .map(|_| Fragment {
                    used: false,
                    sequence: 0,
                    timestamp: 0,
                    marker: false,
                    payload: Vec::with_capacity(MAX_PAYLOAD),
                })
                .collect(),
            sequence: seed[0],
            repair: seed[1],
        }
    }

    fn slot(&mut self, timestamp: u32) -> &mut Fragment {
        let sequence = self.sequence;
        self.sequence = sequence.wrapping_add(1);
        let slot = &mut self.sent[usize::from(sequence) % WINDOW];
        slot.used = true;
        slot.sequence = sequence;
        slot.timestamp = timestamp;
        slot.marker = false;
        slot.payload.clear();
        slot
    }

    /// The next packet of `frame`, or `None` after the last one. A sequence number is
    /// taken only when its packet is asked for.
    pub fn next(
        &mut self,
        frame: &[u8],
        cursor: &mut Cursor,
        timestamp: u32,
    ) -> Result<Option<&Fragment>, H264Error> {
        if cursor.end == 0 {
            if cursor.offset >= frame.len() {
                return Ok(None);
            }
            let rest = &frame[cursor.offset..];
            if rest.len() < 5 || rest[..4] != START {
                return Err(H264Error::NotAnnexB);
            }
            let begin = cursor.offset + 4;
            let end = frame[begin..]
                .windows(4)
                .position(|w| w == START)
                .map_or(frame.len(), |next| begin + next);
            if end == begin || matches!(frame[begin] & 31, 0 | 24..) {
                return Err(H264Error::Unit);
            }
            if end - begin <= MAX_PAYLOAD {
                cursor.offset = end;
                let slot = self.slot(timestamp);
                slot.payload.extend_from_slice(&frame[begin..end]);
                slot.marker = end == frame.len();
                return Ok(Some(slot));
            }
            cursor.nal = frame[begin];
            cursor.offset = begin + 1;
            cursor.end = end;
            cursor.started = false;
        }
        let size = (MAX_PAYLOAD - 2).min(cursor.end - cursor.offset);
        let last = cursor.offset + size == cursor.end;
        let header = [
            (cursor.nal & 0xe0) | 28,
            (cursor.nal & 31) | if cursor.started { 0 } else { 128 } | if last { 64 } else { 0 },
        ];
        let body = &frame[cursor.offset..cursor.offset + size];
        cursor.offset += size;
        cursor.started = true;
        if last {
            cursor.end = 0;
        }
        let marker = cursor.offset == frame.len();
        let slot = self.slot(timestamp);
        slot.payload.extend_from_slice(&header);
        slot.payload.extend_from_slice(body);
        slot.marker = marker;
        Ok(Some(slot))
    }

    /// A packet still held, with the next retransmission sequence number.
    pub fn retransmit(&mut self, sequence: u16) -> Option<(u16, &Fragment)> {
        let slot = &self.sent[usize::from(sequence) % WINDOW];
        if !slot.used || slot.sequence != sequence {
            return None;
        }
        let repair = self.repair;
        self.repair = repair.wrapping_add(1);
        Some((repair, &self.sent[usize::from(sequence) % WINDOW]))
    }

    /// Forgets every held packet.
    pub fn clear(&mut self) {
        for slot in &mut self.sent {
            slot.used = false;
        }
    }
}

/// The RTP fields reassembly needs.
#[derive(Clone, Copy, Debug)]
pub struct Rtp<'a> {
    pub sequence: u16,
    pub timestamp: u32,
    pub payload_type: u8,
    pub marker: bool,
    pub payload: &'a [u8],
}

/// Sequence numbers to ask for again.
#[derive(Clone, Copy, Debug)]
pub struct Gaps {
    list: [u16; MAX_NACK],
    len: usize,
}

impl Gaps {
    pub fn as_slice(&self) -> &[u16] {
        &self.list[..self.len]
    }
}

impl Default for Gaps {
    fn default() -> Self {
        Self {
            list: [0; MAX_NACK],
            len: 0,
        }
    }
}

struct Pending {
    used: bool,
    sequence: u16,
    timestamp: u32,
    marker: bool,
    payload: Vec<u8>,
}

/// Receives complete frames. The arguments are the frame, its RTP timestamp and
/// whether a keyframe is needed; it returns whether one is needed afterwards.
pub type Emit<'a> = dyn FnMut(&[u8], u32, bool) -> bool + 'a;

/// Orders packets and rebuilds Annex B frames. A gap is held for a few round trips;
/// a partial frame is never emitted and one loss never blocks the viewer for ever.
pub struct Reassembler {
    pending: Vec<Pending>,
    held: usize,
    frame: Vec<u8>,
    expected: u16,
    newest: u16,
    started: bool,
    damaged: bool,
    fragmented: bool,
    fragment_type: u8,
    timestamp: u32,
    gap: u64,
    asked: Option<u64>,
    missing: bool,
    /// Set after any loss until the caller accepts a keyframe.
    pub need_key: bool,
    pub extended_sequence: u32,
    pub lost: u32,
    pub received: u32,
    jitter: f64,
    transit: Option<u32>,
}

impl Default for Reassembler {
    fn default() -> Self {
        Self::new()
    }
}

impl Reassembler {
    pub fn new() -> Self {
        Self {
            pending: (0..WINDOW)
                .map(|_| Pending {
                    used: false,
                    sequence: 0,
                    timestamp: 0,
                    marker: false,
                    payload: Vec::with_capacity(MAX_PAYLOAD + 2),
                })
                .collect(),
            held: 0,
            frame: Vec::with_capacity(256 * 1024),
            expected: 0,
            newest: 0,
            started: false,
            damaged: false,
            fragmented: false,
            fragment_type: 0,
            timestamp: 0,
            gap: 0,
            asked: None,
            missing: false,
            need_key: true,
            extended_sequence: 0,
            lost: 0,
            received: 0,
            jitter: 0.0,
            transit: None,
        }
    }

    /// Starts over, keeping the buffers.
    pub fn reset(&mut self) {
        self.empty_window();
        self.frame.clear();
        self.started = false;
        self.damaged = false;
        self.fragmented = false;
        self.timestamp = 0;
        self.asked = None;
        self.missing = false;
        self.need_key = true;
        self.extended_sequence = 0;
        self.lost = 0;
        self.received = 0;
        self.jitter = 0.0;
        self.transit = None;
    }

    pub fn jitter(&self) -> u32 {
        self.jitter as u32
    }

    fn empty_window(&mut self) {
        for slot in &mut self.pending {
            slot.used = false;
        }
        self.held = 0;
    }

    fn holds(&self, sequence: u16) -> bool {
        let slot = &self.pending[usize::from(sequence) % WINDOW];
        slot.used && slot.sequence == sequence
    }

    pub fn push(&mut self, packet: Rtp, now_ms: u64, emit: &mut Emit) {
        let mut sequence = packet.sequence;
        let mut payload = packet.payload;
        let primary = packet.payload_type == H264_PAYLOAD;
        if packet.payload_type == RTX_PAYLOAD {
            if !self.missing || payload.len() <= 2 {
                return;
            }
            sequence = u16::from_be_bytes([payload[0], payload[1]]);
            if sequence.wrapping_sub(self.expected) > self.newest.wrapping_sub(self.expected) {
                return;
            }
            payload = &payload[2..];
        } else if !primary {
            return;
        }
        if payload.is_empty() || payload.len() > MAX_INCOMING {
            return;
        }
        if !self.started {
            self.started = true;
            self.expected = sequence;
            self.newest = sequence;
            self.extended_sequence = u32::from(sequence);
        }
        let distance = sequence.wrapping_sub(self.expected) as i16;
        if distance < 0 {
            return;
        }
        let advance = sequence.wrapping_sub(self.newest) as i16;
        if advance > 0 {
            self.extended_sequence = self.extended_sequence.wrapping_add(advance as u32);
            self.newest = sequence;
        }
        let distance = distance as usize;
        if distance >= WINDOW {
            // Everything held is inside the window behind the new packet.
            self.lost = self.lost.wrapping_add((distance - self.held) as u32);
            self.empty_window();
            self.expected = sequence;
            self.discard();
        }
        if self.holds(sequence) {
            return;
        }
        let slot = &mut self.pending[usize::from(sequence) % WINDOW];
        slot.used = true;
        slot.sequence = sequence;
        slot.timestamp = packet.timestamp;
        slot.marker = packet.marker;
        slot.payload.clear();
        slot.payload.extend_from_slice(payload);
        self.held += 1;
        if primary {
            let next = (now_ms.wrapping_mul(90) as u32).wrapping_sub(packet.timestamp);
            if let Some(previous) = self.transit {
                let change = f64::from(next.wrapping_sub(previous) as i32).abs();
                self.jitter += (change - self.jitter) / 16.0;
            }
            self.transit = Some(next);
        }
        self.received = self.received.wrapping_add(1);
        self.drain(now_ms, emit);
    }

    fn drain(&mut self, now_ms: u64, emit: &mut Emit) {
        while self.holds(self.expected) {
            let index = usize::from(self.expected) % WINDOW;
            let slot = &mut self.pending[index];
            slot.used = false;
            let (timestamp, marker) = (slot.timestamp, slot.marker);
            let payload = std::mem::take(&mut slot.payload);
            self.held -= 1;
            self.expected = self.expected.wrapping_add(1);
            if self.timestamp != timestamp {
                if !self.frame.is_empty() {
                    self.need_key = true;
                }
                self.frame.clear();
                self.damaged = false;
                self.fragmented = false;
                self.timestamp = timestamp;
            }
            if !self.damaged && (!self.append(&payload) || self.frame.len() > MAX_FRAME) {
                self.discard();
            }
            self.pending[index].payload = payload;
            if !marker {
                continue;
            }
            if self.fragmented || self.damaged || self.frame.is_empty() {
                self.need_key = true;
            } else {
                self.need_key = emit(&self.frame, self.timestamp, self.need_key);
            }
            self.damaged = false;
            self.fragmented = false;
            self.frame.clear();
        }
        if self.held == 0 {
            self.missing = false;
        } else if !self.missing {
            self.missing = true;
            self.gap = now_ms;
            self.asked = None;
        }
    }

    /// Call periodically: asks for absent packets and gives up on old gaps.
    pub fn feedback(&mut self, now_ms: u64, emit: &mut Emit) -> Gaps {
        let mut gaps = Gaps::default();
        if !self.missing {
            return gaps;
        }
        if now_ms.saturating_sub(self.gap) >= GIVE_UP_MS {
            self.discard();
            while self.held > 0 && !self.holds(self.expected) {
                self.lost = self.lost.wrapping_add(1);
                self.expected = self.expected.wrapping_add(1);
            }
            self.missing = false;
            self.drain(now_ms, emit);
            return gaps;
        }
        if self
            .asked
            .is_some_and(|at| now_ms.saturating_sub(at) < ASK_EVERY_MS)
        {
            return gaps;
        }
        self.asked = Some(now_ms);
        let mut sequence = self.expected;
        while sequence != self.newest && gaps.len < MAX_NACK {
            if !self.holds(sequence) {
                gaps.list[gaps.len] = sequence;
                gaps.len += 1;
            }
            sequence = sequence.wrapping_add(1);
        }
        gaps
    }

    fn discard(&mut self) {
        self.need_key = true;
        self.damaged |= !self.frame.is_empty() || self.fragmented;
        self.fragmented = false;
        self.frame.clear();
    }

    fn append(&mut self, data: &[u8]) -> bool {
        let Some(&first_byte) = data.first() else {
            return false;
        };
        let kind = first_byte & 31;
        if self.fragmented && kind != 28 {
            return false;
        }
        if (1..=23).contains(&kind) {
            self.unit(data);
            return true;
        }
        if kind == 24 && data.len() > 3 {
            // STAP-A
            let mut data = &data[1..];
            while data.len() >= 3 {
                let size = usize::from(u16::from_be_bytes([data[0], data[1]]));
                data = &data[2..];
                if size == 0 || size > data.len() || matches!(data[0] & 31, 0 | 24..) {
                    return false;
                }
                self.unit(&data[..size]);
                data = &data[size..];
            }
            return data.is_empty();
        }
        if kind != 28 || data.len() < 3 {
            return false; // not FU-A either
        }
        let nal = (first_byte & 0xe0) | (data[1] & 31);
        let (first, last) = (data[1] & 128 != 0, data[1] & 64 != 0);
        if first == self.fragmented || (first && last) || matches!(nal & 31, 0 | 24..) {
            return false;
        }
        if first {
            self.fragment_type = nal;
            self.unit(&[nal]);
        } else if self.fragment_type != nal {
            return false;
        }
        self.fragmented = !last;
        self.frame.extend_from_slice(&data[2..]);
        true
    }

    fn unit(&mut self, unit: &[u8]) {
        self.frame.extend_from_slice(&START);
        self.frame.extend_from_slice(unit);
    }
}
