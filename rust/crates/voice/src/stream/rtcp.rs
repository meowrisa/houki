//! RFC 3550, RFC 4585 and transport-wide congestion control. These messages share the
//! RTC socket and transport protection with the media.
//!
//! Every builder replaces the contents of a caller buffer, so none allocates once the
//! buffer has grown.

use super::h264::MAX_NACK;
use std::time::{SystemTime, UNIX_EPOCH};

/// Sequence numbers one arrivals report can span. At most 384 two-byte deltas and 55
/// chunks fit in a datagram.
const ARRIVALS: usize = 384;
/// Largest packet count accepted in a transport-wide report.
const MAX_TRANSPORT_COUNT: usize = 8192;

/// Writes the common header and zeroes the rest. `size` is rounded up to four bytes.
fn report(out: &mut Vec<u8>, kind: u8, format: u8, sender: u32, size: usize) {
    out.clear();
    out.resize(size.next_multiple_of(4), 0);
    out[0] = 128 | format;
    out[1] = kind;
    let words = (out.len() / 4 - 1) as u16;
    out[2..4].copy_from_slice(&words.to_be_bytes());
    out[4..8].copy_from_slice(&sender.to_be_bytes());
}

fn put(out: &mut [u8], at: usize, value: u32) {
    out[at..at + 4].copy_from_slice(&value.to_be_bytes());
}

fn get(data: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([data[at], data[at + 1], data[at + 2], data[at + 3]])
}

fn get16(data: &[u8], at: usize) -> u16 {
    u16::from_be_bytes([data[at], data[at + 1]])
}

pub fn sender_report(
    out: &mut Vec<u8>,
    source: u32,
    timestamp: u32,
    packets: u32,
    octets: u32,
    now: SystemTime,
) {
    report(out, 200, 0, source, 28);
    let time = now
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    put(out, 8, (time / 1000).wrapping_add(2_208_988_800) as u32);
    put(out, 12, (((time % 1000) << 32) / 1000) as u32);
    put(out, 16, timestamp);
    put(out, 20, packets);
    put(out, 24, octets);
}

/// The one report block a viewer sends about its video source.
#[derive(Clone, Copy, Debug, Default)]
pub struct Reception {
    pub lost: u32,
    pub extended_sequence: u32,
    pub jitter: u32,
    /// Loss since the previous report, in 1/256.
    pub fraction: u8,
    /// Middle of the last sender report's timestamp, or zero.
    pub last_sender: u32,
    pub since_sender_ms: u64,
}

pub fn receiver_report(out: &mut Vec<u8>, me: u32, source: u32, r: Reception) {
    report(out, 201, 1, me, 32);
    put(out, 8, source);
    put(
        out,
        12,
        (u32::from(r.fraction) << 24) | r.lost.min(0x7f_ffff),
    );
    put(out, 16, r.extended_sequence);
    put(out, 20, r.jitter);
    put(out, 24, r.last_sender);
    if r.last_sender != 0 {
        put(
            out,
            28,
            (r.since_sender_ms.wrapping_mul(65_536) / 1000) as u32,
        );
    }
}

pub fn picture_loss(out: &mut Vec<u8>, me: u32, source: u32) {
    report(out, 206, 1, me, 12);
    put(out, 8, source);
}

/// Each entry is a packet id with a mask of the following sixteen. Sequence numbers
/// wrap.
pub fn nack(out: &mut Vec<u8>, me: u32, source: u32, missing: &[u16]) {
    let mut requests = [0u8; MAX_NACK * 4];
    let (mut size, mut i) = (0, 0);
    while i < missing.len() && size < requests.len() {
        let first = missing[i];
        let mut mask = 0u16;
        while let Some(&next) = missing.get(i + 1) {
            let ahead = next.wrapping_sub(first);
            if !(1..=16).contains(&ahead) {
                break;
            }
            mask |= 1 << (ahead - 1);
            i += 1;
        }
        requests[size..size + 2].copy_from_slice(&first.to_be_bytes());
        requests[size + 2..size + 4].copy_from_slice(&mask.to_be_bytes());
        size += 4;
        i += 1;
    }
    report(out, 205, 1, me, 12 + size);
    put(out, 8, source);
    out[12..12 + size].copy_from_slice(&requests[..size]);
}

/// What the other side said about our `source`, from one compound packet.
#[derive(Clone, Copy, Debug)]
pub struct Feedback {
    pub key_frame: bool,
    /// Fraction lost in 1/256.
    pub loss: Option<u8>,
    /// Receiver estimated maximum bitrate.
    pub max_bitrate: Option<u32>,
    pub last_sender: Option<u32>,
    missing: [u16; MAX_NACK],
    count: usize,
}

impl Feedback {
    pub fn missing(&self) -> &[u16] {
        &self.missing[..self.count]
    }

    fn miss(&mut self, sequence: u16) {
        if self.count < MAX_NACK {
            self.missing[self.count] = sequence;
            self.count += 1;
        }
    }

    pub fn parse(mut data: &[u8], source: u32) -> Self {
        let mut found = Self {
            key_frame: false,
            loss: None,
            max_bitrate: None,
            last_sender: None,
            missing: [0; MAX_NACK],
            count: 0,
        };
        while data.len() >= 8 && data[0] >> 6 == 2 {
            let length = (usize::from(get16(data, 2)) + 1) * 4;
            if length < 8 || length > data.len() {
                break;
            }
            let (r, rest) = data.split_at(length);
            data = rest;
            found.one(r, source);
        }
        found
    }

