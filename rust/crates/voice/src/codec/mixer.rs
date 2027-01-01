//! One decoder and small reorder buffer per speaker, mixed on the output clock so a
//! busy speaker never delays another. After a speaker's first packet the steady state
//! allocates nothing.

use super::{Decoder, MAX_OPUS, SAMPLES, STEREO, level};
use aaacord_types::{Id, MAX_VOLUME};
use std::collections::HashMap;

const MAX_SPEAKERS: usize = 32;
/// Larger than the furthest sequence distance a reorder window can hold.
const SLOTS: usize = 32;
const MAX_FRAME: usize = 6 * STEREO; // 120 ms, the longest Opus packet
/// A silence longer than this restarts the stream.
const RESTART_MS: u64 = 400;
const CLEAN_EVERY_MS: u64 = 2_000;
const FORGET_AFTER_MS: u64 = 5_000;
/// Gain recovered per output sample after limiting: full scale in 200 ms.
const RELEASE: f32 = 1.0 / (48_000.0 * 2.0 * 0.2);
/// Gain removed per output sample when a peak arrives: full scale in 2 ms.
const ATTACK: f32 = 1.0 / (48_000.0 * 2.0 * 0.002);
/// Where a limited signal starts to round off toward full scale, at -0.9 dB.
const KNEE: f32 = 29_490.0;

fn soften(sample: f32) -> f32 {
    let over = sample.abs() - KNEE;
    if over <= 0.0 {
        return sample;
    }
    let room = 32_767.0 - KNEE;
    (KNEE + room * over / (over + room)).copysign(sample)
}

#[derive(Clone, Copy)]
struct Slot {
    sequence: u16,
    len: u16,
    data: [u8; MAX_OPUS],
}

struct Speaker {
    decoder: Decoder,
    slots: Box<[Slot]>,
    held: usize,
    decoded: Box<[i16]>,
    offset: usize,
    available: usize,
    missing: u32,
    lead: usize,
    next: u16,
    playing: bool,
    last_seen: Option<u64>,
    peak: u32,
}

impl Speaker {
    fn new() -> Option<Self> {
        let empty = Slot {
            sequence: 0,
            len: 0,
            data: [0; MAX_OPUS],
        };
        Some(Self {
            decoder: Decoder::new().ok()?,
            slots: vec![empty; SLOTS].into_boxed_slice(),
            held: 0,
            decoded: vec![0; MAX_FRAME].into_boxed_slice(),
            offset: 0,
            available: 0,
            missing: 0,
            lead: 0,
            next: 0,
            playing: false,
            last_seen: None,
            peak: 0,
        })
    }

    fn clear(&mut self) {
        for slot in &mut self.slots {
            slot.len = 0;
        }
        self.held = 0;
    }

    fn add(&mut self, sequence: u16, frame: &[u8], now: u64) {
        let ahead = sequence.wrapping_sub(self.next) as i16;
        let stale = self
            .last_seen
            .is_none_or(|seen| now.saturating_sub(seen) > RESTART_MS);
        if stale || ahead > 12 {
            self.clear();
            self.available = 0;
            self.offset = 0;
            self.missing = 0;
            self.playing = false;
            self.next = sequence;
            self.lead = STEREO * 2;
            self.decoder.reset();
        } else if ahead < 0 {
            if self.playing || ahead < -2 {
                return;
            }
            self.next = sequence;
        }
        self.last_seen = Some(now);
        let next = self.next;
        let slot = &mut self.slots[usize::from(sequence) % SLOTS];
        if slot.len != 0 {
            let further = slot.sequence.wrapping_sub(next) > sequence.wrapping_sub(next);
            if !further {
                return;
            }
        } else {
            self.held += 1;
        }
        slot.sequence = sequence;
        slot.len = frame.len() as u16;
        slot.data[..frame.len()].copy_from_slice(frame);
    }

