//! Watching: picks a layer, reassembles and decrypts it, asks for what was lost and
//! keeps only the newest picture. No I/O and no codec calls here.

use super::h264::{self, Reassembler, Rtp};
use super::media::Outbox;
use super::rtcp::{self, Arrivals, Feedback, Reception};
use super::{Decode, DecodeJob, Decoded, PictureSlot};
use crate::audio::{lock, monotonic_ms};
use crate::codec::Mixer;
use crate::dave::{DaveGroup, MediaKind};
use crate::gateway::SessionError;
use crate::packets::{self, OPUS_PAYLOAD, PacketCrypto, RTX_PAYLOAD};
use aaacord_types::Id;
use aaacord_types::json::Json;
use aaacord_types::media::AccessUnit;
use serde_json::{Map, Value, json};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

const TICK: Duration = Duration::from_millis(40);
/// Frames waiting for the decoder.
pub(crate) const DECODE_QUEUE: usize = 6;
const MAX_LAYERS: usize = 16;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Layer {
    video: u32,
    repair: u32,
    quality: i64,
}

/// What the publisher announced, best layer first.
#[derive(Default)]
struct Remote {
    audio: u32,
    layers: Vec<Layer>,
}

impl Remote {
    fn preferred(&self) -> Layer {
        self.layers.first().copied().unwrap_or_default()
    }

    fn find(&self, video: u32) -> Layer {
        self.layers
            .iter()
            .find(|l| l.video == video)
            .copied()
            .unwrap_or_default()
    }
}

fn source(d: &Value, key: &str) -> u32 {
    d.field(key)
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0)
}

fn repair_of(video: u32, repair: u32) -> u32 {
    if repair != 0 {
        repair
    } else {
        video.checked_add(1).unwrap_or(0)
    }
}

/// Decrypted frames on their way to the decoder, and their recycled buffers.
#[derive(Default)]
struct Frames {
    jobs: VecDeque<DecodeJob>,
    spare: Vec<Vec<u8>>,
}

impl Frames {
    fn recycle(&mut self, buffer: Vec<u8>) {
        if self.spare.len() < DECODE_QUEUE + 2 {
            self.spare.push(buffer);
        }
    }

    /// Returns whether a keyframe is still needed.
    fn emit(
        &mut self,
        group: &mut DaveGroup,
        owner: &str,
        version: u64,
        sealed: &[u8],
        need_key: bool,
    ) -> bool {
        let mut data = self.spare.pop().unwrap_or_default();
        // Frame sizes vary by a few bytes, and DAVE's trailer grows with its
        // nonce. Rounding up keeps a buffer from growing again for either.
        data.clear();
        data.reserve(sealed.len().next_power_of_two());
        if !group.decrypt(owner, MediaKind::Video, sealed, &mut data) {
            self.recycle(data);
            return true;
        }
        let key = h264::contains_unit(&data, 5);
        if (need_key && !key) || self.jobs.len() >= DECODE_QUEUE {
            self.recycle(data);
            return true;
        }
        self.jobs.push_back(DecodeJob {
            unit: AccessUnit { data, key },
            version,
        });
        false
    }

    fn clear(&mut self) {
        while let Some(job) = self.jobs.pop_front() {
            self.recycle(job.unit.data);
        }
    }
}

pub(crate) struct Viewer {
    owner: Id,
    track: Id,
    me: u32,
    mixer: Arc<Mutex<Mixer>>,
    pictures: PictureSlot,
    remote: Remote,
    selected: Layer,
    receiver: Reassembler,
    arrivals: Arrivals,
    frames: Frames,
    version: Arc<AtomicU64>,
    sound_source: u32,
    paused: bool,
    muted: bool,
    decoder_needs_key: bool,
    switched: u64,
    last_picture: u64,
    last_packet: Option<u64>,
    last_report: Option<u64>,
    last_loss_request: Option<u64>,
    last_timing: Option<u64>,
    last_sender: u32,
    sender_at: u64,
    lost: u32,
    received: u32,
    next_tick: Option<Instant>,
    plain: Vec<u8>,
    scratch: Vec<u8>,
}

