//! Framing, transport encryption, Opus, the jitter buffer and mixer, voice memos.

use crate::support::{Pair, random, tone};
use aaacord_voice::codec::{Decoder, Encoder, Mixer, OpusPacket, SAMPLES, SILENCE, STEREO, level};
use aaacord_voice::dave::MediaKind;
use aaacord_voice::devices::fake::FakeDevices;
use aaacord_voice::memo::{MAX_SECONDS, Memo, MemoError, MemoRecorder};
use aaacord_voice::packets::{
    self, Mode, PacketCrypto, PacketError, SsrcTable, discovery_request, parse_discovery,
};
use aaacord_voice::processing::Framer;

fn frames(count: usize) -> Vec<Vec<i16>> {
    let mut framer = Framer::default();
    let mut frames = Vec::new();
    framer.push(&tone(count, 440.0), 100, |f| frames.push(f.to_vec()));
    frames
}

#[test]
fn frames_are_20ms_stereo() {
    let pcm = tone(24, 440.0);
    let mut framer = Framer::default();
    let mut frames = Vec::new();
    framer.push(&pcm[..177], 100, |f| frames.push(f.to_vec()));
    assert!(frames.is_empty(), "no partial audio");
    framer.push(&pcm[177..], 100, |f| frames.push(f.to_vec()));
    assert_eq!(frames.len(), 24);
    assert_eq!(frames[3].len(), STEREO);
    assert_eq!(frames[3][16], frames[3][17]);
    assert!((36..=37).contains(&level(&frames[0])), "mic meter");

    let mut loud = Vec::new();
    framer.push(&[20_000; SAMPLES], 200, |f| loud.push(f[0]));
    assert_eq!(loud, [32_767], "gain clips instead of wrapping");
    framer.push(&[1; 100], 100, |_| panic!("partial"));
    framer.reset();
    framer.push(&[0; SAMPLES], 100, |f| assert!(f.iter().all(|&s| s == 0)));
}

#[test]
fn discovery_is_bound_to_our_source() {
    let mut reply = discovery_request(701);
    assert_eq!((reply.len(), reply[1], reply[3]), (74, 1, 70));
    reply[1] = 2;
    reply[8..17].copy_from_slice(b"192.0.2.1");
    reply[72..].copy_from_slice(&12_345u16.to_be_bytes());
    assert_eq!(
        parse_discovery(701, &reply).unwrap(),
        "192.0.2.1:12345".parse().unwrap()
    );
    assert_eq!(parse_discovery(702, &reply), Err(PacketError::Discovery));
    reply[72..].fill(0);
    assert_eq!(parse_discovery(701, &reply), Err(PacketError::Discovery));
}

#[test]
fn transport_modes_prefer_aes() {
    assert_eq!(Mode::choose([packets::XCHACHA]), Ok(Mode::XChaCha));
    assert_eq!(
        Mode::choose([packets::XCHACHA, packets::AES]),
        Ok(Mode::Aes)
    );
    assert_eq!(
        Mode::choose(["xsalsa20_poly1305"]),
        Err(PacketError::NoMode)
    );
    assert_eq!(Mode::parse("none"), Err(PacketError::UnknownMode));
    assert!(matches!(
        PacketCrypto::new(1, Mode::Aes, &[0; 16]),
        Err(PacketError::Key)
    ));
}

