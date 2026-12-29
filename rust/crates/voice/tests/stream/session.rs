//! Publisher to viewer through the real state machines and real DAVE, on a virtual
//! clock: negotiation, loss, pause, resume, feedback and shutdown.

use crate::codec::{Fake, picture};
use crate::harness::*;
use crate::support::*;
use aaacord_voice::audio::monotonic_ms;
use aaacord_voice::codec::STEREO;
use aaacord_voice::gateway::{SessionError, SocketError};
use aaacord_voice::packets::{H264_PAYLOAD, OPUS_PAYLOAD, RTX_PAYLOAD, XCHACHA};
use aaacord_voice::stream::{PictureSlot, StreamControl, StreamRole, StreamSession, rtcp};
use serde_json::json;
use std::time::Instant;

fn connected(options: Options) -> Harness {
    let mut h = Harness::new(options);
    h.connect();
    h
}

/// Shows one new picture every 33 ms in the colours `from..=to`, checking that the
/// viewer never goes back to an older one.
fn play(h: &mut Harness, from: u8, to: u8) {
    let mut shown = h.colour().unwrap_or(0);
    for colour in from..=to {
        h.offer(640, 360, colour);
        for _ in 0..33 {
            h.step().unwrap();
            if let Some(now) = h.colour() {
                assert!(
                    now >= shown,
                    "an older picture came back: {now} after {shown}"
                );
                shown = now;
            }
        }
    }
}

fn nacks(h: &Harness) -> usize {
    feedback(h, 0x81, 205)
}

fn losses(h: &Harness) -> usize {
    feedback(h, 0x81, 206)
}

fn feedback(h: &Harness, first: u8, kind: u8) -> usize {
    h.viewer_reports
        .iter()
        .filter(|r| r[0] == first && r[1] == kind)
        .count()
}

#[test]
fn a_stream_connection_negotiates_video() {
    let mut h = Harness::new(Options::default());
    h.offer(1280, 720, 40);
    h.connect();
    let identify = h.publisher.last(0).unwrap();
    assert_eq!(identify["video"], true);
    assert_eq!(
        identify["streams"],
        json!([{ "type": "screen", "rid": "100", "quality": 100 }])
    );
    assert_eq!(
        (&identify["server_id"], &identify["channel_id"]),
        (&json!("12346"), &json!("12347"))
    );
    assert_eq!(identify["max_dave_protocol_version"], 1);
    for (side, encode) in [(&h.publisher, true), (&h.viewer, false)] {
        let select = side.last(1).unwrap();
        assert_eq!(select["data"]["mode"], XCHACHA);
        let id = select["rtc_connection_id"].as_str().unwrap();
        assert_eq!((id.len(), &id[14..15]), (36, "4"));
        assert_eq!(select["codecs"][0]["payload_type"], OPUS_PAYLOAD);
        let video = &select["codecs"][1];
        assert_eq!(video["name"], "H264");
        assert_eq!(video["payload_type"], H264_PAYLOAD);
        assert_eq!(video["rtx_payload_type"], RTX_PAYLOAD);
        assert_eq!(
            (&video["encode"], &video["decode"]),
            (&json!(encode), &json!(true))
        );
    }
    assert_ne!(
        h.publisher.last(1).unwrap()["rtc_connection_id"],
        h.viewer.last(1).unwrap()["rtc_connection_id"]
    );

    let video = h.publisher.last(12).unwrap();
    assert_eq!(
        (
            &video["audio_ssrc"],
            &video["video_ssrc"],
            &video["rtx_ssrc"]
        ),
        (&json!(AUDIO), &json!(VIDEO), &json!(REPAIR))
    );
    let layer = &video["streams"][0];
    assert_eq!(
        (&layer["active"], &layer["ssrc"]),
        (&json!(true), &json!(VIDEO))
    );
    assert_eq!(
        (&layer["max_framerate"], &layer["max_bitrate"]),
        (&json!(30), &json!(700_000))
    );
    assert_eq!(
        layer["max_resolution"],
        json!({ "type": "fixed", "width": 640, "height": 360 })
    );
    assert_eq!(h.publisher.count(5), 0, "no sound, no speaking");

    let view = h.viewer.last(12).unwrap();
    assert_eq!(
        (&view["audio_ssrc"], &view["video_ssrc"]),
        (&json!(WATCHING), &json!(0))
    );
    let wants = h.viewer.last(15).unwrap();
    assert_eq!((&wants["any"], &wants["702"]), (&json!(100), &json!(100)));
    assert_eq!(wants["pixelCounts"]["702"], 3_686_400);

    let (mine, theirs) = (h.publisher.session.status(), h.viewer.session.status());
    assert!(mine.ready && mine.wanted && theirs.ready);
    assert_eq!(mine.size, Some((640, 360)));
    assert!(mine.privacy_code.is_some());
    assert_eq!(mine.privacy_code, theirs.privacy_code);
}