impl Viewer {
    pub fn new(owner: Id, pictures: PictureSlot, mixer: Arc<Mutex<Mixer>>, volume: i32) -> Self {
        let track: Id = format!("stream:{owner}").into();
        let mut viewer = Self {
            owner,
            track,
            me: 0,
            mixer,
            pictures,
            remote: Remote::default(),
            selected: Layer::default(),
            receiver: Reassembler::new(),
            arrivals: Arrivals::new(),
            frames: Frames::default(),
            version: Arc::new(AtomicU64::new(0)),
            sound_source: 0,
            paused: false,
            muted: false,
            decoder_needs_key: false,
            switched: 0,
            last_picture: 0,
            last_packet: None,
            last_report: None,
            last_loss_request: None,
            last_timing: None,
            last_sender: 0,
            sender_at: 0,
            lost: 0,
            received: 0,
            next_tick: None,
            plain: Vec::with_capacity(packets::MAX_DATAGRAM),
            scratch: Vec::with_capacity(1600),
        };
        viewer.pictures.clear();
        viewer.volume(volume);
        viewer
    }

    pub fn owner(&self) -> &str {
        &self.owner
    }

    pub fn assign(&mut self, audio: u32) {
        self.me = audio;
    }

    pub fn audio(&self) -> u32 {
        self.me
    }

