//! Publishing: paces frames from the newest picture, protects and packetizes them,
//! answers feedback and sends stream sound. No I/O and no codec calls here.

use super::h264::{self, Cursor, H264Error, MAX_FRAME, Packetizer};
use super::rtcp::{self, Feedback};
use super::{EncodeJob, Encoded, PictureSlot, SoundInput};
use super::{Net, media::Outbox};
use crate::dave::MediaKind;
use crate::gateway::SessionError;
use crate::packets::VideoHeader;
use aaacord_types::json::Json;
use aaacord_types::media::{AccessUnit, EncoderSettings, Picture};
use serde_json::{Value, json};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};

const MIN_BITRATE: u32 = 192_000;
/// Packets before yielding, so a large intra frame spreads over the send queue.
const BURST: u32 = 24;
const BURST_PAUSE: Duration = Duration::from_millis(1);
/// A keyframe request is honoured this long after the previous keyframe.
const KEY_THROTTLE_MS: u64 = 250;
const KEY_EVERY_MS: u64 = 2000;
/// A picture that has not changed is sent again this often.
const REPEAT_MS: u64 = 1000;
const REPORT_EVERY_MS: u64 = 5000;
const REPAIRS_PER_SECOND: u32 = 256;

/// The Go Live choices.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PublishOptions {
    height: u32,
    fps: u32,
}

impl PublishOptions {
    pub const HEIGHTS: [u32; 6] = [1440, 1080, 720, 540, 480, 360];
    pub const RATES: [u32; 3] = [15, 30, 60];

    /// Anything else falls back to 720p30.
    pub fn live(height: u32, fps: u32) -> Self {
        Self {
            height: if Self::HEIGHTS.contains(&height) {
                height
            } else {
                720
            },
            fps: if Self::RATES.contains(&fps) { fps } else { 30 },
        }
    }

    pub fn height(self) -> u32 {
        self.height
    }

    pub fn fps(self) -> u32 {
        self.fps
    }

    /// The largest bitrate for these choices.
    pub fn bitrate(self) -> u32 {
        let base = match self.height {
            0..=360 => 700_000,
            361..=540 => 1_400_000,
            541..=720 => 2_500_000,
            721..=1080 => 5_000_000,
            _ => 9_000_000,
        };
        base * if self.fps == 60 { 3 } else { 2 } / 2
    }
}

/// The encoded size for a source: within `max_height` at 16:9, even, never upscaled,
/// and above the 32 pixels the Windows encoder refuses.
pub fn fit(width: u32, height: u32, max_height: u32) -> (u32, u32) {
    let (w, h) = (f64::from(width.max(1)), f64::from(height.max(1)));
    let limit = f64::from(max_height);
    let scale = (limit / h).min(limit * 16.0 / 9.0 / w).min(1.0);
    let even = |value: f64| ((value * scale).round_ties_even() as u32).max(1) & !1;
    (even(w).max(34), even(h).max(34))
}

enum Stage {
    Idle,
    Encoding {
        version: u64,
        picture: Picture,
        at: u64,
    },
    Sending {
        version: u64,
        cursor: Cursor,
        timestamp: u32,
        key: bool,
        at: u64,
        burst: u32,
        resume: Option<Instant>,
    },
}

#[derive(Default)]
struct Counter {
    packets: u32,
    octets: u32,
    reported: Option<u64>,
}

impl Counter {
    fn add(&mut self, octets: usize) {
        self.packets = self.packets.wrapping_add(1);
        self.octets = self.octets.wrapping_add(octets as u32);
    }

    fn report_due(&mut self, now_ms: u64) -> bool {
        let due = self
            .reported
            .is_none_or(|at| now_ms.saturating_sub(at) >= REPORT_EVERY_MS);
        if due {
            self.reported = Some(now_ms);
        }
        due
    }
}