#[test]
fn a_static_picture_offered_before_the_stream_still_shows() {
    let mut h = Harness::new(Options::default());
    h.offer(640, 360, 50);
    h.connect();
    h.until(200, "the first picture", |h| h.colour() == Some(50));
    assert!(h.publisher.session.status().showing);
    assert!(h.viewer.session.status().showing);
    h.run(5000);
    let (encoded, keys, encoders, decoders) = h
        .codecs
        .log(|l| (l.encoded, l.keys, l.encoders.len(), l.decoders));
    // Once a second while unchanged, and a keyframe every two.
    assert!((5..=8).contains(&encoded), "{encoded}");
    assert!((3..=4).contains(&keys), "{keys}");
    assert_eq!((encoders, decoders), (1, 1));
    assert_eq!(h.colour(), Some(50));
    assert_eq!((losses(&h), nacks(&h)), (0, 0));
    // Sender reports went out for the video, and the viewer answered.
    assert!(h.publisher_reports.iter().any(|r| r[1] == 200));
    let receiver = h
        .viewer_reports
        .iter()
        .rfind(|r| r[1] == 201)
        .expect("a receiver report");
    assert_ne!(receiver[24..28], [0; 4], "it names our sender report");
    assert!(feedback(&h, 0x8f, 205) > 0, "transport feedback");
}

#[test]
fn single_losses_are_repaired_without_a_keyframe() {
    let mut h = connected(Options::default());
    let mut seen = 0u32;
    h.fate = Box::new(move |p| {
        if p.video && !p.rtx {
            seen += 1;
            if seen.is_multiple_of(10) {
                return Fate::Drop;
            }
        }
        Fate::Deliver
    });
    play(&mut h, 1, 90);
    h.run(1300);
    assert!(h.repairs > 10, "{}", h.repairs);
    assert!(nacks(&h) > 0);
    assert_eq!(losses(&h), 0, "nothing was unrecoverable");
    assert_eq!(h.colour(), Some(90));
}

#[test]
fn an_unrecoverable_loss_asks_for_a_keyframe() {
    let mut h = connected(Options::default());
    play(&mut h, 1, 10);
    let keys = h.codecs.log(|l| l.keys);
    h.fate = Box::new(|_| Fate::Drop);
    play(&mut h, 11, 20);
    // Originals come back, repairs never do.
    h.fate = Box::new(|p| if p.rtx { Fate::Drop } else { Fate::Deliver });
    play(&mut h, 21, 80);
    h.run(300);
    assert!(losses(&h) >= 1);
    assert!(h.codecs.log(|l| l.keys) > keys);
    assert_eq!(h.colour(), Some(80));
}

