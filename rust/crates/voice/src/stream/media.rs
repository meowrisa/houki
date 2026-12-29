//! What a [`VoiceSession`](crate::gateway::VoiceSession) does differently when its
//! connection carries a stream.

use super::publish::Publisher;
use super::view::Viewer;
use super::{StreamRole, StreamStatus};
use crate::dave::DaveGroup;
use crate::gateway::{Output, SessionError};
use crate::packets::{self, H264_PAYLOAD, OPUS_PAYLOAD, PacketCrypto, PacketError, RTX_PAYLOAD};
use aaacord_types::json::Json;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::time::Instant;

/// Reports and repairs waiting to be sent. More are dropped.
const OUTBOX: usize = 512;
const NO_SOURCE: &str = "Discord didn\u{2019}t assign a screen source.";

/// The transport key and MLS group, once both exist.
pub(crate) struct Net<'a> {
    pub crypto: &'a mut PacketCrypto,
    pub group: &'a mut DaveGroup,
}

/// Sealed datagrams in reused buffers.
#[derive(Default)]
pub(crate) struct Outbox {
    ready: VecDeque<Vec<u8>>,
    free: Vec<Vec<u8>>,
    report: Vec<u8>,
}

impl Outbox {
    /// Queues the datagram `seal` writes.
    pub fn push(
        &mut self,
        seal: impl FnOnce(&mut Vec<u8>) -> Result<(), PacketError>,
    ) -> Result<(), PacketError> {
        if self.ready.len() >= OUTBOX {
            return Ok(());
        }
        let mut buffer = self.free.pop().unwrap_or_default();
        seal(&mut buffer)?;
        self.ready.push_back(buffer);
        Ok(())
    }

    /// Queues the RTCP report `build` writes.
    pub fn report(
        &mut self,
        crypto: &mut PacketCrypto,
        build: impl FnOnce(&mut Vec<u8>),
    ) -> Result<(), PacketError> {
        let mut report = std::mem::take(&mut self.report);
        build(&mut report);
        let result = self.push(|out| crypto.pack_control(&report, out));
        self.report = report;
        result
    }

    /// Swaps the oldest datagram into `out`.
    fn pop(&mut self, out: &mut Vec<u8>) -> bool {
        let Some(mut next) = self.ready.pop_front() else {
            return false;
        };
        std::mem::swap(out, &mut next);
        self.free.push(next);
        true
    }

    fn clear(&mut self) {
        self.free.extend(self.ready.drain(..));
    }
}

enum Side {
    Publisher(Box<Publisher>),
    Viewer(Box<Viewer>),
}

pub(crate) struct Media {
    side: Side,
    outbox: Outbox,
    epoch: Instant,
}

fn source(d: &Value, key: &str) -> u32 {
    d.field(key)
        .as_u64()
        .and_then(|v| u32::try_from(v).ok())
        .unwrap_or(0)
}

/// H.264 and Opus only. Voice opcodes 4 and 14.
pub(crate) fn check_codecs(d: &Value) -> Result<(), SessionError> {
    let other = |key, name: &str| {
        let codec = d.str_(key);
        !codec.is_empty() && !codec.eq_ignore_ascii_case(name)
    };
    if other("video_codec", "H264") {
        return Err(SessionError::Ended(
            "This stream needs a different video codec.".into(),
        ));
    }
    if other("audio_codec", "opus") {
        return Err(SessionError::Ended(
            "This stream needs a different audio codec.".into(),
        ));
    }
    Ok(())
}

fn text(op: u8, d: Value) -> Output {
    Output::Text(json!({ "op": op, "d": d }).to_string())
}

impl Media {
    pub fn new(role: StreamRole, seed: [u16; 2], now: Instant) -> Self {
        let side = match role {
            StreamRole::Publish {
                options,
                pictures,
                sound,
            } => Side::Publisher(Box::new(Publisher::new(options, pictures, sound, seed))),
            StreamRole::Watch {
                owner,
                pictures,
                mixer,
                volume,
            } => Side::Viewer(Box::new(Viewer::new(owner, pictures, mixer, volume))),
        };
        Self {
            side,
            outbox: Outbox::default(),
            epoch: now,
        }
    }