    /// Decodes the next packet, or conceals it. `false` when there is nothing to play.
    fn refill(&mut self) -> bool {
        let index = usize::from(self.next) % SLOTS;
        let present = self.slots[index].len != 0 && self.slots[index].sequence == self.next;
        if present {
            self.missing = 0;
        } else {
            if self.held == 0 {
                return false;
            }
            // Conceal up to two missing packets, then skip the gap.
            self.missing += 1;
            if self.missing > 2 {
                let next = self.next;
                if let Some(oldest) = self
                    .slots
                    .iter()
                    .filter(|s| s.len != 0)
                    .map(|s| s.sequence)
                    .min_by_key(|s| s.wrapping_sub(next))
                {
                    self.next = oldest;
                }
                return true;
            }
        }
        self.next = self.next.wrapping_add(1);
        self.playing = true;
        self.offset = 0;
        let decoded = if present {
            let slot = &mut self.slots[index];
            let length = usize::from(slot.len);
            slot.len = 0;
            self.held -= 1;
            self.decoder
                .decode(Some(&slot.data[..length]), &mut self.decoded, MAX_FRAME / 2)
        } else {
            self.decoder.decode(None, &mut self.decoded, SAMPLES)
        };
        match decoded {
            Ok(samples) => self.available = samples * 2,
            Err(_) => {
                self.available = 0;
                self.decoder.reset();
            }
        }
        true
    }

    /// Adds this speaker into `out`.
    fn mix(&mut self, out: &mut [i32]) {
        self.peak = 0;
        let mut write = self.lead.min(out.len());
        self.lead -= write;
        let mut max = 0u32;
        while write < out.len() {
            if self.available == 0 {
                if !self.refill() {
                    break;
                }
                continue;
            }
            let count = self.available.min(out.len() - write);
            for (target, &sample) in out[write..write + count]
                .iter_mut()
                .zip(&self.decoded[self.offset..self.offset + count])
            {
                max = max.max(u32::from(sample.unsigned_abs()));
                *target += i32::from(sample);
            }
            self.available -= count;
            self.offset += count;
            write += count;
        }
        self.peak = max * 100 / 32_768;
    }
}

/// Mixes every speaker to 48 kHz interleaved stereo. Share it behind a mutex between
/// the network receive path and the render callback.
pub struct Mixer {
    speakers: Vec<(Id, Speaker)>,
    volumes: HashMap<Id, u32>,
    sum: Vec<i32>,
    single: Vec<i32>,
    last_clean: u64,
    paused: bool,
    volume: u32,
    output_level: u32,
    limiter: f32,
}

impl Default for Mixer {
    fn default() -> Self {
        Self::new()
    }
}

impl Mixer {
    pub fn new() -> Self {
        Self {
            speakers: Vec::new(),
            volumes: HashMap::new(),
            sum: Vec::with_capacity(STEREO * 10),
            single: Vec::with_capacity(STEREO * 10),
            last_clean: 0,
            paused: false,
            volume: 100,
            output_level: 0,
            limiter: 1.0,
        }
    }

    /// Master volume, 0 to [`MAX_VOLUME`] percent.
    pub fn set_output_volume(&mut self, percent: i32) {
        self.volume = percent.clamp(0, MAX_VOLUME) as u32;
    }

    pub fn output_volume(&self) -> u32 {
        self.volume
    }

    /// Volume of one participant, 0 to [`MAX_VOLUME`] percent. Kept while they are silent.
    pub fn set_volume(&mut self, user: &str, percent: i32) {
        self.volumes
            .insert(user.into(), percent.clamp(0, MAX_VOLUME) as u32);
    }

    pub fn output_level(&self) -> u32 {
        self.output_level
    }

    pub fn level_for(&self, user: &str) -> u32 {
        self.speakers
            .iter()
            .find(|(id, _)| &**id == user)
            .map_or(0, |(_, speaker)| speaker.peak)
    }

    pub fn speakers(&self) -> usize {
        self.speakers.len()
    }