pub(crate) struct Publisher {
    options: PublishOptions,
    pictures: PictureSlot,
    sound: Option<SoundInput>,
    video: u32,
    repair: u32,
    audio: u32,
    packetizer: Packetizer,
    requested: i64,
    target: u32,
    size: (u32, u32),
    paused: bool,
    force_key: bool,
    version: u64,
    previous: Option<Picture>,
    last_key: Option<u64>,
    last_sent: u64,
    next_frame: Option<Instant>,
    stage: Stage,
    job: Option<EncodeJob>,
    unit: AccessUnit,
    sealed: Vec<u8>,
    sealed_sound: Vec<u8>,
    video_sent: Counter,
    sound_sent: Counter,
    repair_window: u64,
    repairs: u32,
    last_rate: Option<u64>,
    showing: bool,
}

impl Publisher {
    pub fn new(
        options: PublishOptions,
        pictures: PictureSlot,
        sound: Option<SoundInput>,
        seed: [u16; 2],
    ) -> Self {
        let (width, height) = pictures
            .latest()
            .map_or((2560, 1440), |p| (p.width, p.height));
        pictures.set_closed(false);
        Self {
            options,
            size: fit(width, height, options.height),
            pictures,
            sound,
            video: 0,
            repair: 0,
            audio: 0,
            packetizer: Packetizer::new(seed),
            requested: 100,
            target: options.bitrate(),
            paused: false,
            force_key: true,
            version: 0,
            previous: None,
            last_key: None,
            last_sent: 0,
            next_frame: None,
            stage: Stage::Idle,
            job: None,
            unit: AccessUnit::default(),
            sealed: Vec::new(),
            sealed_sound: Vec::with_capacity(1600),
            video_sent: Counter::default(),
            sound_sent: Counter::default(),
            repair_window: 0,
            repairs: 0,
            last_rate: None,
            showing: false,
        }
    }

    pub fn assign(&mut self, audio: u32, video: u32, repair: u32) {
        (self.audio, self.video, self.repair) = (audio, video, repair);
    }

    pub fn sources(&self) -> (u32, u32, u32) {
        (self.audio, self.video, self.repair)
    }

    pub fn paused(&self) -> bool {
        self.paused
    }

    pub fn wanted(&self) -> bool {
        self.requested > 0
    }

    pub fn showing(&self) -> bool {
        self.showing
    }

    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    pub fn has_sound(&self) -> bool {
        self.sound.is_some()
    }

    pub fn request_key(&mut self) {
        self.force_key = true;
    }

    fn live(&self, ready: bool) -> bool {
        ready && self.requested > 0 && !self.paused && self.pictures.occupied()
    }

    fn drop_packets(&mut self) {
        self.packetizer.clear();
        self.force_key = true;
    }