    /// Milliseconds since the stream began, never zero.
    fn ms(&self, now: Instant) -> u64 {
        now.saturating_duration_since(self.epoch).as_millis() as u64 + 1
    }

    pub fn publishing(&self) -> bool {
        matches!(self.side, Side::Publisher(_))
    }

    pub fn owner(&self) -> Option<&str> {
        match &self.side {
            Side::Publisher(_) => None,
            Side::Viewer(v) => Some(v.owner()),
        }
    }

    pub fn publisher(&mut self) -> Option<&mut Publisher> {
        match &mut self.side {
            Side::Publisher(p) => Some(p),
            Side::Viewer(_) => None,
        }
    }

    pub fn viewer(&mut self) -> Option<&mut Viewer> {
        match &mut self.side {
            Side::Publisher(_) => None,
            Side::Viewer(v) => Some(v),
        }
    }

    /// The extra identify fields.
    pub fn identify(d: &mut Value) {
        d["video"] = json!(true);
        d["streams"] = json!([{ "type": "screen", "rid": "100", "quality": 100 }]);
    }

    /// The extra select-protocol fields.
    pub fn protocol(&self, d: &mut Value) -> Result<(), SessionError> {
        let mut id = [0u8; 16];
        getrandom::fill(&mut id).map_err(|_| PacketError::Random)?;
        id[6] = (id[6] & 0x0f) | 0x40;
        id[8] = (id[8] & 0x3f) | 0x80;
        let id: String = id
            .iter()
            .enumerate()
            .map(|(i, b)| {
                let dash = if matches!(i, 4 | 6 | 8 | 10) { "-" } else { "" };
                format!("{dash}{b:02x}")
            })
            .collect();
        d["rtc_connection_id"] = json!(id);
        d["codecs"] = json!([
            { "name": "opus", "type": "audio", "priority": 1000, "payload_type": OPUS_PAYLOAD },
            {
                "name": "H264", "type": "video", "priority": 1000, "payload_type": H264_PAYLOAD,
                "rtx_payload_type": RTX_PAYLOAD, "encode": self.publishing(), "decode": true,
            },
        ]);
        Ok(())
    }

    /// Voice opcode 2: take our sources and tell the group what they are.
    pub fn discover(
        &mut self,
        d: &Value,
        audio: u32,
        group: &mut DaveGroup,
    ) -> Result<(), SessionError> {
        let publisher = match &mut self.side {
            Side::Viewer(viewer) => {
                viewer.assign(audio);
                return Ok(());
            }
            Side::Publisher(publisher) => publisher,
        };
        let layer = d
            .list("streams")
            .iter()
            .filter(|s| source(s, "ssrc") != 0)
            .min_by_key(|s| {
                let quality = s.int("quality").unwrap_or(0);
                (s.str_("rid") != "100", std::cmp::Reverse(quality))
            });
        let mut video = layer.map_or(0, |l| source(l, "ssrc"));
        let mut repair = layer.map_or(0, |l| source(l, "rtx_ssrc"));
        if video == 0 {
            video = source(d, "video_ssrc");
        }
        if repair == 0 {
            repair = source(d, "rtx_ssrc");
        }
        if repair == 0 && video != u32::MAX {
            repair = video + 1;
        }
        if video == 0 || video == audio || repair == 0 || repair == audio || repair == video {
            return Err(SessionError::Ended(NO_SOURCE.into()));
        }
        publisher.assign(audio, video, repair);
        group.assign_video(video)?;
        Ok(())
    }