    /// Queues a decrypted Opus frame. `now_ms` is any monotonic millisecond clock,
    /// the same one passed to [`Mixer::read`].
    pub fn push(&mut self, user: &str, sequence: u16, opus: &[u8], now_ms: u64) {
        if self.paused || opus.is_empty() || opus.len() > MAX_OPUS {
            return;
        }
        let index = match self.speakers.iter().position(|(id, _)| &**id == user) {
            Some(index) => index,
            None => {
                if self.speakers.len() >= MAX_SPEAKERS {
                    return;
                }
                let Some(speaker) = Speaker::new() else {
                    return;
                };
                self.speakers.push((user.into(), speaker));
                self.speakers.len() - 1
            }
        };
        self.speakers[index].1.add(sequence, opus, now_ms);
    }

    pub fn remove(&mut self, user: &str) {
        self.speakers.retain(|(id, _)| &**id != user);
    }

    /// Forgets every stream of frames: their sequence numbers start over.
    pub fn reset(&mut self) {
        self.speakers.clear();
    }

    /// Deafen: drops all queued audio and refuses more until resumed.
    pub fn pause(&mut self, paused: bool) {
        self.paused = paused;
        if paused {
            self.output_level = 0;
            self.speakers.clear();
        }
    }

    /// Fills `out` with the next interleaved stereo samples.
    pub fn read(&mut self, out: &mut [i16], now_ms: u64) {
        if self.paused || self.speakers.is_empty() {
            self.output_level = 0;
            out.fill(0);
            return;
        }
        if now_ms.saturating_sub(self.last_clean) >= CLEAN_EVERY_MS {
            self.speakers.retain(|(_, speaker)| {
                speaker
                    .last_seen
                    .is_some_and(|seen| now_ms.saturating_sub(seen) <= FORGET_AFTER_MS)
            });
            self.last_clean = now_ms;
        }
        self.sum.clear();
        self.sum.resize(out.len(), 0);
        for (id, speaker) in &mut self.speakers {
            match self.volumes.get(id).copied().unwrap_or(100) {
                100 => speaker.mix(&mut self.sum),
                volume => {
                    self.single.clear();
                    self.single.resize(out.len(), 0);
                    speaker.mix(&mut self.single);
                    for (sum, &part) in self.sum.iter_mut().zip(&self.single) {
                        *sum += part * volume as i32 / 100;
                    }
                }
            }
        }
        self.limit(out);
        self.output_level = level(out);
    }

    /// Master volume, then a soft limiter: gain ramps down in 2 ms and recovers in 200 ms,
    /// and peaks that get past it are rounded off instead of clipped. Audio that stays
    /// within full scale passes through unchanged.
    fn limit(&mut self, out: &mut [i16]) {
        let volume = i64::from(self.volume);
        for sample in &mut self.sum {
            *sample = (i64::from(*sample) * volume / 100) as i32;
        }
        let peak = self.sum.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
        let ceiling = if peak > 32_767 {
            32_767.0 / peak as f32
        } else {
            1.0
        };
        if self.limiter >= 1.0 && ceiling >= 1.0 {
            for (target, &sample) in out.iter_mut().zip(&self.sum) {
                *target = sample.clamp(-32_768, 32_767) as i16;
            }
            return;
        }
        for (target, &sample) in out.iter_mut().zip(&self.sum) {
            self.limiter = if self.limiter > ceiling {
                (self.limiter - ATTACK).max(ceiling)
            } else {
                (self.limiter + RELEASE).min(ceiling)
            };
            *target = soften(sample as f32 * self.limiter) as i16;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn boost_is_limited_smoothly() {
        let mut mixer = Mixer::new();
        let mut out = vec![0i16; STEREO];
        mixer.sum = vec![32_000; STEREO];
        mixer.limit(&mut out);
        assert!(
            out.iter().all(|&s| s == 32_000),
            "unboosted audio is untouched"
        );

        mixer.set_output_volume(MAX_VOLUME);
        for input in [20_000, -20_000] {
            mixer.limiter = 1.0;
            mixer.sum = vec![input; STEREO];
            mixer.limit(&mut out);
            assert!(out.iter().all(|s| s.unsigned_abs() < 32_767), "clipped");
            let steps = out.windows(2).map(|w| w[0].abs_diff(w[1])).max().unwrap();
            assert!(steps < 100, "gain stepped by {steps}");
            assert!(out[STEREO - 1].unsigned_abs() > 30_000);
        }
    }
}
