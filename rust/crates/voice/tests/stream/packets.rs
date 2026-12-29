//! H.264 packets and RTCP reports, after `PacketChecks` and `ReportChecks`.

use aaacord_voice::packets::{
    H264_PAYLOAD, Mode, PacketCrypto, RTX_PAYLOAD, VideoHeader, is_control,
};
use aaacord_voice::stream::h264::{
    Cursor, H264Error, MAX_FRAME, MAX_PAYLOAD, Packetizer, Reassembler, Rtp, WINDOW, contains_unit,
};
use aaacord_voice::stream::rtcp::{self, Arrivals, Feedback, Reception};
use aaacord_voice::stream::{PublishOptions, fit};
use std::time::SystemTime;

#[derive(Clone)]
struct Packet {
    sequence: u16,
    timestamp: u32,
    kind: u8,
    marker: bool,
    payload: Vec<u8>,
}

fn packet(sequence: u16, timestamp: u32, payload: &[u8], marker: bool) -> Packet {
    Packet {
        sequence,
        timestamp,
        kind: H264_PAYLOAD,
        marker,
        payload: payload.to_vec(),
    }
}

fn split(sender: &mut Packetizer, frame: &[u8], timestamp: u32) -> Result<Vec<Packet>, H264Error> {
    let mut cursor = Cursor::default();
    let mut out = Vec::new();
    while let Some(f) = sender.next(frame, &mut cursor, timestamp)? {
        out.push(Packet {
            sequence: f.sequence,
            timestamp: f.timestamp,
            kind: H264_PAYLOAD,
            marker: f.marker,
            payload: f.payload.clone(),
        });
    }
    Ok(out)
}

#[derive(Default)]
struct Receiver {
    inner: Reassembler,
    frames: Vec<(Vec<u8>, u32)>,
}

impl Receiver {
    fn push(&mut self, p: &Packet, now: u64) {
        let frames = &mut self.frames;
        self.inner.push(
            Rtp {
                sequence: p.sequence,
                timestamp: p.timestamp,
                payload_type: p.kind,
                marker: p.marker,
                payload: &p.payload,
            },
            now,
            &mut |frame, timestamp, need| {
                frames.push((frame.to_vec(), timestamp));
                need
            },
        );
    }

    fn feedback(&mut self, now: u64) -> Vec<u16> {
        let frames = &mut self.frames;
        self.inner
            .feedback(now, &mut |frame, timestamp, need| {
                frames.push((frame.to_vec(), timestamp));
                need
            })
            .as_slice()
            .to_vec()
    }
}

/// An access unit with NAL units of these sizes, the last an IDR slice.
fn frame(sizes: &[usize]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, &size) in sizes.iter().enumerate() {
        out.extend_from_slice(&[0, 0, 0, 1]);
        out.push(if i + 1 == sizes.len() { 0x65 } else { 0x67 });
        out.extend((1..size).map(|n| 1 + (n % 251) as u8));
    }
    out
}

#[test]
fn frames_of_every_shape_survive_packetizing() {
    let mut sender = Packetizer::new([65_500, 3]);
    let mut receiver = Receiver::default();
    let edges = [
        MAX_PAYLOAD - 1,
        MAX_PAYLOAD,
        MAX_PAYLOAD + 1,
        2 * (MAX_PAYLOAD - 2) + 1,
        2 * (MAX_PAYLOAD - 2) + 2,
    ];
    let mut shapes = vec![vec![1], vec![10, 6, 500], vec![90_000], vec![30, 9000, 30]];
    shapes.extend(edges.iter().map(|&e| vec![e]));
    for (i, sizes) in shapes.iter().enumerate() {
        let original = frame(sizes);
        let packets = split(&mut sender, &original, i as u32 * 3000).unwrap();
        assert!(packets.iter().all(|p| p.payload.len() <= MAX_PAYLOAD));
        assert_eq!(packets.iter().filter(|p| p.marker).count(), 1);
        assert!(packets.last().unwrap().marker);
        for p in &packets {
            receiver.push(p, i as u64);
        }
        assert_eq!(receiver.frames.last().unwrap().0, original, "{sizes:?}");
        assert_eq!(receiver.frames.last().unwrap().1, i as u32 * 3000);
    }
    assert_eq!(receiver.frames.len(), shapes.len());
    assert!(receiver.inner.extended_sequence > 65_536);
}

