use super::*;
#[cfg(windows)]
use crate::com::LIVE;
use crate::h264::{contains_unit, unit_types};
use crate::testing::{Random, assert_bars, pattern, psnr};
use aaacord_types::media::{AccessUnit, Picture, VideoCodecs, VideoEncoder};

fn settings(width: u32, height: u32, fps: u32, bitrate: u32) -> EncoderSettings {
    EncoderSettings {
        width,
        height,
        fps,
        bitrate,
    }
}

#[cfg(windows)]
type Codecs = MediaFoundationCodecs;
#[cfg(target_os = "linux")]
type Codecs = GStreamerCodecs;

#[cfg(windows)]
fn software() -> Codecs {
    MediaFoundationCodecs::default()
}

#[cfg(target_os = "linux")]
fn software() -> Codecs {
    crate::testing::require_codecs();
    GStreamerCodecs
}

fn encode(encoder: &mut Box<dyn VideoEncoder>, picture: &Picture, key: bool) -> AccessUnit {
    let mut unit = AccessUnit::default();
    assert!(
        encoder.encode(picture, key, &mut unit).unwrap(),
        "one unit per picture without queueing"
    );
    unit
}

fn round_trip(codecs: Codecs, width: u32, height: u32) {
    let mut encoder = codecs
        .encoder(settings(width, height, 30, 6_000_000))
        .unwrap();
    let mut decoder = codecs.decoder().unwrap();
    let (w, h) = encoded_size(width, height).unwrap();
    for number in 0..6 {
        let source = pattern(width, height, number);
        let unit = encode(&mut encoder, &source, number == 3);
        assert_eq!(unit.key, contains_unit(&unit.data, 5));
        if let Some(sps) = crate::h264::units(&unit.data).find(|u| u[0] & 31 == 7) {
            let sps = crate::h264::parse_sps(sps).unwrap();
            // The stream names the matrix it was converted with.
            assert_eq!(sps.matrix == Some(1), height >= 720, "{:?}", sps.matrix);
            assert!(sps.matrix.is_some() && !sps.full_range);
        }
        if number == 0 || number == 3 {
            assert!(unit.key, "frame {number} should be an IDR");
            let types: Vec<u8> = unit_types(&unit.data).collect();
            let idr = types.iter().position(|&t| t == 5).unwrap();
            for parameter in [7, 8] {
                assert!(
                    types[..idr].contains(&parameter),
                    "SPS and PPS before the IDR: {types:?}"
                );
            }
        } else {
            assert!(!unit.key, "frame {number} should be a delta");
        }
        let decoded = decoder.decode(&unit).unwrap().expect("no decoder queueing");
        assert_eq!((decoded.width, decoded.height), (w, h));
        let reference = if (w, h) == (width, height) {
            source
        } else {
            crate::pixels::picture_with(w, h, |out| {
                for (y, row) in out.chunks_exact_mut(w as usize * 4).enumerate() {
                    let at = y * width as usize * 4;
                    row.copy_from_slice(&source.bgra()[at..at + w as usize * 4]);
                }
            })
            .unwrap()
        };
        let quality = psnr(&reference, &decoded);
        assert!(
            quality > 30.0,
            "{width}x{height} frame {number}: {quality} dB"
        );
        assert_bars(&decoded, 6);
        assert_eq!(decoded.bgra()[3], 255);
    }
}

#[test]
fn round_trips_keep_the_picture_and_its_colours() {
    // Standard definition uses BT.601, high definition BT.709; 1080 is cropped from 1088.
    for (width, height) in [(320, 180), (640, 360), (1280, 720), (1920, 1080)] {
        round_trip(software(), width, height);
    }
}

#[test]
fn odd_and_unusual_sizes() {
    for (width, height) in [(377, 541), (321, 181), (34, 34), (404, 720)] {
        let mut encoder = software()
            .encoder(settings(width, height, 30, 2_000_000))
            .unwrap();
        let mut decoder = software().decoder().unwrap();
        let unit = encode(&mut encoder, &pattern(width, height, 0), true);
        let decoded = decoder.decode(&unit).unwrap().unwrap();
        assert_eq!(
            (decoded.width, decoded.height),
            encoded_size(width, height).unwrap()
        );
    }
    round_trip(software(), 641, 361);
}

