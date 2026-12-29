//! Malformed input with fixed seeds: nothing may panic, and nothing a peer sends may
//! make one allocation larger than a frame.

use crate::alloc;
use crate::harness::*;
use aaacord_voice::packets::{H264_PAYLOAD, Mode, PacketCrypto, RTX_PAYLOAD, VideoHeader};
use aaacord_voice::stream::h264::{
    Cursor, MAX_FRAME, MAX_NACK, MAX_PAYLOAD, Packetizer, Reassembler, Rtp,
};
use aaacord_voice::stream::rtcp::{self, Feedback};
use aaacord_voice::stream::{StreamJoin, StreamProgress};
use serde_json::{Value, json};

/// xorshift64*, so a failure repeats exactly.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }

    fn byte(&mut self) -> u8 {
        self.next() as u8
    }

    /// Mostly short, sometimes long, biased towards small values that look like
    /// lengths and types.
    fn bytes(&mut self, max: usize) -> Vec<u8> {
        let length = if self.below(10) == 0 {
            self.below(max + 1)
        } else {
            self.below(64)
        };
        (0..length)
            .map(|_| match self.below(4) {
                0 => self.below(8) as u8,
                _ => self.byte(),
            })
            .collect()
    }

    /// Flips, cuts or extends a valid message.
    fn mutate(&mut self, data: &mut Vec<u8>) {
        for _ in 0..1 + self.below(4) {
            match self.below(4) {
                0 if !data.is_empty() => {
                    let at = self.below(data.len());
                    data[at] ^= 1 << self.below(8);
                }
                1 if !data.is_empty() => {
                    let at = self.below(data.len());
                    data[at] = self.byte();
                }
                2 => data.truncate(self.below(data.len() + 1)),
                _ => {
                    let extra = self.bytes(32);
                    data.extend(extra);
                }
            }
        }
    }
}

#[test]
fn reports() {
    let mut rng = Rng(0x5eed_0001);
    let mut valid = Vec::new();
    let mut parts = Vec::new();
    rtcp::nack(&mut parts, 1, 12, &[1, 2, 3, 40, 65_535]);
    valid.extend_from_slice(&parts);
    rtcp::picture_loss(&mut parts, 1, 12);
    valid.extend_from_slice(&parts);
    rtcp::receiver_report(&mut parts, 1, 12, Default::default());
    valid.extend_from_slice(&parts);
    let mut arrivals = rtcp::Arrivals::new();
    for i in 0..40u16 {
        arrivals.record(i * 3, u64::from(i) * 7 + 1);
    }
    assert!(arrivals.take(1, 12, &mut parts));
    valid.extend_from_slice(&parts);
    alloc::reset_largest();
    for _ in 0..200_000 {
        let mut data = if rng.below(2) == 0 {
            rng.bytes(1500)
        } else {
            let mut data = valid.clone();
            rng.mutate(&mut data);
            data
        };
        if rng.below(3) == 0 && data.len() >= 4 {
            data[1] = 205 + rng.below(2) as u8;
        }
        let found = Feedback::parse(&data, 12);
        assert!(found.missing().len() <= MAX_NACK);
    }
    // Arrivals from anywhere.
    let mut out = Vec::new();
    for _ in 0..100_000 {
        arrivals.record(rng.next() as u16, rng.next() >> rng.below(64));
        if rng.below(20) == 0 && arrivals.take(1, 12, &mut out) {
            assert!(out.len() <= 1200, "{}", out.len());
            Feedback::parse(&out, 12);
        }
    }
    assert!(alloc::largest() < 16 << 10, "{}", alloc::largest());
}

#[test]
fn reassembly() {
    let mut rng = Rng(0x5eed_0002);
    let mut receiver = Reassembler::new();
    let (mut sequence, mut now) = (0u16, 0u64);
    let mut frames = 0u32;
    alloc::reset_largest();
    for i in 0..300_000u32 {
        let mut payload = rng.bytes(4200);
        if !payload.is_empty() {
            // Mostly real packet types.
            match rng.below(4) {
                0 => payload[0] = 1 + rng.below(23) as u8,
                1 => payload[0] = 24,
                2 => payload[0] = 28,
                _ => {}
            }
        }
        sequence = match rng.below(20) {
            0 => rng.next() as u16,
            1 => sequence.wrapping_sub(rng.below(8) as u16),
            2 => sequence.wrapping_add(1 + rng.below(2000) as u16),
            _ => sequence.wrapping_add(1),
        };
        now += rng.below(8) as u64;
        let mut emit = |frame: &[u8], _: u32, need: bool| {
            assert!(frame.len() <= MAX_FRAME);
            frames += 1;
            need && rng_bit(frame)
        };
        receiver.push(
            Rtp {
                sequence,
                timestamp: i / 3,
                payload_type: match rng.below(8) {
                    0 => RTX_PAYLOAD,
                    1 => rng.byte(),
                    _ => H264_PAYLOAD,
                },
                marker: rng.below(4) == 0,
                payload: &payload,
            },
            now,
            &mut emit,
        );
        if rng.below(16) == 0 {
            now += rng.below(700) as u64;
            assert!(receiver.feedback(now, &mut emit).as_slice().len() <= MAX_NACK);
        }
        if rng.below(10_000) == 0 {
            receiver.reset();
        }
    }
    assert!(frames > 1000, "{frames}");
    assert!(alloc::largest() <= 2 * MAX_FRAME, "{}", alloc::largest());
}