#[test]
fn audio_crosses_opus_dave_rtp_and_playout() {
    let input = frames(24);
    for mode in [Mode::XChaCha, Mode::Aes] {
        let mut pair = Pair::ready();
        let mut encoder = Encoder::new(2, 64_000).unwrap();
        let mut mixer = Mixer::new();
        let key = random::<32>();
        let mut sender = PacketCrypto::new(701, mode, &key).unwrap();
        let receiver = PacketCrypto::new(702, mode, &key).unwrap();
        let (mut sealed, mut wire, mut clear, mut opened) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        let mut played = vec![0i16; STEREO];
        let mut sound = Vec::new();
        let mut previous: Option<(u16, u32)> = None;
        for (index, chunk) in input.iter().enumerate() {
            let now = 1_000 + index as u64 * 20;
            let mut opus = OpusPacket::default();
            opus.encode(&mut encoder, chunk).unwrap();
            assert!(
                pair.host
                    .encrypt(MediaKind::Audio, opus.as_slice(), &mut sealed)
                    .unwrap()
            );
            sender.pack_audio(&sealed, &mut wire).unwrap();
            let packet = receiver.unpack(&wire, false, &mut clear).unwrap();
            assert_eq!(packet.ssrc, 701);
            if let Some((sequence, timestamp)) = previous {
                assert_eq!(packet.sequence, sequence.wrapping_add(1));
                assert_eq!(packet.timestamp.wrapping_sub(timestamp), 960);
            }
            previous = Some((packet.sequence, packet.timestamp));
            assert!(pair.peer.decrypt(
                "101",
                MediaKind::Audio,
                &clear[packet.payload],
                &mut opened
            ));
            assert_eq!(opened, opus.as_slice());
            mixer.push("101", packet.sequence, &opened, now);
            mixer.read(&mut played, now);
            sound.extend_from_slice(&played);
            for byte in [6, wire.len() - 1, 20] {
                wire[byte] ^= 1;
                assert!(receiver.unpack(&wire, false, &mut clear).is_none());
                wire[byte] ^= 1;
            }
        }
        assert!((21..65).contains(&level(&sound)), "decoded tone");
        assert_eq!(level(&sound[..STEREO * 2]), 0, "buffer lead");
        mixer.pause(true);
        mixer.read(&mut played, 2_000);
        assert!(played.iter().all(|&s| s == 0), "deafen drains audio");
        assert!(receiver.unpack(&[1, 2], false, &mut clear).is_none());
    }
}

#[test]
fn video_headers_and_control_packets_use_the_same_counter() {
    let key = random::<32>();
    let mut sender = PacketCrypto::new(1, Mode::Aes, &key).unwrap();
    let receiver = PacketCrypto::new(2, Mode::Aes, &key).unwrap();
    let (mut wire, mut clear) = (Vec::new(), Vec::new());

    // RTP with a one-byte header extension carrying a transport-wide sequence.
    let mut header = [0u8; 16];
    header[0] = 0x90;
    header[1] = 0x80 | packets::H264_PAYLOAD;
    header[3] = 9;
    header[11] = 5;
    header[12..].copy_from_slice(&[0xBE, 0xDE, 0, 1]);
    let extension = [0x51, 0x01, 0x02, 0];
    sender
        .seal(&header, &[&extension, b"nal ", b"units"], &mut wire)
        .unwrap();
    assert!(receiver.unpack(&wire, false, &mut clear).is_none());
    let packet = receiver.unpack(&wire, true, &mut clear).unwrap();
    assert!(packet.marker);
    assert_eq!(packet.transport_sequence, Some(0x0102));
    assert_eq!(&clear[packet.payload], b"nal units");
    let first = u32::from_be_bytes(wire[wire.len() - 4..].try_into().unwrap());

    let report = [0x80, 201, 0, 1, 0, 0, 0, 1, 7, 7, 7, 7, 7, 7, 7, 7];
    sender.pack_control(&report, &mut wire).unwrap();
    assert!(packets::is_control(&wire));
    assert!(receiver.unpack_control(&wire, &mut clear));
    assert_eq!(clear, report);
    let second = u32::from_be_bytes(wire[wire.len() - 4..].try_into().unwrap());
    assert_eq!(second, first + 1, "nonces never repeat");
    assert!(!packets::is_control(&[0; 8]), "keepalives are not media");
}

#[test]
fn source_table_is_bounded() {
    let mut table = SsrcTable::default();
    for ssrc in 0..2_000 {
        table.set(ssrc, "102");
    }
    assert!(table.get(0).is_some());
    assert!(table.get(SsrcTable::LIMIT as u32).is_none());
    table.remove_user("102");
    assert!(table.get(0).is_none());
}

fn encoded(count: usize) -> Vec<OpusPacket> {
    let mut encoder = Encoder::new(2, 64_000).unwrap();
    frames(count)
        .iter()
        .map(|frame| {
            let mut packet = OpusPacket::default();
            packet.encode(&mut encoder, frame).unwrap();
            packet
        })
        .collect()
}