#[test]
fn aggregation_reordering_and_wraparound() {
    let mut r = Receiver::default();
    r.push(&packet(65_534, 9000, &[24, 0, 2, 7, 5, 0, 1, 8], false), 0);
    r.push(&packet(0, 9000, &[28, 69, 11], true), 1);
    r.push(&packet(65_535, 9000, &[28, 133, 10], false), 2);
    assert_eq!(
        r.frames[0].0,
        [0, 0, 0, 1, 7, 5, 0, 0, 0, 1, 8, 0, 0, 0, 1, 5, 10, 11]
    );
    assert_eq!(r.inner.extended_sequence, 65_536);
    r.inner.need_key = false;
    r.push(&packet(2, 9001, &[28, 65, 0], true), 50);
    r.feedback(700);
    assert!(r.inner.need_key, "an incomplete frame is discarded");
    assert_eq!((r.inner.lost, r.frames.len()), (1, 1));
}

#[test]
fn gaps_time_out_without_blocking_and_jumps_are_counted() {
    let mut r = Receiver::default();
    r.push(&packet(10, 9000, &[5, 1], true), 0);
    r.push(&packet(20, 9000, &[5, 2], true), 1);
    assert_eq!(r.frames.len(), 1, "one frame before the gap");
    assert_eq!(r.feedback(2), (11..20).collect::<Vec<u16>>());
    assert!(r.feedback(50).is_empty(), "asks are spaced");
    assert_eq!(r.feedback(97).len(), 9);
    r.feedback(600);
    assert_eq!(r.frames.len(), 2);
    assert_eq!(r.frames[1].0, [0, 0, 0, 1, 5, 2]);

    let mut r = Receiver::default();
    r.push(&packet(10, 9000, &[5, 1], true), 0);
    r.push(&packet(2000, 9000, &[5, 2], true), 1);
    assert_eq!(r.frames.len(), 2);
    assert_eq!(r.inner.lost, 1989);

    // A jump with packets already held counts only the absent ones.
    let mut r = Receiver::default();
    r.push(&packet(10, 1, &[5, 1], true), 0);
    r.push(&packet(12, 2, &[5, 2], true), 0);
    r.push(&packet(11 + WINDOW as u16, 3, &[5, 3], true), 0);
    assert_eq!(r.inner.lost, WINDOW as u32 - 1);
    assert_eq!(r.frames.len(), 2);

    // At most 64 sequence numbers per request.
    let mut r = Receiver::default();
    r.push(&packet(0, 1, &[5, 1], true), 0);
    r.push(&packet(500, 2, &[5, 2], true), 0);
    assert_eq!(r.feedback(0).len(), 64);
}

#[test]
fn a_repair_completes_the_original_frame_once() {
    let mut sender = Packetizer::new([100, 7]);
    let original = frame(&[5000]);
    let packets = split(&mut sender, &original, 9000).unwrap();
    assert!(packets.len() > 4);
    let mut r = Receiver::default();
    for (i, p) in packets.iter().enumerate() {
        if i != 2 {
            r.push(p, 100);
        }
    }
    assert!(r.frames.is_empty());
    assert_eq!(r.feedback(110), [packets[2].sequence]);
    let (sequence, held) = sender.retransmit(packets[2].sequence).unwrap();
    assert_eq!(sequence, 7);
    let mut payload = held.sequence.to_be_bytes().to_vec();
    payload.extend_from_slice(&held.payload);
    let rtx = Packet {
        sequence,
        timestamp: held.timestamp,
        kind: RTX_PAYLOAD,
        marker: held.marker,
        payload,
    };
    r.push(&rtx, 115);
    assert_eq!(r.frames, [(original, 9000)]);
    r.push(&rtx, 120);
    assert!(r.feedback(130).is_empty());
    assert_eq!((r.frames.len(), r.inner.lost), (1, 0));
    // A repair for something outside the gap is ignored.
    let mut r = Receiver::default();
    r.push(&rtx, 0);
    assert_eq!(r.inner.received, 0);
}

#[test]
fn the_retransmission_cache_is_bounded() {
    let mut sender = Packetizer::new([0, 0]);
    let one = frame(&[20]);
    for i in 0..(WINDOW + 10) {
        split(&mut sender, &one, i as u32).unwrap();
    }
    assert!(sender.retransmit(5).is_none(), "overwritten");
    assert!(sender.retransmit(10).is_some());
    assert!(sender.retransmit(WINDOW as u16 + 9).is_some());
    assert!(sender.retransmit(WINDOW as u16 + 10).is_none(), "not sent");
    sender.clear();
    assert!(sender.retransmit(10).is_none());
}