    /// Call after anything changed. `audible` excludes server mute and deafen.
    pub fn sync(&mut self, now: Instant, ready: bool, audible: bool) {
        if let Some(sound) = &self.sound {
            sound.set_open(ready && !self.paused && audible);
        }
        if self.live(ready) {
            self.next_frame.get_or_insert(now);
        } else {
            self.next_frame = None;
            let sending = matches!(self.stage, Stage::Sending { .. });
            if sending {
                self.stage = Stage::Idle;
            }
            if self.previous.take().is_some() || sending {
                self.drop_packets();
            }
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        let resume = match &self.stage {
            Stage::Sending { resume, .. } => *resume,
            _ => None,
        };
        [self.next_frame, resume].into_iter().flatten().min()
    }

    /// Starts the next frame when one is due. `true` when the announced size changed.
    pub fn tick(&mut self, now: Instant, now_ms: u64) -> bool {
        let Some(due) = self.next_frame.filter(|&at| now >= at) else {
            return false;
        };
        let period = Duration::from_secs(1) / self.options.fps;
        self.next_frame = Some(if due + period > now {
            due + period
        } else {
            now + period
        });
        if !matches!(self.stage, Stage::Idle) {
            return false;
        }
        let Some(picture) = self.pictures.latest() else {
            return false;
        };
        let since_key = self.last_key.map_or(u64::MAX, |at| now_ms - at);
        let mut key = (self.force_key && since_key > KEY_THROTTLE_MS) || since_key > KEY_EVERY_MS;
        let unchanged = self
            .previous
            .as_ref()
            .is_some_and(|p| Arc::ptr_eq(p.bgra(), picture.bgra()));
        if unchanged && !key && now_ms.saturating_sub(self.last_sent) < REPEAT_MS {
            return false;
        }
        let max = self.options.bitrate();
        let share = (u64::from(max) * self.requested as u64 / 100) as u32;
        let bitrate = self.target.min(share).clamp(MIN_BITRATE, max);
        let size = fit(picture.width, picture.height, self.options.height);
        let resized = size != self.size;
        if resized {
            self.size = size;
            key = true;
        }
        self.job = Some(EncodeJob {
            picture: picture.clone(),
            settings: EncoderSettings {
                width: size.0,
                height: size.1,
                fps: self.options.fps,
                bitrate,
            },
            key,
            unit: std::mem::take(&mut self.unit),
        });
        self.stage = Stage::Encoding {
            version: self.version,
            picture,
            at: now_ms,
        };
        resized
    }

    pub fn job(&mut self) -> Option<EncodeJob> {
        self.job.take()
    }

    pub fn encoded(&mut self, done: Encoded, net: Net) -> Result<(), SessionError> {
        let Encoded { unit, result } = done;
        let stage = std::mem::replace(&mut self.stage, Stage::Idle);
        let Stage::Encoding {
            version,
            picture,
            at,
        } = stage
        else {
            self.stage = stage;
            return Ok(());
        };
        let produced = result.map_err(|error| SessionError::Ended(error.0.to_string()))?;
        if produced && version == self.version && unit.data.len() <= MAX_FRAME {
            let key = h264::contains_unit(&unit.data, 5);
            if net
                .group
                .encrypt(MediaKind::Video, &unit.data, &mut self.sealed)?
            {
                self.previous = Some(picture);
                self.last_sent = at;
                self.stage = Stage::Sending {
                    version,
                    cursor: Cursor::default(),
                    timestamp: at.wrapping_mul(90) as u32,
                    key,
                    at,
                    burst: 0,
                    resume: None,
                };
            } else {
                self.force_key = true;
            }
        } else if produced {
            self.force_key = true;
        }
        self.unit = unit;
        Ok(())
    }

    /// Writes the next sound or paced video datagram into `out`.
    pub fn datagram(
        &mut self,
        now: Instant,
        now_ms: u64,
        audible: bool,
        net: Net,
        outbox: &mut Outbox,
        out: &mut Vec<u8>,
    ) -> Result<bool, SessionError> {
        while let Some(opus) = self.sound.as_ref().and_then(SoundInput::pop) {
            if self.paused
                || !audible
                || !net
                    .group
                    .encrypt(MediaKind::Audio, opus.as_slice(), &mut self.sealed_sound)?
            {
                continue;
            }
            net.crypto.pack_audio(&self.sealed_sound, out)?;
            self.sound_sent.add(self.sealed_sound.len());
            if self.sound_sent.report_due(now_ms) {
                let timestamp = u32::from_be_bytes([out[4], out[5], out[6], out[7]]);
                let (source, sent) = (self.audio, &self.sound_sent);
                outbox.report(net.crypto, |report| {
                    rtcp::sender_report(
                        report,
                        source,
                        timestamp,
                        sent.packets,
                        sent.octets,
                        SystemTime::now(),
                    );
                })?;
            }
            return Ok(true);
        }
        let Stage::Sending {
            version,
            cursor,
            timestamp,
            key,
            at,
            burst,
            resume,
        } = &mut self.stage
        else {
            return Ok(false);
        };
        if resume.is_some_and(|at| now < at) {
            return Ok(false);
        }
        *resume = None;
        if *version != self.version || self.requested == 0 || self.paused {
            self.stage = Stage::Idle;
            self.drop_packets();
            return Ok(false);
        }
        let fragment = self
            .packetizer
            .next(&self.sealed, cursor, *timestamp)
            .map_err(|error: H264Error| SessionError::Ended(error.to_string()))?;
        let Some(fragment) = fragment else {
            self.stage = Stage::Idle;
            return Ok(false);
        };
        net.crypto.pack_video(
            VideoHeader {
                ssrc: self.video,
                sequence: fragment.sequence,
                timestamp: fragment.timestamp,
                marker: fragment.marker,
            },
            &fragment.payload,
            None,
            out,
        )?;
        self.video_sent.add(fragment.payload.len());
        *burst += 1;
        if burst.is_multiple_of(BURST) {
            *resume = Some(now + BURST_PAUSE);
        }
        if fragment.marker {
            let (key, at, timestamp) = (*key, *at, *timestamp);
            self.stage = Stage::Idle;
            if key {
                self.last_key = Some(at);
                self.force_key = false;
            }
            self.showing = true;
            if self.video_sent.report_due(at) {
                let (source, sent) = (self.video, &self.video_sent);
                outbox.report(net.crypto, |report| {
                    rtcp::sender_report(
                        report,
                        source,
                        timestamp,
                        sent.packets,
                        sent.octets,
                        SystemTime::now(),
                    );
                })?;
            }
        }
        Ok(true)
    }

    /// Feedback about our video from an authenticated RTCP packet.
    pub fn feedback(
        &mut self,
        now_ms: u64,
        ready: bool,
        report: &[u8],
        crypto: &mut crate::packets::PacketCrypto,
        outbox: &mut Outbox,
    ) -> Result<(), SessionError> {
        if !ready || self.paused || self.requested == 0 {
            return Ok(());
        }
        let found = Feedback::parse(report, self.video);
        if found.key_frame {
            self.force_key = true;
        }
        if now_ms.saturating_sub(self.repair_window) >= 1000 {
            self.repair_window = now_ms;
            self.repairs = 0;
        }
        for &missing in found.missing() {
            if self.repairs >= REPAIRS_PER_SECOND || self.repair == 0 {
                break;
            }
            let Some((sequence, fragment)) = self.packetizer.retransmit(missing) else {
                continue;
            };
            self.repairs += 1;
            let video = VideoHeader {
                ssrc: self.video,
                sequence: fragment.sequence,
                timestamp: fragment.timestamp,
                marker: fragment.marker,
            };
            let repair = Some((self.repair, sequence));
            outbox.push(|out| crypto.pack_video(video, &fragment.payload, repair, out))?;
        }
        let max = self.options.bitrate();
        if let Some(cap) = found.max_bitrate.filter(|&cap| cap > 0) {
            self.target = cap.clamp(MIN_BITRATE, max);
        } else if let Some(loss) = found.loss
            && self
                .last_rate
                .is_none_or(|at| now_ms.saturating_sub(at) >= 1000)
        {
            self.last_rate = Some(now_ms);
            if loss >= 13 {
                self.target = (self.target / 5 * 4).max(MIN_BITRATE);
            } else if loss < 3 {
                self.target = (self.target + 80_000).min(max);
            }
        }
        Ok(())
    }

    /// Voice opcode 15. `true` when the layer switched on or off.
    pub fn quality(&mut self, d: &Value) -> bool {
        let next = d
            .int(&self.video.to_string())
            .or_else(|| d.int("any"))
            .unwrap_or(self.requested)
            .clamp(0, 100);
        let changed = (self.requested > 0) != (next > 0);
        self.requested = next;
        changed
    }

    /// The `streams` of voice opcode 12.
    pub fn layers(&self) -> Value {
        json!([{
            "type": "video",
            "rid": "100",
            "quality": 100,
            "active": self.requested > 0 && !self.paused,
            "ssrc": self.video,
            "rtx_ssrc": self.repair,
            "max_framerate": self.options.fps,
            "max_bitrate": self.options.bitrate(),
            "max_resolution": { "type": "fixed", "width": self.size.0, "height": self.size.1 },
        }])
    }

    pub fn pause(&mut self, paused: bool) {
        self.paused = paused;
        self.version += 1;
        // Nothing captured before or during a pause is shown after it.
        self.pictures.set_closed(paused);
        if paused {
            self.packetizer.clear();
            if let Some(sound) = &self.sound {
                sound.set_open(false);
            }
        } else {
            self.force_key = true;
        }
    }

    pub fn close(&mut self) {
        self.pictures.clear();
        if let Some(sound) = &self.sound {
            sound.set_open(false);
        }
        self.packetizer.clear();
        self.stage = Stage::Idle;
        self.job = None;
        self.previous = None;
        self.next_frame = None;
    }
}