    fn one(&mut self, r: &[u8], source: u32) {
        let length = r.len();
        let mut format = r[0] & 31;
        let kind = r[1];
        if kind == 200 && length >= 28 && get(r, 4) == source {
            self.last_sender = Some(get(r, 10));
        }
        if kind == 201 {
            let mut i = 8;
            while i + 24 <= length && format > 0 {
                if get(r, i) == source {
                    self.loss = Some(r[i + 4]);
                }
                i += 24;
                format -= 1;
            }
            return;
        }
        if length < 12 || !matches!(kind, 205 | 206) {
            return;
        }
        let target = get(r, 8);
        if target != 0 && target != source {
            return;
        }
        if kind == 206 {
            let full_intra = format == 4
                && ((length >= 20 && get(r, 12) == source) || (length >= 16 && target == source));
            if format == 1 || full_intra {
                self.key_frame = true;
            }
            if format == 15 && length >= 24 && r[12..16] == *b"REMB" {
                let shift = r[17] >> 2;
                if shift < 14 {
                    self.max_bitrate = Some((get(r, 16) & 0x3_ffff) << shift);
                }
            }
        } else if format == 1 && target == source {
            let mut i = 12;
            while i + 4 <= length && self.count < MAX_NACK {
                let sequence = get16(r, i);
                let mask = get16(r, i + 2);
                self.miss(sequence);
                for bit in 0..16 {
                    if mask & (1 << bit) != 0 {
                        self.miss(sequence.wrapping_add(1 + bit));
                    }
                }
                i += 4;
            }
        } else if format == 15 && length >= 22 && self.loss.is_none() {
            self.loss = transport_loss(r);
        }
    }
}

fn transport_loss(r: &[u8]) -> Option<u8> {
    let count = usize::from(get16(r, 14));
    if count == 0 || count > MAX_TRANSPORT_COUNT {
        return None;
    }
    let (mut remaining, mut lost, mut offset) = (count, 0usize, 20);
    while remaining > 0 {
        if offset + 2 > r.len() {
            return None;
        }
        let chunk = usize::from(get16(r, offset));
        offset += 2;
        if chunk & 0x8000 == 0 {
            let run = chunk & 8191;
            if run == 0 || run > remaining {
                return None;
            }
            if chunk & 0x6000 == 0 {
                lost += run;
            }
            remaining -= run;
        } else {
            let bits = if chunk & 0x4000 == 0 { 1 } else { 2 };
            let mut i = 14 - bits;
            while i >= 0 && remaining > 0 {
                if (chunk >> i) & ((1 << bits) - 1) == 0 {
                    lost += 1;
                }
                i -= bits;
                remaining -= 1;
            }
        }
    }
    Some((lost * 256 / count).min(255) as u8)
}

/// Arrival times of transport sequence numbers since the last report.
pub struct Arrivals {
    /// In quarter milliseconds; zero means not received.
    times: Box<[u64; ARRIVALS]>,
    first: u16,
    count: usize,
    reports: u8,
}

impl Default for Arrivals {
    fn default() -> Self {
        Self::new()
    }
}

impl Arrivals {
    pub fn new() -> Self {
        Self {
            times: Box::new([0; ARRIVALS]),
            first: 0,
            count: 0,
            reports: 0,
        }
    }

    pub fn reset(&mut self) {
        self.times.fill(0);
        self.count = 0;
        self.reports = 0;
    }

    /// `time` is any monotonic clock in units of 250 microseconds, never zero.
    pub fn record(&mut self, sequence: u16, time: u64) {
        if self.count == 0 {
            self.first = sequence;
        }
        let delta = sequence.wrapping_sub(self.first) as i16;
        if delta < 0 {
            return;
        }
        let mut delta = delta as usize;
        if delta >= ARRIVALS {
            self.times.fill(0);
            self.first = sequence;
            self.count = 0;
            delta = 0;
        }
        self.times[delta] = time.max(1);
        self.count = self.count.max(delta + 1);
    }

    /// Writes a report of everything recorded. `false` when there is nothing.
    pub fn take(&mut self, me: u32, source: u32, out: &mut Vec<u8>) -> bool {
        if self.count == 0 {
            return false;
        }
        let mut chunks = [0u8; 110];
        let mut deltas = [0u8; ARRIVALS * 2];
        let (mut size, mut n, mut i) = (0, 0, 0);
        let reference = self.times[0] >> 8;
        let mut previous = (reference << 8) as i64;
        while i < self.count {
            let mut chunk = 0xc000u16;
            let mut bit = 12i32;
            while bit >= 0 && i < self.count {
                let time = self.times[i] as i64;
                if time != 0 {
                    let delay = time - previous;
                    previous = time;
                    if (0..=255).contains(&delay) {
                        chunk |= 1 << bit;
                        deltas[n] = delay as u8;
                        n += 1;
                    } else {
                        chunk |= 2 << bit;
                        let delay = delay.clamp(i64::from(i16::MIN), i64::from(i16::MAX)) as i16;
                        deltas[n..n + 2].copy_from_slice(&delay.to_be_bytes());
                        n += 2;
                    }
                }
                bit -= 2;
                i += 1;
            }
            chunks[size..size + 2].copy_from_slice(&chunk.to_be_bytes());
            size += 2;
        }
        report(out, 205, 15, me, 20 + size + n);
        put(out, 8, source);
        out[12..14].copy_from_slice(&self.first.to_be_bytes());
        out[14..16].copy_from_slice(&(self.count as u16).to_be_bytes());
        put(out, 16, ((reference as u32) << 8) | u32::from(self.reports));
        self.reports = self.reports.wrapping_add(1);
        out[20..20 + size].copy_from_slice(&chunks[..size]);
        out[20 + size..20 + size + n].copy_from_slice(&deltas[..n]);
        self.times[..self.count].fill(0);
        self.count = 0;
        true
    }
}