/// Levels of each 20 ms read after pushing the given sequence numbers in order.
fn playout(order: &[u16]) -> Vec<u32> {
    let packets = encoded(20);
    let mut mixer = Mixer::new();
    let mut out = vec![0i16; STEREO];
    let mut levels = Vec::new();
    for (step, &sequence) in order.iter().enumerate() {
        let now = 1_000 + step as u64 * 20;
        mixer.push(
            "102",
            sequence,
            packets[usize::from(sequence)].as_slice(),
            now,
        );
        mixer.read(&mut out, now);
        levels.push(level(&out));
    }
    levels
}

#[test]
fn jitter_buffer_reorders_conceals_and_drops_late_audio() {
    let reordered = playout(&[0, 1, 3, 2, 4, 5, 6]);
    assert!(reordered[3..].iter().all(|&l| l > 20), "{reordered:?}");
    let lossy = playout(&[0, 1, 2, 4, 5, 6, 7]);
    assert!(lossy[3..].iter().all(|&l| l > 0), "{lossy:?}");
    let duplicated = playout(&[0, 1, 1, 2, 2, 3, 4]);
    assert!(duplicated[4..].iter().all(|&l| l > 20), "{duplicated:?}");
    let wrapped = {
        let packets = encoded(8);
        let mut mixer = Mixer::new();
        let mut out = vec![0i16; STEREO];
        let mut levels = Vec::new();
        for (i, packet) in packets.iter().enumerate() {
            let now = 1_000 + i as u64 * 20;
            mixer.push(
                "102",
                65_533u16.wrapping_add(i as u16),
                packet.as_slice(),
                now,
            );
            mixer.read(&mut out, now);
            levels.push(level(&out));
        }
        levels
    };
    assert!(wrapped[3..].iter().all(|&l| l > 20), "{wrapped:?}");
}

#[test]
fn mixer_gains_limit_and_forget() {
    let packets = encoded(12);
    let run = |speakers: &[&str], user_volume: i32, master: i32| {
        let mut mixer = Mixer::new();
        mixer.set_output_volume(master);
        for user in speakers {
            mixer.set_volume(user, user_volume);
        }
        let mut out = vec![0i16; STEREO];
        let mut peak = 0;
        let mut energy = 0i64;
        for (i, packet) in packets.iter().enumerate() {
            let now = 1_000 + i as u64 * 20;
            for user in speakers {
                mixer.push(user, i as u16, packet.as_slice(), now);
            }
            mixer.read(&mut out, now);
            if i > 5 {
                peak = peak.max(out.iter().map(|s| s.unsigned_abs()).max().unwrap());
                energy += out.iter().map(|&s| i64::from(s).abs()).sum::<i64>();
            }
        }
        (peak, energy, mixer)
    };
    let (normal, energy, mixer) = run(&["102"], 100, 100);
    assert!(mixer.level_for("102") > 20 && mixer.output_level() > 20);
    assert_eq!(mixer.speakers(), 1);
    let (half, half_energy, _) = run(&["102"], 50, 100);
    assert!(half < normal * 3 / 5 && half_energy < energy * 3 / 5);
    let (silent, ..) = run(&["102"], 0, 100);
    assert_eq!(silent, 0);
    let (master, ..) = run(&["102"], 100, 0);
    assert_eq!(master, 0);
    // Six in-phase voices at full gain would overflow; the limiter holds them.
    let max = aaacord_types::MAX_VOLUME;
    let (limited, limited_energy, mixer) = run(&["1", "2", "3", "4", "5", "6"], max, max);
    assert!(limited >= 30_000, "{limited}");
    assert!(limited_energy > energy);
    assert_eq!(mixer.speakers(), 6);

    let (_, _, mut mixer) = run(&["102"], 100, 100);
    let mut out = vec![0i16; STEREO];
    mixer.read(&mut out, 60_000);
    assert_eq!(mixer.speakers(), 0, "idle speakers are forgotten");
    mixer.push("102", 0, &SILENCE, 60_000);
    mixer.remove("102");
    assert_eq!(mixer.speakers(), 0);
    for user in 0..100 {
        mixer.push(&user.to_string(), 0, &SILENCE, 60_000);
    }
    assert_eq!(mixer.speakers(), 32, "bounded");
}

