//! The gate and engine against fake devices, and the microphone processing.

use crate::support::tone;
use aaacord_state::shortcuts::Key;
use aaacord_voice::audio::{AudioEngine, AudioGate, AudioLink, MicMode, MicOutput, VoiceOptions};
use aaacord_voice::codec::STEREO;
use aaacord_voice::devices::fake::FakeDevices;
use aaacord_voice::devices::{AudioDevices, DeviceError, Direction};
use aaacord_voice::processing::{SpeechProcessor, VoiceActivity};
use std::sync::Arc;

fn queued(link: &AudioLink) -> (usize, usize) {
    let (mut frames, mut quiet) = (0, 0);
    while let Some(item) = link.next() {
        match item {
            MicOutput::Frame(_) => frames += 1,
            MicOutput::Quiet => quiet += 1,
        }
    }
    (frames, quiet)
}

fn engine() -> (FakeDevices, AudioEngine, AudioLink) {
    let devices = FakeDevices::new();
    let engine = AudioEngine::new(Arc::new(devices.clone()));
    let link = engine.link();
    (devices, engine, link)
}

fn settings() -> VoiceOptions {
    VoiceOptions {
        input: "mic 1".into(),
        output: "headphones".into(),
        ..VoiceOptions::default()
    }
}

#[test]
fn hardware_follows_the_gate() {
    let (devices, mut engine, link) = engine();
    let mut gate = AudioGate::new(settings());
    engine.configure(gate.clone()).unwrap();
    assert_eq!((devices.output(), devices.captures()), (None, 0));

    gate.ready = true;
    engine.configure(gate.clone()).unwrap();
    assert_eq!(devices.output().as_deref(), Some("headphones"));
    assert_eq!(devices.captures(), 0, "join muted");

    gate.muted = false;
    engine.configure(gate.clone()).unwrap();
    assert!(!gate.speak() && devices.captures() == 0, "PTT disarmed");

    gate.holding = true;
    engine.configure(gate.clone()).unwrap();
    assert_eq!(devices.mic().as_deref(), Some("mic 1"));
    devices.speak(&tone(1, 440.0));
    assert!(link.can_speak());
    assert_eq!(queued(&link), (1, 0));

    gate.options.gain = 40;
    gate.options.volume = 75;
    gate.options.release_ms = 300;
    gate.options.bitrate_kbps = 40;
    engine.configure(gate.clone()).unwrap();
    assert_eq!(devices.captures(), 1, "sliders apply live");
    assert_eq!(engine.mixer().lock().unwrap().output_volume(), 75);
    devices.speak(&tone(1, 440.0));
    assert!(engine.level() < 20, "live gain");

    // Releasing the key drops queued speech and any late callback.
    let mut late = devices.take_sink().unwrap();
    late(&tone(2, 440.0));
    gate.holding = false;
    engine.configure(gate.clone()).unwrap();
    late(&tone(3, 440.0));
    assert!(!link.can_speak());
    assert_eq!((devices.mic(), queued(&link)), (None, (0, 0)));

    gate.options.mode = MicMode::Open;
    gate.options.gain = 100;
    gate.options.input = "mic 2".into();
    gate.options.output = "speakers".into();
    engine.configure(gate.clone()).unwrap();
    assert_eq!(devices.mic().as_deref(), Some("mic 2"));
    assert_eq!(devices.output().as_deref(), Some("speakers"));

    gate.server_muted = true;
    engine.configure(gate.clone()).unwrap();
    assert_eq!(devices.mic(), None, "server mute closes the microphone");

    gate.server_muted = false;
    gate.deafened = true;
    engine.configure(gate.clone()).unwrap();
    assert_eq!((devices.mic(), devices.output()), (None, None));

    gate.deafened = false;
    gate.muted = true;
    engine.configure(gate.clone()).unwrap();
    assert_eq!(devices.output().as_deref(), Some("speakers"));
    assert_eq!(devices.mic(), None, "undeafen respects mute");

    gate.muted = false;
    gate.options.mode = MicMode::VoiceActivity;
    gate.options.release_ms = 40;
    engine.configure(gate.clone()).unwrap();
    queued(&link);
    devices.speak(&[0; 960]);
    assert_eq!(queued(&link), (0, 0), "noise gate holds silence");
    devices.speak(&tone(1, 440.0));
    assert_eq!(queued(&link), (1, 0));
    assert!((35..=37).contains(&engine.level()), "full gain retained");
    devices.speak(&[0; 960 * 2]);
    assert_eq!(queued(&link), (2, 0), "release tail");
    devices.speak(&[0; 960 * 2]);
    assert_eq!(queued(&link), (0, 1), "one end of spurt");

    devices.disconnect();
    assert!(link.device_failed());
    assert_eq!(engine.configure(gate), Err(DeviceError::Lost));
    assert_eq!((devices.mic(), devices.output()), (None, None));
}

#[test]
fn a_missing_device_fails_without_a_fallback() {
    let (devices, mut engine, _) = engine();
    devices.unplug("mic 1");
    let mut gate = AudioGate::new(settings());
    gate.ready = true;
    gate.muted = false;
    gate.options.mode = MicMode::Open;
    assert_eq!(
        engine.configure(gate),
        Err(DeviceError::Unavailable {
            input: true,
            default: false
        })
    );
    assert_eq!((devices.mic(), devices.output()), (None, None));
    let message = DeviceError::Unavailable {
        input: false,
        default: true,
    }
    .to_string();
    assert!(message.starts_with("The default playback device is unavailable."));
}