#[test]
fn duplicates_and_reordering_change_nothing() {
    let mut h = connected(Options::default());
    let mut seen = 0u32;
    h.fate = Box::new(move |_| {
        seen += 1;
        if seen.is_multiple_of(7) {
            Fate::Twice
        } else if seen.is_multiple_of(5) {
            Fate::Late(15)
        } else {
            Fate::Deliver
        }
    });
    play(&mut h, 1, 90);
    h.run(1300);
    assert_eq!(losses(&h), 0);
    assert_eq!(h.colour(), Some(90));
    assert_eq!(h.codecs.log(|l| l.decoders), 1);
}

#[test]
fn stream_sound_reaches_the_call_mixer() {
    let mut h = connected(Options {
        sound: true,
        ..Options::default()
    });
    let sound = h.sound.clone().unwrap();
    assert!(h.publisher.session.status().sound);
    assert_eq!(h.publisher.last(5).unwrap()["speaking"], 2);
    h.offer(640, 360, 9);
    let pcm = tone(2, 440.0);
    assert_eq!(pcm.len(), STEREO);
    for _ in 0..10 {
        // Odd chunk sizes are cut into frames.
        for chunk in pcm.chunks(700) {
            sound.push(chunk);
        }
        h.run(2);
    }
    assert_eq!(h.audio_packets, 10);
    assert_eq!(h.mixer.lock().unwrap().speakers(), 1);
    let mut out = vec![0i16; STEREO];
    let mut peak = 0;
    for _ in 0..8 {
        h.mixer.lock().unwrap().read(&mut out, monotonic_ms());
        peak = peak.max(out.iter().map(|s| s.unsigned_abs()).max().unwrap());
    }
    assert!(peak > 3000, "{peak}");

    // Muting the stream drops its track and keeps it out.
    h.viewer.control(h.now, StreamControl::Volume(0)).unwrap();
    assert_eq!(h.mixer.lock().unwrap().speakers(), 0);
    sound.push(&pcm);
    h.run(2);
    assert_eq!(h.mixer.lock().unwrap().speakers(), 0);
    h.viewer.control(h.now, StreamControl::Volume(150)).unwrap();
    sound.push(&pcm);
    h.run(2);
    assert_eq!(h.mixer.lock().unwrap().speakers(), 1);

    // Server mute silences the sound and leaves the picture alone.
    let sent = h.audio_packets;
    h.publisher
        .control(
            h.now,
            StreamControl::Restrictions {
                muted: true,
                deafened: false,
            },
        )
        .unwrap();
    assert_eq!(h.publisher.last(5).unwrap()["speaking"], 0);
    assert!(!h.publisher.session.status().sound);
    sound.push(&pcm);
    h.offer(640, 360, 10);
    h.run(60);
    assert_eq!(h.audio_packets, sent);
    assert_eq!(h.colour(), Some(10));
    h.publisher
        .control(
            h.now,
            StreamControl::Restrictions {
                muted: false,
                deafened: false,
            },
        )
        .unwrap();
    assert_eq!(h.publisher.last(5).unwrap()["speaking"], 2);
    sound.push(&pcm);
    h.run(2);
    assert_eq!(h.audio_packets, sent + 1);
}

#[test]
fn nothing_from_before_or_during_a_pause_is_shown_after_it() {
    let mut h = connected(Options {
        sound: true,
        ..Options::default()
    });
    let sound = h.sound.clone().unwrap();
    play(&mut h, 1, 20);
    h.publisher
        .control(h.now, StreamControl::Pause(true))
        .unwrap();
    assert_eq!(h.publisher.last(12).unwrap()["streams"][0]["active"], false);
    assert_eq!(h.publisher.last(5).unwrap()["speaking"], 0);
    assert!(h.publisher.session.status().paused);
    h.viewer
        .control(h.now, StreamControl::SourcePaused(true))
        .unwrap();
    assert!(h.viewer.session.status().paused);
    assert_eq!(h.colour(), None);
    h.relay_video();

    h.offer(640, 360, 99);
    assert!(
        h.source.latest().is_none(),
        "a paused stream keeps no picture"
    );
    let before = (
        h.codecs.log(|l| l.encoded),
        h.video_packets,
        h.audio_packets,
    );
    sound.push(&tone(2, 440.0));
    h.run(3000);
    assert_eq!(
        (
            h.codecs.log(|l| l.encoded),
            h.video_packets,
            h.audio_packets
        ),
        before
    );

    h.publisher
        .control(h.now, StreamControl::Pause(false))
        .unwrap();
    h.viewer
        .control(h.now, StreamControl::SourcePaused(false))
        .unwrap();
    h.relay_video();
    h.run(500);
    assert_eq!(h.colour(), None, "no stale picture");
    assert_eq!(h.codecs.log(|l| l.encoded), before.0);
    h.offer(640, 360, 101);
    h.until(300, "the picture after the pause", |h| {
        h.colour() == Some(101)
    });
}