#[test]
fn hard_limits_come_before_any_allocation() {
    assert_eq!(encoded_size(721, 1033), Some((720, 1032)));
    assert_eq!(encoded_size(4096, 2304), Some((4096, 2304)));
    for (w, h) in [
        (0, 0),
        (33, 34),
        (4098, 34),
        (4096, 2306),
        (u32::MAX, u32::MAX),
    ] {
        assert_eq!(encoded_size(w, h), None, "{w}x{h}");
        assert!(software().encoder(settings(w, h, 30, 2_000_000)).is_err());
    }
    for bad in [
        settings(640, 360, 0, 2_000_000),
        settings(640, 360, 121, 2_000_000),
        settings(640, 360, 30, 63_999),
        settings(640, 360, 30, 20_000_001),
    ] {
        assert!(software().encoder(bad).is_err(), "{bad:?}");
    }
    let mut encoder = software()
        .encoder(settings(640, 360, 30, 2_000_000))
        .unwrap();
    let mut unit = AccessUnit::default();
    for (w, h) in [(638, 360), (642, 360), (640, 358), (1280, 720)] {
        assert!(encoder.encode(&pattern(w, h, 0), false, &mut unit).is_err());
    }
}

#[test]
fn bitrate_changes_take_effect_mid_stream() {
    let mut random = Random::new(0xb17);
    let noise: Vec<Picture> = (0..40)
        .map(|_| {
            // Blocky noise: hard to compress, but not so hard that every rate saturates.
            let blocks: Vec<u8> = (0..80 * 45).map(|_| random.byte()).collect();
            crate::pixels::picture_with(640, 360, |out| {
                for (i, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let v = blocks[(i / 640 / 8) * 80 + (i % 640) / 8];
                    pixel.copy_from_slice(&[v, v, v, 255]);
                }
            })
            .unwrap()
        })
        .collect();
    let mut encoder = software()
        .encoder(settings(640, 360, 30, 6_000_000))
        .unwrap();
    let high: usize = noise
        .iter()
        .map(|p| encode(&mut encoder, p, false).data.len())
        .sum();
    encoder.set_bitrate(500_000).unwrap();
    // Let rate control settle before measuring.
    for picture in &noise {
        encode(&mut encoder, picture, false);
    }
    let low: usize = noise
        .iter()
        .map(|p| encode(&mut encoder, p, false).data.len())
        .sum();
    assert!(low * 2 < high, "{high} bytes then {low}");
    // Out-of-range requests are clamped, as the C# encoder does.
    encoder.set_bitrate(0).unwrap();
    encoder.set_bitrate(u32::MAX).unwrap();
}

#[test]
fn the_decoder_follows_a_resolution_change() {
    let mut decoder = software().decoder().unwrap();
    for (width, height) in [(320, 180), (640, 360), (1280, 720), (376, 540), (320, 180)] {
        let mut encoder = software()
            .encoder(settings(width, height, 30, 4_000_000))
            .unwrap();
        for number in 0..3 {
            let unit = encode(&mut encoder, &pattern(width, height, number), false);
            let decoded = decoder.decode(&unit).unwrap().unwrap();
            assert_eq!((decoded.width, decoded.height), (width, height));
            assert_bars(&decoded, 6);
        }
    }
}

fn stream(frames: u32) -> Vec<AccessUnit> {
    let mut encoder = software()
        .encoder(settings(320, 180, 30, 1_000_000))
        .unwrap();
    (0..frames)
        .map(|n| encode(&mut encoder, &pattern(320, 180, n), n == 8))
        .collect()
}

#[test]
fn the_decoder_resynchronises_at_the_next_keyframe() {
    let units = stream(12);
    let mut decoder = software().decoder().unwrap();
    // Joining mid-stream shows nothing until parameter sets arrive.
    for unit in &units[1..8] {
        assert!(decoder.decode(unit).unwrap().is_none());
    }
    assert!(decoder.decode(&units[8]).unwrap().is_some());
    assert!(decoder.decode(&units[9]).unwrap().is_some());
    assert!(
        decoder
            .decode(&AccessUnit {
                data: vec![9; 100],
                key: false
            })
            .is_err()
    );
    assert!(
        decoder.decode(&units[10]).unwrap().is_none(),
        "waits for a key"
    );
    assert!(decoder.decode(&units[0]).unwrap().is_some());
    assert!(decoder.decode(&units[1]).unwrap().is_some());
}

#[test]
fn oversized_parameter_sets_are_refused_before_decoding() {
    let mut decoder = software().decoder().unwrap();
    for mbs in [(512, 512), (100_000, 100_000)] {
        let data = [
            &[0, 0, 0, 1][..],
            &crate::h264::tests::sps(mbs, (0, 0)),
            &[0, 0, 0, 1, 0x65, 0x88, 0x84, 0],
        ]
        .concat();
        assert!(decoder.decode(&AccessUnit { data, key: true }).is_err());
    }
    let huge = AccessUnit {
        data: vec![0; 9 * 1024 * 1024],
        key: true,
    };
    assert!(decoder.decode(&huge).is_err());
    assert!(decoder.decode(&AccessUnit::default()).is_err());
    // Still usable afterwards.
    assert!(decoder.decode(&stream(1)[0]).unwrap().is_some());
}