#[test]
fn malformed_video_is_refused() {
    let mut sender = Packetizer::new([0, 0]);
    for (bad, error) in [
        (&[0, 0, 1, 0x65, 1][..], H264Error::NotAnnexB),
        (&[0, 0, 0, 1], H264Error::NotAnnexB),
        (&[0, 0, 0, 1, 0x00, 1], H264Error::Unit),
        (&[0, 0, 0, 1, 24, 1], H264Error::Unit),
        (&[0, 0, 0, 1, 0, 0, 0, 1, 5], H264Error::Unit),
    ] {
        assert_eq!(split(&mut sender, bad, 0).err(), Some(error), "{bad:?}");
    }
    // Aggregates and fragments that lie about themselves drop the frame.
    for payload in [
        &[24, 0, 9, 5, 1][..],
        &[24, 0, 0, 5],
        &[24, 0, 1, 0, 9],
        &[28, 0xc5, 1],
        &[28, 0x45, 1],
        &[28, 0x80, 1],
        &[29, 1, 1],
        &[0, 1],
    ] {
        let mut r = Receiver::default();
        r.push(&packet(1, 1, payload, true), 0);
        assert!(r.frames.is_empty(), "{payload:?}");
    }
    let mut r = Receiver::default();
    r.push(&packet(1, 1, &vec![5; 4097], true), 0);
    r.push(&packet(1, 1, &[], true), 0);
    assert_eq!(r.inner.received, 0, "size caps");
}

#[test]
fn an_endless_frame_is_cut_off() {
    let mut r = Receiver::default();
    let mut chunk = vec![28, 0x05];
    chunk.resize(4096, 7);
    let mut first = chunk.clone();
    first[1] = 0x85;
    r.push(&packet(0, 1, &first, false), 0);
    let count = MAX_FRAME / 4094 + 4;
    for i in 1..count {
        r.push(&packet(i as u16, 1, &chunk, false), 0);
    }
    let mut last = chunk.clone();
    last[1] = 0x45;
    r.push(&packet(count as u16, 1, &last, true), 0);
    assert!(r.frames.is_empty() && r.inner.need_key);
    r.push(&packet(count as u16 + 1, 2, &[5, 1], true), 0);
    assert_eq!(r.frames.len(), 1, "the next frame is fine");
}

#[test]
fn start_codes_of_both_lengths_are_found() {
    assert!(contains_unit(&[0, 0, 1, 0x65], 5));
    assert!(contains_unit(&[0, 0, 0, 1, 0x67, 9, 0, 0, 1, 0x65], 5));
    assert!(!contains_unit(&[0, 0, 0, 1, 0x67, 9], 5));
    assert!(!contains_unit(&[0, 0, 1], 5));
}

#[test]
fn go_live_choices_and_sizes() {
    let rates = [
        (360, 700_000),
        (480, 1_400_000),
        (540, 1_400_000),
        (720, 2_500_000),
        (1080, 5_000_000),
        (1440, 9_000_000),
    ];
    for (height, bitrate) in rates {
        for fps in PublishOptions::RATES {
            let options = PublishOptions::live(height, fps);
            let scaled = if fps == 60 { bitrate * 3 / 2 } else { bitrate };
            assert_eq!(
                (options.height(), options.fps(), options.bitrate()),
                (height, fps, scaled)
            );
        }
    }
    assert_eq!(PublishOptions::live(999, 99), PublishOptions::live(720, 30));
    for ((w, h, cap), expected) in [
        ((3840, 2160, 480), (852, 480)),
        ((721, 1033, 540), (376, 540)),
        ((1080, 1920, 720), (404, 720)),
        ((1080, 1920, 1440), (810, 1440)),
        ((320, 200, 1440), (320, 200)),
        ((5120, 1440, 720), (1280, 360)),
        ((5120, 1440, 1440), (2560, 720)),
        ((1080, 1080, 720), (720, 720)),
        ((20, 20, 720), (34, 34)),
        ((200, 20, 720), (200, 34)),
        ((1920, 1080, 1440), (1920, 1080)),
    ] {
        assert_eq!(fit(w, h, cap), expected, "{w}x{h} at {cap}");
    }
}

#[test]
fn compound_feedback_and_fir() {
    let missing = [65_533, 65_535, 0, 2, 21, 30];
    let (mut pli, mut nack) = (Vec::new(), Vec::new());
    rtcp::picture_loss(&mut pli, 25, 12);
    rtcp::nack(&mut nack, 25, 12, &missing);
    let compound = [pli, nack].concat();
    let found = Feedback::parse(&compound, 12);
    assert!(found.key_frame);
    assert_eq!(found.missing(), missing);
    assert!(!Feedback::parse(&compound, 33).key_frame);
    assert!(Feedback::parse(&compound, 33).missing().is_empty());

    let fir = [
        0x84, 206, 0, 4, 0, 0, 0, 25, 0, 0, 0, 0, 0, 0, 0, 12, 7, 0, 0, 0,
    ];
    let short = [0x84, 206, 0, 3, 0, 0, 0, 25, 0, 0, 0, 12, 7, 0, 0, 0];
    for report in [&fir[..], &short] {
        assert!(Feedback::parse(report, 12).key_frame);
        assert!(!Feedback::parse(report, 33).key_frame);
    }

    // More requests than the bound are cut.
    let many: Vec<u16> = (0..64).map(|i| i * 20).collect();
    let mut report = Vec::new();
    rtcp::nack(&mut report, 1, 2, &many);
    assert_eq!(Feedback::parse(&report, 2).missing(), many);
    let dense: Vec<u16> = (0..64).collect();
    rtcp::nack(&mut report, 1, 2, &dense);
    assert_eq!(report.len(), 12 + 16);
    assert_eq!(
        Feedback::parse(&[&report[..], &report].concat(), 2)
            .missing()
            .len(),
        64
    );
}