#[test]
fn both_sides_resume_a_lost_socket() {
    let mut h = connected(Options::default());
    play(&mut h, 1, 10);
    let code = h.publisher.session.status().privacy_code;
    for publisher in [true, false] {
        let now = h.now;
        let side = if publisher {
            &mut h.publisher
        } else {
            &mut h.viewer
        };
        let lost = SessionError::Socket(SocketError::Closed(4015));
        side.session.socket_lost(now, lost).unwrap();
        let status = side.session.status();
        assert!(status.resuming && !status.ready);
        let (encoded, announced) = (h.video_packets, side.count(12));
        if publisher {
            h.offer(640, 360, 30);
            h.run(200);
            assert_eq!(h.video_packets, encoded, "nothing while resuming");
        }
        let now = h.now;
        let side = if publisher {
            &mut h.publisher
        } else {
            &mut h.viewer
        };
        side.open(now);
        assert_eq!(side.last(7).unwrap()["server_id"], "12346");
        side.text(now, 8, json!({ "heartbeat_interval": 30_000 }))
            .unwrap();
        side.text(now, 9, json!(null)).unwrap();
        assert!(side.session.status().ready);
        assert_eq!(side.count(12), announced + 1);
        assert_eq!(side.count(0), 1, "never identifies again");
        if publisher {
            h.until(500, "the picture from the outage", |h| {
                h.colour() == Some(30)
            });
        }
    }
    play(&mut h, 31, 50);
    h.run(200);
    assert_eq!(h.colour(), Some(50));
    assert_eq!(h.publisher.session.status().privacy_code, code);
    assert_eq!(h.codecs.log(|l| l.encoders.len()), 1);

    // A close that cannot resume ends it.
    let lost = SessionError::Socket(SocketError::Closed(4014));
    assert_eq!(
        h.publisher.session.socket_lost(h.now, lost.clone()),
        Err(lost)
    );
    h.viewer
        .control(h.now, StreamControl::CanResume(false))
        .unwrap();
    let lost = SessionError::Socket(SocketError::Closed(4015));
    assert_eq!(h.viewer.session.socket_lost(h.now, lost.clone()), Err(lost));
}

#[test]
fn a_resized_window_reconfigures_the_encoder_and_reannounces() {
    let mut h = connected(Options::default());
    h.offer(1280, 720, 5);
    h.until(200, "a scaled picture", |h| h.colour() == Some(5));
    let shown = h.screen.latest().unwrap();
    assert_eq!((shown.width, shown.height), (640, 360));
    let announced = h.publisher.count(12);
    h.run(100);
    h.offer(640, 480, 6);
    h.until(400, "the resized picture", |h| h.colour() == Some(6));
    let shown = h.screen.latest().unwrap();
    assert_eq!((shown.width, shown.height), (480, 360));
    assert_eq!(h.publisher.count(12), announced + 1);
    assert_eq!(
        h.publisher.last(12).unwrap()["streams"][0]["max_resolution"],
        json!({ "type": "fixed", "width": 480, "height": 360 })
    );
    assert_eq!(h.publisher.session.status().size, Some((480, 360)));
    let encoders = h.codecs.log(|l| l.encoders.clone());
    assert_eq!(encoders.len(), 2);
    assert_eq!((encoders[1].width, encoders[1].height), (480, 360));
}