fn rng_bit(frame: &[u8]) -> bool {
    frame.len() % 2 == 0
}

#[test]
fn packetizing() {
    let mut rng = Rng(0x5eed_0003);
    let mut sender = Packetizer::new([65_000, 1]);
    let mut receiver = Reassembler::new();
    for round in 0..2_000u32 {
        // Well-formed access units round-trip exactly.
        let mut frame = Vec::new();
        for _ in 0..1 + rng.below(4) {
            frame.extend_from_slice(&[0, 0, 0, 1]);
            frame.push(1 + rng.below(23) as u8);
            let most = if rng.below(8) == 0 { 20_000 } else { 200 };
            let length = rng.below(most);
            frame.extend((0..length).map(|_| 1 + (rng.next() % 255) as u8));
        }
        let mut got = None;
        let mut cursor = Cursor::default();
        while let Some(f) = sender.next(&frame, &mut cursor, round).unwrap() {
            assert!(f.payload.len() <= MAX_PAYLOAD);
            receiver.push(
                Rtp {
                    sequence: f.sequence,
                    timestamp: f.timestamp,
                    payload_type: H264_PAYLOAD,
                    marker: f.marker,
                    payload: &f.payload,
                },
                u64::from(round),
                &mut |frame, _, _| {
                    got = Some(frame.to_vec());
                    false
                },
            );
        }
        assert_eq!(got.as_deref(), Some(&frame[..]), "round {round}");

        // Damaged ones end in an error or a finite list of packets.
        rng.mutate(&mut frame);
        let mut cursor = Cursor::default();
        let mut packets = 0;
        while let Ok(Some(f)) = sender.next(&frame, &mut cursor, round) {
            assert!(f.payload.len() <= MAX_PAYLOAD);
            packets += 1;
            assert!(packets <= frame.len() + 1);
        }
        sender.retransmit(rng.next() as u16);
        // The damaged packets took sequence numbers the receiver never saw.
        receiver.reset();
    }
}

#[test]
fn transport_protection() {
    let mut rng = Rng(0x5eed_0004);
    let secret = [7u8; 32];
    let mut sender = PacketCrypto::new(5, Mode::XChaCha, &secret).unwrap();
    let receiver = PacketCrypto::new(6, Mode::XChaCha, &secret).unwrap();
    let header = VideoHeader {
        ssrc: 5,
        sequence: 1,
        timestamp: 2,
        marker: false,
    };
    let (mut media, mut control) = (Vec::new(), Vec::new());
    sender
        .pack_video(header, &[1; 40], None, &mut media)
        .unwrap();
    sender
        .pack_control(&[0x81, 206, 0, 2, 0, 0, 0, 5, 0, 0, 0, 9], &mut control)
        .unwrap();
    let mut clear = Vec::new();
    alloc::reset_largest();
    for _ in 0..100_000 {
        let original = if rng.below(2) == 0 { &media } else { &control };
        let mut data = original.clone();
        match rng.below(3) {
            0 => data = rng.bytes(2000),
            _ => rng.mutate(&mut data),
        }
        let changed = data != *original;
        let opened = receiver.unpack(&data, true, &mut clear).is_some()
            || receiver.unpack(&data, false, &mut clear).is_some()
            || receiver.unpack_control(&data, &mut clear);
        assert!(!(changed && opened), "a changed packet was accepted");
    }
    assert!(alloc::largest() < 16 << 10, "{}", alloc::largest());
}

/// Random JSON of the shapes the gateways send.
fn value(rng: &mut Rng, depth: u32) -> Value {
    match rng.below(if depth > 2 { 6 } else { 8 }) {
        0 => Value::Null,
        1 => json!(rng.below(2) == 0),
        2 => json!(rng.next() as i64),
        3 => json!(rng.below(1000)),
        4 => json!([PUBLISHER, VIEWER, "", "-1", "0", "H264", "opus", "screen"][rng.below(8)]),
        5 => json!(rng.next() as f64 / 3.0),
        6 => Value::Array((0..rng.below(4)).map(|_| value(rng, depth + 1)).collect()),
        _ => object(rng, depth + 1),
    }
}