#[test]
fn damaged_units_never_panic_or_grow_without_bound() {
    if !crate::testing::alone("codec::tests::damaged_units_never_panic_or_grow_without_bound") {
        return;
    }
    let units = stream(10);
    let mut random = Random::new(0xdead_beef);
    let mut decoder = software().decoder().unwrap();
    let before = crate::testing::private_bytes();
    let mut pictures = 0;
    for round in 0..600 {
        let mut unit = units[random.below(units.len())].clone();
        match round % 6 {
            0 => {
                for _ in 0..1 + random.below(16) {
                    let at = random.below(unit.data.len());
                    unit.data[at] ^= 1 << random.below(8);
                }
            }
            1 => unit.data.truncate(1 + random.below(unit.data.len())),
            2 => {
                let at = random.below(unit.data.len());
                let extra: Vec<u8> = (0..random.below(2000)).map(|_| random.byte()).collect();
                unit.data.splice(at..at, extra);
            }
            3 => {
                unit.data = (0..random.below(4000)).map(|_| random.byte()).collect();
                unit.data.splice(0..0, [0, 0, 0, 1]);
            }
            4 => {
                // Damage the parameter sets of a keyframe.
                unit = units[0].clone();
                for _ in 0..1 + random.below(4) {
                    let at = 4 + random.below(24);
                    unit.data[at] = random.byte();
                }
            }
            _ => {}
        }
        if let Ok(Some(picture)) = decoder.decode(&unit) {
            assert!(picture.width <= 4096 && picture.height <= 4096);
            pictures += 1;
        }
    }
    assert!(pictures > 0, "intact units still decode");
    let grown = crate::testing::private_bytes().saturating_sub(before);
    assert!(grown < 300 * 1024 * 1024, "grew {grown} bytes");
    assert!(decoder.decode(&units[0]).unwrap().is_some());
}

#[cfg(windows)]
#[test]
fn startup_is_balanced_per_thread() {
    std::thread::spawn(|| {
        let encoder = software()
            .encoder(settings(320, 180, 30, 1_000_000))
            .unwrap();
        let decoder = software().decoder().unwrap();
        assert_eq!(LIVE.with(std::cell::Cell::get), (2, 2));
        drop(encoder);
        drop(decoder);
        assert_eq!(LIVE.with(std::cell::Cell::get), (0, 0));
        assert!(software().encoder(settings(1, 1, 30, 1_000_000)).is_err());
        assert_eq!(LIVE.with(std::cell::Cell::get), (0, 0));
    })
    .join()
    .unwrap();
}

#[test]
fn unused_codecs_drop_cleanly_and_repeatedly() {
    for _ in 0..8 {
        drop(
            software()
                .encoder(settings(640, 360, 30, 1_000_000))
                .unwrap(),
        );
        drop(software().decoder().unwrap());
    }
}

/// A hardware encoder is optional. When Windows lists one it must meet the same contract.
#[cfg(windows)]
#[test]
fn hardware_encoder_meets_the_same_contract_when_present() {
    let hardware = MediaFoundationCodecs {
        preference: EncoderPreference::Hardware,
    };
    let auto = MediaFoundationCodecs {
        preference: EncoderPreference::Auto,
    };
    // Auto always produces a working encoder.
    let mut encoder = auto.encoder(settings(640, 360, 30, 4_000_000)).unwrap();
    let unit = encode(&mut encoder, &pattern(640, 360, 0), true);
    assert!(
        software()
            .decoder()
            .unwrap()
            .decode(&unit)
            .unwrap()
            .is_some()
    );
    match hardware.encoder(settings(640, 360, 30, 4_000_000)) {
        Ok(_) => {
            assert!(hardware_encoder_present());
            round_trip(hardware, 640, 360);
            round_trip(hardware, 1280, 720);
        }
        Err(error) => eprintln!(
            "NOTE: no usable hardware H.264 encoder ({error}); listed: {}",
            hardware_encoder_present()
        ),
    }
}

#[test]
fn a_new_decoder_never_loses_its_first_picture() {
    // It used to about once in a hundred.
    let units = stream(9);
    for round in 0..300 {
        let mut decoder = software().decoder().unwrap();
        let unit = &units[[0, 8][round % 2]];
        assert!(decoder.decode(unit).unwrap().is_some(), "round {round}");
    }
}