#[test]
fn codec_round_trip_and_loss() {
    let mut encoder = Encoder::new(2, 64_000).unwrap();
    encoder.set_bitrate(32_000).unwrap();
    assert_eq!(encoder.bitrate(), 32_000);
    let mut decoder = Decoder::new().unwrap();
    let mut out = vec![0i16; STEREO * 6];
    for frame in frames(10) {
        let mut packet = OpusPacket::default();
        packet.encode(&mut encoder, &frame).unwrap();
        assert!(!packet.is_empty());
        let samples = decoder
            .decode(Some(packet.as_slice()), &mut out, SAMPLES)
            .unwrap();
        assert_eq!(samples, SAMPLES);
    }
    assert_eq!(decoder.decode(None, &mut out, SAMPLES).unwrap(), SAMPLES);
    assert!(level(&out[..STEREO]) > 0, "concealment continues the tone");
    assert!(decoder.decode(Some(&[0xff; 4]), &mut out, SAMPLES).is_err());
}

#[test]
fn memo_round_trip_keeps_length_and_waveform() {
    let samples = tone(50, 440.0);
    let memo = Memo::encode(&samples).unwrap();
    assert!(memo.bytes.starts_with(b"OggS"));
    assert_eq!(memo.seconds, 1.0);
    assert_eq!(memo.waveform.len(), 10);
    assert!(memo.waveform.iter().all(|&v| (90..=94).contains(&v)));
    let decoded = Memo::decode(&memo.bytes).unwrap();
    assert_eq!(decoded.len(), samples.len() * 2);
    assert!((20..50).contains(&level(&decoded)));

    // An odd length must survive the frame padding exactly.
    let odd = Memo::encode(&samples[..12_345]).unwrap();
    assert_eq!(Memo::decode(&odd.bytes).unwrap().len(), 12_345 * 2);
    let long = Memo::encode(&tone(MAX_SECONDS * 50, 440.0)).unwrap();
    assert_eq!(long.waveform.len(), 256);
    assert_eq!(
        Memo::decode(&long.bytes).unwrap().len(),
        MAX_SECONDS * 48_000 * 2
    );
}

#[test]
fn memo_rejects_bad_input() {
    assert_eq!(Memo::encode(&[0; 9_599]), Err(MemoError::Length));
    assert_eq!(
        Memo::encode(&vec![0; MAX_SECONDS * 48_000 + 1]),
        Err(MemoError::Length)
    );
    assert_eq!(Memo::decode(&[0; 100]), Err(MemoError::Format));
    let memo = Memo::encode(&tone(20, 440.0)).unwrap();
    assert_eq!(Memo::decode(&memo.bytes[..40]), Err(MemoError::Format));
    assert!(Memo::decode(&memo.bytes[..memo.bytes.len() / 2]).is_err());
    let mut garbage = memo.bytes.clone();
    garbage.truncate(60);
    garbage.resize(200, 7);
    assert!(Memo::decode(&garbage).is_err());
}

#[test]
fn recorder_stops_at_the_limit_and_on_device_loss() {
    let devices = FakeDevices::new();
    let mut recorder = MemoRecorder::default();
    recorder.start(&devices, "fake-mic").unwrap();
    assert!(recorder.start(&devices, "fake-mic").is_err());
    devices.speak(&tone(50, 440.0));
    assert!((36..=37).contains(&recorder.level()));
    assert_eq!(recorder.seconds(), 1.0);
    assert!(!recorder.ended());
    for _ in 0..100 {
        devices.speak(&tone(50, 440.0));
    }
    assert!(recorder.ended());
    assert_eq!(recorder.stop().len(), MAX_SECONDS * 48_000);
    assert_eq!(devices.mic(), None);

    let mut recorder = MemoRecorder::default();
    recorder.start(&devices, "").unwrap();
    devices.disconnect();
    assert!(recorder.ended());
}