#[test]
fn an_unwanted_stream_is_not_encoded() {
    let mut h = connected(Options::default());
    play(&mut h, 1, 5);
    let now = h.now;
    h.publisher.text(now, 15, json!({ "any": 0 })).unwrap();
    assert!(!h.publisher.session.status().wanted);
    assert_eq!(h.publisher.last(12).unwrap()["streams"][0]["active"], false);
    let encoded = h.codecs.log(|l| l.encoded);
    play(&mut h, 6, 40);
    assert_eq!(h.codecs.log(|l| l.encoded), encoded);
    let now = h.now;
    h.publisher
        .text(now, 15, json!({ "any": 0, "702": 100 }))
        .unwrap();
    assert!(h.publisher.session.status().wanted);
    assert_eq!(h.publisher.last(12).unwrap()["streams"][0]["active"], true);
    play(&mut h, 41, 60);
    h.run(100);
    assert_eq!(h.colour(), Some(60));
}

#[test]
fn only_the_owner_s_layers_are_followed() {
    let mut h = connected(Options::default());
    play(&mut h, 1, 5);
    h.run(50);
    let layers = |user: &str, ssrc: u32| {
        json!({ "user_id": user, "audio_ssrc": AUDIO, "video_ssrc": ssrc,
            "streams": [{ "ssrc": ssrc, "rtx_ssrc": ssrc + 1, "quality": 100, "active": true }] })
    };
    let now = h.now;
    h.viewer.text(now, 12, layers("555", 900)).unwrap();
    assert_eq!(h.colour(), Some(5));
    h.viewer.text(now, 12, layers(PUBLISHER, 900)).unwrap();
    assert_eq!(h.colour(), None, "the old source is gone");
    assert_eq!(h.viewer.last(15).unwrap()["900"], 100);
    play(&mut h, 6, 20);
    assert_eq!(h.colour(), None, "702 is no longer announced");
    h.relay_video();
    play(&mut h, 21, 90);
    assert_eq!(h.colour(), Some(90));
}

#[test]
fn feedback_moves_the_bitrate_within_bounds() {
    let mut h = connected(Options::default());
    h.viewer_unheard = true;
    play(&mut h, 1, 40);
    let last = |h: &Harness| h.codecs.log(|l| l.bitrates.last().copied());
    let report = |h: &mut Harness, fraction: u8| {
        let mut out = Vec::new();
        rtcp::receiver_report(
            &mut out,
            WATCHING,
            VIDEO,
            rtcp::Reception {
                fraction,
                ..Default::default()
            },
        );
        h.report(&out);
    };
    assert_eq!(last(&h), None, "the configured rate");
    report(&mut h, 64);
    play(&mut h, 41, 45);
    assert_eq!(last(&h), Some(560_000));
    // At most once a second.
    report(&mut h, 64);
    play(&mut h, 46, 50);
    assert_eq!(last(&h), Some(560_000));
    play(&mut h, 51, 80);
    report(&mut h, 0);
    play(&mut h, 81, 85);
    assert_eq!(last(&h), Some(640_000));

    // A receiver estimate applies at once and stays in range.
    let remb = |h: &mut Harness, mantissa: u32, exponent: u8| {
        let mut out = vec![0x8f, 206, 0, 5, 0, 0, 3, 33, 0, 0, 0, 0];
        out.extend_from_slice(b"REMB");
        out.extend_from_slice(&[1, (exponent << 2) | (mantissa >> 16) as u8]);
        out.extend_from_slice(&(mantissa as u16).to_be_bytes());
        out.extend_from_slice(&VIDEO.to_be_bytes());
        h.report(&out);
    };
    remb(&mut h, 75_000, 2);
    play(&mut h, 86, 90);
    assert_eq!(last(&h), Some(300_000));
    remb(&mut h, 1, 0);
    play(&mut h, 91, 95);
    assert_eq!(last(&h), Some(192_000));
    remb(&mut h, 250_000, 6);
    play(&mut h, 96, 100);
    assert_eq!(last(&h), Some(700_000));
    assert_eq!(h.codecs.log(|l| l.encoders.len()), 1);

    // An encoder that cannot change rate is replaced, starting on a keyframe.
    h.codecs.log(|l| l.refuse_bitrate = true);
    remb(&mut h, 75_000, 2);
    play(&mut h, 101, 110);
    h.run(100);
    assert_eq!(h.codecs.log(|l| l.encoders.len()), 2);
    assert_eq!(h.colour(), Some(110));
}