#[test]
fn microphone_queue_keeps_only_the_newest_frames() {
    let (devices, mut engine, link) = engine();
    let mut gate = AudioGate::new(settings());
    gate.ready = true;
    gate.muted = false;
    gate.options.mode = MicMode::Open;
    engine.configure(gate).unwrap();
    devices.speak(&tone(20, 440.0));
    assert_eq!(queued(&link), (5, 0));
    devices.speak(&tone(2, 440.0));
    engine.close();
    assert_eq!(queued(&link), (0, 0));
    assert_eq!((devices.mic(), devices.output()), (None, None));
}

#[test]
fn losing_readiness_or_permission_needs_an_explicit_unmute() {
    let gate = AudioGate::new(VoiceOptions {
        mode: MicMode::Open,
        ..VoiceOptions::default()
    });
    let mut waiting = gate.clone();
    waiting.muted = false;
    let waiting = waiting.connection(false, false, false, false);
    assert!(!waiting.muted && waiting.wire_muted() && !waiting.speak());
    assert!(waiting.connection(true, false, false, false).speak());
    let restricted = waiting.connection(true, false, true, false);
    assert!(restricted.connection(true, false, false, false).muted);
    let resumed = waiting.connection(false, true, false, false);
    assert!(resumed.connection(true, false, false, false).muted);
    let lost = waiting
        .connection(true, false, false, false)
        .connection(false, false, false, false);
    assert!(lost.muted);
}

#[test]
fn options_are_bounded() {
    let mut options = VoiceOptions {
        gain: 900,
        volume: -1,
        threshold: 200,
        noise_reduction: 200,
        bitrate_kbps: 1,
        release_ms: 5_000,
        talk_key: Key(1),
        ..VoiceOptions::default()
    };
    options.normalize();
    assert_eq!(
        (options.gain, options.volume, options.threshold),
        (200, 0, 60)
    );
    assert_eq!(
        (
            options.noise_reduction,
            options.bitrate_kbps,
            options.release_ms
        ),
        (100, 16, 1000)
    );
    assert_eq!(options.talk_key, Key::F8);
    assert!(VoiceOptions::allowed_key(Key::RIGHT_ALT));
}

fn energy(data: &[i16]) -> i64 {
    data.iter().map(|&x| i64::from(x) * i64::from(x)).sum()
}

#[test]
fn noise_reduction_suppresses_noise_and_keeps_alignment() {
    // RNNoise adapts at a rate that depends on the exact samples: about 2% of random
    // seeds are still above half energy here. Fixed seeds keep this repeatable.
    let (mut before, mut after) = (0, 0);
    for seed in 1..=8u32 {
        let mut processor = SpeechProcessor::new(100);
        let mut state = seed.wrapping_mul(2_654_435_761) | 1;
        for index in 0..420 {
            let mut data: Vec<i16> = (0..STEREO)
                .map(|_| {
                    state ^= state << 13;
                    state ^= state >> 17;
                    state ^= state << 5;
                    (state % 2000) as i16 - 1000
                })
                .collect();
            if index >= 400 {
                before += energy(&data);
            }
            assert!(processor.process(&mut data).unwrap() <= 100);
            if index >= 400 {
                after += energy(&data);
            }
        }
    }
    assert!(after < before / 4, "{after} {before}");

    let mut processor = SpeechProcessor::new(50);
    let mut frame = vec![0i16; STEREO];
    assert!(processor.process(&mut frame).unwrap() < 50);
    assert!(frame.iter().all(|&v| v == 0), "silence stays silent");
    frame[0] = 10_000;
    frame[1] = 10_000;
    processor.process(&mut frame);
    assert_eq!(frame[0], 0);
    assert_eq!(frame[960], frame[961]);
    assert!(frame[960] > 4000, "dry audio aligns to RNNoise latency");
    assert!(processor.process(&mut [0; 4]).is_none());
}

#[test]
fn voice_activity_releases_after_its_tail() {
    let mut activity = VoiceActivity::default();
    assert!(!activity.pass(2, 3, 40));
    assert!(activity.pass(3, 3, 40));
    assert!(activity.pass(0, 3, 40));
    assert!(activity.pass(0, 3, 40));
    assert!(!activity.pass(0, 3, 40));
}

#[test]
fn fake_listing_marks_a_missing_selection() {
    let list = FakeDevices::new().endpoints(Direction::Input, "gone");
    let labels: Vec<_> = list.iter().map(|e| e.label.as_str()).collect();
    assert_eq!(
        labels,
        [
            "System default",
            "Fake microphone",
            "Saved device unavailable"
        ]
    );
}

/// Enumeration only: no stream is ever opened on real hardware.
#[cfg(windows)]
#[test]
#[ignore = "lists real audio devices; needs the owner's okay"]
fn wasapi_enumerates_endpoints() {
    if std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref() != Ok("1") {
        return;
    }
    use aaacord_voice::devices::wasapi::Wasapi;
    for direction in [Direction::Input, Direction::Output] {
        let list = Wasapi.endpoints(direction, "{missing}");
        assert_eq!(list[0].label, "System default");
        assert_eq!(list[0].id, "");
        assert_eq!(list.last().unwrap().label, "Saved device unavailable");
        let active = &list[1..list.len() - 1];
        assert!(
            active
                .iter()
                .all(|e| !e.id.is_empty() && !e.label.is_empty())
        );
        println!("{direction:?}: {} active endpoints", list.len() - 2);
    }
}