    /// Voice opcode 12, then what a viewer wants or whether sound is coming.
    pub fn announce(&mut self, silenced: bool, out: &mut Vec<Output>) {
        match &mut self.side {
            Side::Publisher(p) => {
                p.request_key();
                let (audio, video, repair) = p.sources();
                out.push(text(
                    12,
                    json!({ "audio_ssrc": audio, "video_ssrc": video, "rtx_ssrc": repair,
                        "streams": p.layers() }),
                ));
            }
            Side::Viewer(v) => {
                out.push(text(
                    12,
                    json!({ "audio_ssrc": v.audio(), "video_ssrc": 0, "rtx_ssrc": 0, "streams": [] }),
                ));
                out.push(text(15, v.wants()));
            }
        }
        self.speaking(silenced, out);
    }

    /// Voice opcode 5 for stream sound.
    pub fn speaking(&self, silenced: bool, out: &mut Vec<Output>) {
        if let Side::Publisher(p) = &self.side
            && p.has_sound()
        {
            let speaking = if p.paused() || silenced { 0 } else { 2 };
            let (audio, ..) = p.sources();
            out.push(text(
                5,
                json!({ "speaking": speaking, "delay": 0, "ssrc": audio }),
            ));
        }
    }

    pub fn sync(&mut self, now: Instant, ready: bool, silenced: bool) {
        let now_ms = self.ms(now);
        if !ready {
            self.outbox.clear();
        }
        match &mut self.side {
            Side::Publisher(p) => p.sync(now, ready, !silenced),
            Side::Viewer(v) => v.sync(now, now_ms, ready),
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        match &self.side {
            Side::Publisher(p) => p.deadline(),
            Side::Viewer(v) => v.deadline(),
        }
    }

    /// `true` when the announced size changed.
    pub fn tick(&mut self, now: Instant, net: Net) -> Result<bool, SessionError> {
        let now_ms = self.ms(now);
        match &mut self.side {
            Side::Publisher(p) => Ok(p.tick(now, now_ms)),
            Side::Viewer(v) => v
                .tick(now, now_ms, net.crypto, net.group, &mut self.outbox)
                .map(|()| false),
        }
    }

    /// A datagram after discovery, while media may flow.
    pub fn receive(
        &mut self,
        now: Instant,
        data: &[u8],
        net: Net,
        clear: &mut Vec<u8>,
    ) -> Result<(), SessionError> {
        let now_ms = self.ms(now);
        match &mut self.side {
            Side::Publisher(p) => {
                if packets::is_control(data) && net.crypto.unpack_control(data, clear) {
                    p.feedback(now_ms, true, clear, net.crypto, &mut self.outbox)?;
                }
            }
            Side::Viewer(v) => {
                let micros = now.saturating_duration_since(self.epoch).as_micros() as u64;
                v.datagram(now_ms, micros / 250 + 1, data, net.crypto, net.group, clear);
            }
        }
        Ok(())
    }

    pub fn datagram(
        &mut self,
        now: Instant,
        silenced: bool,
        net: Net,
        out: &mut Vec<u8>,
    ) -> Result<bool, SessionError> {
        if self.outbox.pop(out) {
            return Ok(true);
        }
        let now_ms = self.ms(now);
        match &mut self.side {
            Side::Publisher(p) => p.datagram(now, now_ms, !silenced, net, &mut self.outbox, out),
            Side::Viewer(_) => Ok(false),
        }
    }

    pub fn now_ms(&self, now: Instant) -> u64 {
        self.ms(now)
    }

    pub fn status(&self, status: &mut StreamStatus, silenced: bool) {
        match &self.side {
            Side::Publisher(p) => {
                status.paused = p.paused();
                status.wanted = p.wanted();
                status.sound = p.has_sound() && status.ready && !p.paused() && !silenced;
                status.showing = p.showing();
                status.size = Some(p.size());
            }
            Side::Viewer(v) => {
                status.paused = v.paused();
                status.showing = v.showing();
            }
        }
    }

    pub fn close(&mut self) {
        self.outbox.clear();
        match &mut self.side {
            Side::Publisher(p) => p.close(),
            Side::Viewer(v) => v.close(),
        }
    }
}

impl Drop for Media {
    fn drop(&mut self) {
        self.close();
    }
}