#[test]
fn repairs_are_rate_limited_and_only_for_the_right_source() {
    let mut h = connected(Options::default());
    h.viewer_unheard = true;
    let mut sequences = Vec::new();
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let record = seen.clone();
    h.fate = Box::new(move |p| {
        if p.video && !p.rtx {
            record.borrow_mut().push(p.sequence);
        }
        Fate::Deliver
    });
    play(&mut h, 1, 60);
    sequences.extend_from_slice(&seen.borrow());
    assert!(sequences.len() >= 150);
    let mut out = Vec::new();
    // Another source's request is not ours.
    rtcp::nack(&mut out, WATCHING, 999, &sequences[..10]);
    h.report(&out);
    h.run(5);
    assert_eq!(h.repairs, 0);
    for _ in 0..3 {
        for chunk in sequences.chunks(64) {
            rtcp::nack(&mut out, WATCHING, VIDEO, chunk);
            h.report(&out);
        }
    }
    h.run(5);
    assert_eq!(h.repairs, 256, "one second's budget");
}

#[test]
fn a_failing_decoder_is_replaced_and_then_given_up() {
    let mut h = connected(Options::default());
    h.codecs.log(|l| l.fail_decodes = 1);
    play(&mut h, 1, 60);
    h.run(100);
    assert_eq!(h.colour(), Some(60));
    assert!(losses(&h) >= 1);
    assert_eq!(h.codecs.log(|l| l.decoders), 2);

    h.codecs.log(|l| l.fail_decodes = u32::MAX);
    let mut ended = None;
    for i in 0..10_000u32 {
        if i % 33 == 0 {
            h.offer(640, 360, (i / 33 % 200) as u8);
        }
        if let Err(error) = h.step() {
            ended = Some(error);
            break;
        }
    }
    assert_eq!(
        ended,
        Some(SessionError::Ended(
            "Can\u{2019}t decode this stream.".into()
        ))
    );
}

#[test]
fn participants_leaving_end_the_stream_but_not_the_call() {
    let mut h = connected(Options::default());
    let remote = Remote::new();
    drop(remote);
    h.mixer
        .lock()
        .unwrap()
        .push("555", 1, &[0xf8, 0xff, 0xfe], 1);
    let now = h.now;
    h.viewer.text(now, 13, json!({ "user_id": "555" })).unwrap();
    assert_eq!(h.mixer.lock().unwrap().speakers(), 1, "the call keeps it");
    assert_eq!(
        h.viewer.text(now, 13, json!({ "user_id": PUBLISHER })),
        Err(SessionError::Ended("Stream ended.".into()))
    );
    h.publisher
        .text(now, 13, json!({ "user_id": VIEWER }))
        .unwrap();
    assert!(!h.publisher.session.status().ready, "nobody left to see it");
    assert_eq!(
        h.publisher.text(now, 13, json!({ "user_id": PUBLISHER })),
        Err(SessionError::Ended("Stream ended.".into()))
    );
    assert_eq!(
        h.publisher
            .control(now, StreamControl::End("This stream is full.".into())),
        Err(SessionError::Ended("This stream is full.".into()))
    );
}