#[test]
fn sender_receiver_transport_and_remb_reports() {
    let mut stats = Arrivals::new();
    stats.record(65_535, 4000);
    stats.record(1, 4010);
    stats.record(2, 9000);
    let mut timing = Vec::new();
    assert!(stats.take(25, 12, &mut timing));
    assert_eq!(timing.len() % 4, 0);
    assert_eq!(Feedback::parse(&timing, 12).loss, Some(64));
    assert!(!stats.take(25, 12, &mut timing));
    // A jump past the span starts over.
    stats.record(10, 1);
    stats.record(10_000, 2);
    assert!(stats.take(25, 12, &mut timing));
    assert_eq!(Feedback::parse(&timing, 12).loss, Some(0));

    let mut sr = Vec::new();
    rtcp::sender_report(&mut sr, 12, 90, 8, 700, SystemTime::now());
    let stamp = Feedback::parse(&sr, 12).last_sender.unwrap();
    assert_eq!(stamp, u32::from_be_bytes(sr[10..14].try_into().unwrap()));
    assert_eq!(Feedback::parse(&sr, 13).last_sender, None);
    let mut rr = Vec::new();
    rtcp::receiver_report(
        &mut rr,
        25,
        12,
        Reception {
            fraction: 10,
            lost: u32::MAX,
            last_sender: stamp,
            since_sender_ms: 250,
            ..Reception::default()
        },
    );
    assert_eq!(Feedback::parse(&rr, 12).loss, Some(10));
    assert_eq!(rr[13..16], [0x7f, 0xff, 0xff]);
    assert_eq!(rr[28..32], 16_384u32.to_be_bytes());

    // 1,000,000 bit/s as mantissa 250,000 and exponent 2.
    let mut remb = vec![0x8f, 206, 0, 5, 0, 0, 0, 25, 0, 0, 0, 0];
    remb.extend_from_slice(b"REMB");
    remb.extend_from_slice(&[1, (2 << 2) | (250_000 >> 16) as u8]);
    remb.extend_from_slice(&(250_000u32 as u16).to_be_bytes());
    remb.extend_from_slice(&12u32.to_be_bytes());
    assert_eq!(Feedback::parse(&remb, 12).max_bitrate, Some(1_000_000));
}

#[test]
fn video_packets_are_framed_and_authenticated() {
    let secret = [9u8; 32];
    for mode in [Mode::Aes, Mode::XChaCha] {
        let mut sender = PacketCrypto::new(21, mode, &secret).unwrap();
        let receiver = PacketCrypto::new(30, mode, &secret).unwrap();
        let header = VideoHeader {
            ssrc: 21,
            sequence: 900,
            timestamp: 9000,
            marker: true,
        };
        let payload = vec![5u8; MAX_PAYLOAD];
        let (mut wire, mut clear) = (Vec::new(), Vec::new());
        for repair in [None, Some((22, 4))] {
            sender
                .pack_video(header, &payload, repair, &mut wire)
                .unwrap();
            assert!(wire.len() <= 1200);
            assert!(!is_control(&wire));
            assert!(receiver.unpack(&wire, false, &mut clear).is_none());
            let got = receiver.unpack(&wire, true, &mut clear).unwrap();
            assert!(got.transport_sequence.is_some() && got.marker);
            let body = &clear[got.payload.clone()];
            match repair {
                None => assert_eq!(
                    (got.ssrc, got.sequence, got.payload_type, body),
                    (21, 900, H264_PAYLOAD, &payload[..])
                ),
                Some(_) => {
                    assert_eq!(
                        (got.ssrc, got.sequence, got.payload_type),
                        (22, 4, RTX_PAYLOAD)
                    );
                    assert_eq!(body[..2], 900u16.to_be_bytes());
                    assert_eq!(body[2..], payload);
                }
            }
            wire[2] ^= 1;
            assert!(receiver.unpack(&wire, true, &mut clear).is_none());
        }
        assert!(sender.pack_video(header, &[], None, &mut wire).is_err());
        let huge = vec![0; 1401];
        assert!(sender.pack_video(header, &huge, None, &mut wire).is_err());
    }
}