fn object(rng: &mut Rng, depth: u32) -> Value {
    const KEYS: [&str; 30] = [
        "user_id",
        "user_ids",
        "ssrc",
        "video_ssrc",
        "audio_ssrc",
        "rtx_ssrc",
        "streams",
        "rid",
        "quality",
        "active",
        "any",
        "702",
        "modes",
        "ip",
        "port",
        "mode",
        "secret_key",
        "dave_protocol_version",
        "video_codec",
        "audio_codec",
        "transition_id",
        "epoch",
        "protocol_version",
        "t",
        "speaking",
        "stream_key",
        "rtc_server_id",
        "rtc_channel_id",
        "token",
        "endpoint",
    ];
    let mut map = serde_json::Map::new();
    for _ in 0..rng.below(6) {
        map.insert(KEYS[rng.below(KEYS.len())].into(), value(rng, depth));
    }
    Value::Object(map)
}

#[test]
fn the_main_gateway_events() {
    let mut rng = Rng(0x5eed_0005);
    const KINDS: [&str; 5] = [
        "STREAM_CREATE",
        "STREAM_SERVER_UPDATE",
        "STREAM_UPDATE",
        "STREAM_DELETE",
        "OTHER",
    ];
    for _ in 0..20_000 {
        let mut join = StreamJoin::new(&crate::harness::parent(VIEWER), PUBLISHER.into()).unwrap();
        let mut connects = 0;
        for _ in 0..8 {
            let mut data = object(&mut rng, 0);
            if rng.below(8) != 0 {
                data["stream_key"] = json!(join.key());
            }
            let progress = join.receive(KINDS[rng.below(5)], &data);
            connects += u32::from(matches!(progress, StreamProgress::Connect(_)));
        }
        assert!(connects <= 1);
    }
}

#[test]
fn a_running_stream_survives_anything_the_server_or_peer_sends() {
    let mut rng = Rng(0x5eed_0006);
    for publishing in [true, false] {
        let mut h = Harness::new(Options {
            sound: true,
            ..Options::default()
        });
        h.connect();
        h.offer(640, 360, 1);
        h.run(50);
        let mut video = Vec::new();
        rtcp::nack(&mut video, WATCHING, VIDEO, &[0, 1, 2]);
        alloc::reset_largest();
        for i in 0..20_000u32 {
            let now = h.now;
            let side = if publishing {
                &mut h.publisher
            } else {
                &mut h.viewer
            };
            match rng.below(5) {
                // Noise, and noise that looks like media or a report.
                0 => {
                    let mut data = rng.bytes(2000);
                    if data.len() > 2 && rng.below(2) == 0 {
                        data[0] = if rng.below(2) == 0 { 0x80 } else { 0x90 };
                    }
                    let _ = side.datagram(now, &data);
                }
                // Text the protocol may refuse, but never crash on.
                1 => {
                    let op = [2, 4, 5, 6, 9, 12, 14, 15, 18, 20][rng.below(10)];
                    let _ = side.text(now, op, object(&mut rng, 0));
                }
                // Authenticated reports with damaged contents.
                2 if publishing => {
                    let mut report = video.clone();
                    rng.mutate(&mut report);
                    if report.len() >= 8 {
                        h.report(&report);
                    }
                }
                // Authenticated media with damaged contents.
                2 => {
                    let header = VideoHeader {
                        ssrc: VIDEO + rng.below(2) as u32,
                        sequence: (i + rng.below(16) as u32) as u16,
                        timestamp: i / 4,
                        marker: rng.below(3) == 0,
                    };
                    let mut body = rng.bytes(1400);
                    body.truncate(1400);
                    let mut out = Vec::new();
                    if side
                        .server
                        .pack_video(header, &body, None, &mut out)
                        .is_ok()
                    {
                        side.datagram(now, &out).unwrap();
                    }
                }
                _ => {
                    h.step().unwrap();
                }
            }
        }
        assert!(alloc::largest() <= 2 * MAX_FRAME, "{}", alloc::largest());
    }
}

#[test]
fn damaged_group_messages_are_errors_not_crashes() {
    let mut rng = Rng(0x5eed_0007);
    for round in 0..300 {
        let mut h = Harness::new(Options::default());
        h.negotiate();
        let now = h.now;
        let external = h.server.external();
        let side = if round % 2 == 0 {
            &mut h.publisher
        } else {
            &mut h.viewer
        };
        for _ in 0..20 {
            let op = [25, 27, 29, 30][rng.below(4)];
            let mut body = external.clone();
            if rng.below(2) == 0 {
                body = rng.bytes(400);
            } else {
                rng.mutate(&mut body);
            }
            if side.binary(now, op, &body).is_err() {
                break;
            }
        }
    }
}