#[test]
fn other_codecs_and_missing_sources_are_refused() {
    for (video, audio, message) in [
        ("VP8", "opus", "This stream needs a different video codec."),
        ("H264", "aac", "This stream needs a different audio codec."),
    ] {
        let mut h = connected(Options::default());
        let now = h.now;
        assert_eq!(
            h.viewer.text(
                now,
                14,
                json!({ "video_codec": video, "audio_codec": audio })
            ),
            Err(SessionError::Ended(message.into()))
        );
    }
    let select = |streams: serde_json::Value| {
        let mut h = Harness::new(Options::default());
        let now = h.now;
        h.publisher.open(now);
        h.publisher
            .text(now, 8, json!({ "heartbeat_interval": 30_000 }))
            .unwrap();
        let result = h.publisher.text(
            now,
            2,
            json!({ "ssrc": 701, "ip": "127.0.0.1", "port": 55_555, "modes": [XCHACHA],
                "streams": streams }),
        );
        (result, h)
    };
    let refused = Err(SessionError::Ended(
        "Discord didn\u{2019}t assign a screen source.".into(),
    ));
    for streams in [
        json!([]),
        json!([{ "ssrc": 701 }]),
        json!([{ "ssrc": 702, "rtx_ssrc": 702 }]),
        json!([{ "ssrc": u32::MAX }]),
    ] {
        assert_eq!(select(streams.clone()).0, refused, "{streams}");
    }
    // The preferred layer wins, and a missing repair source follows it.
    let (result, mut h) = select(json!([
        { "rid": "50", "ssrc": 900, "quality": 100 },
        { "rid": "100", "ssrc": 800, "quality": 50 },
    ]));
    result.unwrap();
    let now = h.now;
    let secret = [3u8; 32];
    h.publisher
        .text(
            now,
            4,
            json!({ "mode": XCHACHA, "secret_key": secret, "dave_protocol_version": 1 }),
        )
        .unwrap();
    let video = h.publisher.last(12).unwrap();
    assert_eq!(
        (&video["video_ssrc"], &video["rtx_ssrc"]),
        (&json!(800), &json!(801))
    );
}

#[test]
fn shutdown_drops_codecs_and_the_mixer_track() {
    let mut h = connected(Options {
        sound: true,
        ..Options::default()
    });
    h.offer(640, 360, 3);
    h.sound.as_ref().unwrap().push(&tone(2, 440.0));
    h.run(100);
    assert_eq!(h.colour(), Some(3));
    assert_eq!(h.mixer.lock().unwrap().speakers(), 1);
    let (codecs, mixer, screen, source, sound) = (
        h.codecs.clone(),
        h.mixer.clone(),
        h.screen.clone(),
        h.source.clone(),
        h.sound.clone().unwrap(),
    );
    drop(h);
    assert_eq!(codecs.log(|l| (l.dropped, l.wrong_thread)), (2, 0));
    assert_eq!(mixer.lock().unwrap().speakers(), 0);
    assert!(screen.latest().is_none() && source.latest().is_none());
    // Capture may still be running for a moment; its sound goes nowhere.
    sound.push(&tone(2, 440.0));
}

#[test]
fn no_timer_runs_before_the_socket_opens() {
    let mut session = StreamSession::new(
        stream_credentials(VIEWER),
        dave(),
        StreamRole::Watch {
            owner: PUBLISHER.into(),
            pictures: PictureSlot::new(),
            mixer: Default::default(),
            volume: 100,
        },
        Instant::now(),
    );
    assert_eq!(session.next_tick(), None);
    assert!(session.decode_job().is_none() && session.encode_job().is_none());
    let mut packet = Vec::new();
    assert_eq!(
        session.next_datagram(Instant::now(), &mut packet),
        Ok(false)
    );
    let _ = (Fake::default(), picture(2, 2, 0));
}