    pub fn version(&self) -> Arc<AtomicU64> {
        self.version.clone()
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn showing(&self) -> bool {
        self.last_picture != 0
    }

    pub fn source_paused(&mut self, paused: bool) {
        self.paused = paused;
    }

    pub fn volume(&mut self, percent: i32) {
        self.muted = percent <= 0;
        let mut mixer = lock(&self.mixer);
        mixer.set_volume(&self.track, percent);
        if self.muted {
            mixer.remove(&self.track);
        }
    }

    /// Voice opcode 5.
    pub fn speaker(&mut self, d: &Value) {
        let audio = source(d, "ssrc");
        if d.str_("user_id") == &*self.owner && audio > 0 {
            self.remote.audio = audio;
        }
    }

    /// Voice opcode 12 from the publisher. `true` when the wanted sources changed.
    pub fn video(&mut self, d: &Value) -> bool {
        if d.str_("user_id") != &*self.owner {
            return false;
        }
        let primary = source(d, "video_ssrc");
        let audio = match source(d, "audio_ssrc") {
            0 => self.remote.audio,
            audio => audio,
        };
        let announced = d.list("streams");
        let announced = &announced[..announced.len().min(MAX_LAYERS)];
        // Even when the top-level SSRC is fixed, the SFU can forward another
        // advertised layer. Only accept sources mapped to this stream owner.
        let mut active: Vec<Layer> = announced
            .iter()
            .filter(|s| s.field("active").as_bool() != Some(false))
            .map(|s| {
                let video = source(s, "ssrc");
                Layer {
                    video,
                    repair: repair_of(video, source(s, "rtx_ssrc")),
                    quality: s.int("quality").unwrap_or(100).clamp(0, 100),
                }
            })
            .filter(|l| l.video != 0 && l.video != audio)
            .collect();
        active.sort_by_key(|l| (std::cmp::Reverse(l.quality), l.video != primary));
        let mut seen = [0u32; MAX_LAYERS];
        let mut count = 0;
        active.retain(|l| {
            let new = !seen[..count].contains(&l.video);
            if new {
                seen[count] = l.video;
                count += 1;
            }
            new
        });
        if announced.is_empty() && primary != 0 && primary != audio {
            active = vec![Layer {
                video: primary,
                repair: repair_of(primary, source(d, "rtx_ssrc")),
                quality: 100,
            }];
        }
        if self.remote.audio == audio && self.remote.layers == active {
            return false;
        }
        self.remote = Remote {
            audio,
            layers: active,
        };
        true
    }

    /// The body of voice opcode 15.
    pub fn wants(&self) -> Value {
        let mut wants = Map::new();
        wants.insert("any".into(), json!(100));
        let video = self.remote.preferred().video;
        if video != 0 {
            let key = video.to_string();
            let mut pixels = Map::new();
            pixels.insert(key.clone(), json!(2560 * 1440));
            wants.insert(key, json!(100));
            wants.insert("pixelCounts".into(), Value::Object(pixels));
        }
        Value::Object(wants)
    }

    fn select(&mut self, layer: Layer, now_ms: u64) {
        self.version.fetch_add(1, Ordering::AcqRel);
        self.pictures.clear();
        self.last_picture = 0;
        self.selected = layer;
        self.receiver.reset();
        self.arrivals.reset();
        self.frames.clear();
        self.switched = now_ms;
        self.last_sender = 0;
        self.lost = 0;
        self.received = 0;
        self.last_packet = None;
        self.last_report = None;
        self.last_loss_request = None;
        self.last_timing = None;
    }

    /// Call after anything changed.
    pub fn sync(&mut self, now: Instant, now_ms: u64, ready: bool) {
        let playing = ready && !self.paused;
        let current = if playing {
            self.remote.find(self.selected.video)
        } else {
            Layer::default()
        };
        let next = if playing && current.video == 0 {
            self.remote.preferred()
        } else {
            current
        };
        if self.selected != next {
            self.select(next, now_ms);
        }
        let sound = if playing { self.remote.audio } else { 0 };
        if self.sound_source != sound {
            self.sound_source = sound;
            lock(&self.mixer).remove(&self.track);
        }
        if playing && self.selected.video != 0 {
            self.next_tick.get_or_insert(now + TICK);
        } else {
            self.next_tick = None;
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.next_tick
    }

    pub fn tick(
        &mut self,
        now: Instant,
        now_ms: u64,
        crypto: &mut PacketCrypto,
        group: &mut DaveGroup,
        outbox: &mut Outbox,
    ) -> Result<(), SessionError> {
        let Some(due) = self.next_tick.filter(|&at| now >= at) else {
            return Ok(());
        };
        self.next_tick = Some(if due + TICK > now {
            due + TICK
        } else {
            now + TICK
        });
        let (me, video) = (self.me, self.selected.video);
        if std::mem::take(&mut self.decoder_needs_key) {
            self.receiver.need_key = true;
        }
        let version = self.version.load(Ordering::Acquire);
        let (frames, owner) = (&mut self.frames, &*self.owner);
        let gaps = self.receiver.feedback(now_ms, &mut |sealed, _, need_key| {
            frames.emit(group, owner, version, sealed, need_key)
        });
        if !gaps.as_slice().is_empty() {
            outbox.report(crypto, |out| rtcp::nack(out, me, video, gaps.as_slice()))?;
        }
        let since = |at: Option<u64>| at.map_or(u64::MAX, |at| now_ms.saturating_sub(at));
        let need_key = self.receiver.need_key;
        let stalled = now_ms.saturating_sub(self.last_picture.max(self.switched)) >= 4000;
        if (need_key || stalled)
            && since(self.last_loss_request) >= if need_key { 750 } else { 3000 }
        {
            self.last_loss_request = Some(now_ms);
            outbox.report(crypto, |out| rtcp::picture_loss(out, me, video))?;
        }
        if since(self.last_timing) >= 100 && self.arrivals.take(me, video, &mut self.scratch) {
            self.last_timing = Some(now_ms);
            outbox.push(|out| crypto.pack_control(&self.scratch, out))?;
        }
        if since(self.last_report) >= 3000 && self.receiver.received > 0 {
            let missed = self.receiver.lost.wrapping_sub(self.lost);
            let got = self.receiver.received.wrapping_sub(self.received);
            let expected = u64::from(got) + u64::from(missed);
            let report = Reception {
                lost: self.receiver.lost,
                extended_sequence: self.receiver.extended_sequence,
                jitter: self.receiver.jitter(),
                fraction: (256 * u64::from(missed) / expected.max(1)).min(255) as u8,
                last_sender: self.last_sender,
                since_sender_ms: now_ms.saturating_sub(self.sender_at),
            };
            self.lost = self.receiver.lost;
            self.received = self.receiver.received;
            self.last_report = Some(now_ms);
            outbox.report(crypto, |out| rtcp::receiver_report(out, me, video, report))?;
        }
        Ok(())
    }

    /// A media or RTCP datagram. `clear` is scratch for the opened packet.
    pub fn datagram(
        &mut self,
        now_ms: u64,
        arrived: u64,
        data: &[u8],
        crypto: &PacketCrypto,
        group: &mut DaveGroup,
        clear: &mut Vec<u8>,
    ) {
        if self.paused {
            return;
        }
        if packets::is_control(data) {
            if crypto.unpack_control(data, clear)
                && let Some(stamp) = Feedback::parse(clear, self.selected.video).last_sender
            {
                self.last_sender = stamp;
                self.sender_at = now_ms;
            }
            return;
        }
        let Some(packet) = crypto.unpack(data, true, clear) else {
            return;
        };
        let payload = &clear[packet.payload.clone()];
        if packet.payload_type == OPUS_PAYLOAD {
            if !self.muted
                && self.remote.audio != 0
                && packet.ssrc == self.remote.audio
                && group.decrypt(&self.owner, MediaKind::Audio, payload, &mut self.plain)
            {
                lock(&self.mixer).push(&self.track, packet.sequence, &self.plain, monotonic_ms());
            }
            return;
        }
        if self.selected.video == 0 {
            return;
        }
        if packet.payload_type == RTX_PAYLOAD {
            if self.selected.repair == 0 || packet.ssrc != self.selected.repair {
                return;
            }
        } else {
            if packet.ssrc != self.selected.video {
                let incoming = self.remote.find(packet.ssrc);
                let recent = self
                    .last_packet
                    .is_some_and(|at| now_ms.saturating_sub(at) < 750);
                if incoming.video == 0 || (incoming.quality <= self.selected.quality && recent) {
                    return;
                }
                self.select(incoming, now_ms);
            }
            self.last_packet = Some(now_ms);
        }
        if let Some(sequence) = packet.transport_sequence {
            self.arrivals.record(sequence, arrived);
        }
        let version = self.version.load(Ordering::Acquire);
        let (frames, owner) = (&mut self.frames, &*self.owner);
        self.receiver.push(
            Rtp {
                sequence: packet.sequence,
                timestamp: packet.timestamp,
                payload_type: packet.payload_type,
                marker: packet.marker,
                payload,
            },
            now_ms,
            &mut |sealed, _, need_key| frames.emit(group, owner, version, sealed, need_key),
        );
    }

    pub fn job(&mut self) -> Option<DecodeJob> {
        self.frames.jobs.pop_front()
    }

    /// The decoder was too busy for this frame.
    pub fn dropped(&mut self, job: DecodeJob) {
        self.receiver.need_key = true;
        self.frames.recycle(job.unit.data);
    }

    pub fn decoded(&mut self, now_ms: u64, done: Decoded) -> Result<(), SessionError> {
        let Decoded {
            unit,
            version,
            outcome,
        } = done;
        self.frames.recycle(unit.data);
        if self.paused || version != self.version.load(Ordering::Acquire) {
            return Ok(());
        }
        match outcome {
            Decode::Picture(picture) => {
                self.pictures.offer(picture);
                self.last_picture = now_ms;
            }
            Decode::NeedKey => self.decoder_needs_key = true,
            Decode::Failed(error) => return Err(SessionError::Ended(error.0.to_string())),
            Decode::Nothing => {}
        }
        Ok(())
    }

    pub fn close(&mut self) {
        self.version.fetch_add(1, Ordering::AcqRel);
        lock(&self.mixer).remove(&self.track);
        self.pictures.clear();
        self.frames.clear();
        self.next_tick = None;
    }
}
