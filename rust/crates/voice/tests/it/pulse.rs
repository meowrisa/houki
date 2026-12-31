//! Real streams on a private PipeWire server with its hardware monitors off and two null
//! outputs, `sink-a` and `sink-b`. Never point this at a desktop's own server: it
//! changes the defaults and removes devices. Needs `gst-launch-1.0`, `pw-cli` and
//! `pw-metadata`.

use aaacord_voice::cues::{self, Cue};
use aaacord_voice::devices::{AudioDevices, DeviceError, Direction, RenderSource, SystemAudio};
use aaacord_voice::memo::{Memo, MemoRecorder};
use aaacord_voice::output::MediaOutput;
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::sleep;
use std::time::{Duration, Instant};

struct Helper(Child);

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn gst(pipeline: &str) -> Command {
    let mut command = Command::new("gst-launch-1.0");
    command
        .arg("-q")
        .args(pipeline.split(' '))
        .stdout(Stdio::null());
    command
}

/// A virtual microphone that hums until dropped: what is played into `feed-<name>`
/// comes out of `name`.
struct Microphone {
    _tone: Helper,
    _device: Helper,
}

fn microphone(name: &str, hz: u32) -> Microphone {
    let device = Helper(
        Command::new("pw-loopback")
            .args(["-m", "[ MONO ]"])
            .arg(format!(
                "--capture-props=media.class=Audio/Sink node.name=feed-{name}"
            ))
            .arg(format!(
                "--playback-props=media.class=Audio/Source node.name={name} node.description={name}"
            ))
            .spawn()
            .expect("pw-loopback"),
    );
    until("the microphone is listed", || {
        ids(Direction::Input).iter().any(|id| id == name)
    });
    let tone = Helper(
        gst(&format!(
            "audiotestsrc is-live=true freq={hz} ! audio/x-raw,rate=48000,channels=1 ! \
             pulsesink device=feed-{name}"
        ))
        .spawn()
        .expect("gst-launch-1.0"),
    );
    sleep(Duration::from_millis(1000));
    Microphone {
        _tone: tone,
        _device: device,
    }
}

fn run(program: &str, args: &[&str]) {
    let done = Command::new(program)
        .args(args)
        .stdout(Stdio::null())
        .status()
        .expect(program);
    assert!(done.success(), "{program} {args:?}");
}

fn make_default(kind: &str, name: &str) {
    let key = format!("default.configured.audio.{kind}");
    run(
        "pw-metadata",
        &["0", &key, &format!("{{ \"name\": \"{name}\" }}")],
    );
    sleep(Duration::from_millis(700));
}

fn ids(direction: Direction) -> Vec<String> {
    SystemAudio
        .endpoints(direction, "")
        .into_iter()
        .map(|e| e.id)
        .collect()
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(15);
    while !done() {
        assert!(Instant::now() < deadline, "waited too long: {what}");
        sleep(Duration::from_millis(50));
    }
}

/// Roughly the amplitude of `hz` in mono 48 kHz sound (Goertzel).
fn level(samples: &[i16], hz: f64) -> f64 {
    let turn = 2.0 * (std::f64::consts::TAU * hz / 48_000.0).cos();
    let (mut one, mut two) = (0.0, 0.0);
    for &sample in samples {
        (one, two) = (f64::from(sample) + turn * one - two, one);
    }
    let power = one * one + two * two - turn * one * two;
    2.0 * power.max(0.0).sqrt() / samples.len().max(1) as f64
}

/// What `sink` is playing, heard by another program.
fn heard_on(sink: &str) -> Vec<i16> {
    let file = std::env::temp_dir().join(format!("houki-heard-{}", std::process::id()));
    let done = gst(&format!(
        "pulsesrc device={sink}.monitor num-buffers=60 ! \
         audio/x-raw,format=S16LE,rate=48000,channels=1 ! filesink location={}",
        file.display()
    ))
    .status()
    .expect("gst-launch-1.0");
    assert!(done.success());
    let bytes = std::fs::read(&file).unwrap();
    let _ = std::fs::remove_file(file);
    bytes
        .as_chunks::<2>()
        .0
        .iter()
        .map(|b| i16::from_le_bytes([b[0], b[1]]))
        .collect()
}

fn hears(sink: &str, hz: f64) -> bool {
    let heard = heard_on(sink);
    let found = level(&heard, hz);
    println!(
        "  {sink} at {hz} Hz: {found:.0} over {} samples",
        heard.len()
    );
    found > 1000.0
}

fn tone(hz: f64) -> RenderSource {
    let mut frame = 0u64;
    Box::new(move |out| {
        for pair in out.as_chunks_mut::<2>().0 {
            let angle = std::f64::consts::TAU * hz * frame as f64 / 48_000.0;
            pair.fill((angle.sin() * 8000.0) as i16);
            frame += 1;
        }
    })
}

/// Stereo `samples` over and over, so they are still playing when listened to.
fn cyclic(samples: Vec<i16>) -> RenderSource {
    let mut at = 0;
    Box::new(move |out| {
        for into in out {
            *into = samples[at];
            at = (at + 1) % samples.len();
        }
    })
}

/// A one second 44.1 kHz mono WAV file, as a user might choose.
fn wave_of(hz: f64) -> Vec<u8> {
    let samples: Vec<u8> = (0..44_100)
        .flat_map(|frame| {
            let angle = std::f64::consts::TAU * hz * f64::from(frame) / 44_100.0;
            ((angle.sin() * 16_000.0) as i16).to_le_bytes()
        })
        .collect();
    let mut file = b"RIFF".to_vec();
    file.extend((36 + samples.len() as u32).to_le_bytes());
    file.extend(b"WAVEfmt ");
    file.extend(16u32.to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(1u16.to_le_bytes());
    file.extend(44_100u32.to_le_bytes());
    file.extend(88_200u32.to_le_bytes());
    file.extend(2u16.to_le_bytes());
    file.extend(16u16.to_le_bytes());
    file.extend(b"data");
    file.extend((samples.len() as u32).to_le_bytes());
    file.extend(samples);
    file
}

#[derive(Clone, Default)]
struct Lost(Arc<AtomicUsize>);

impl Lost {
    fn hook(&self) -> Box<dyn FnOnce() + Send> {
        let count = self.0.clone();
        Box::new(move || {
            count.fetch_add(1, Ordering::SeqCst);
        })
    }

    fn count(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// A capture and the sound it has delivered since last asked.
struct Ear {
    sound: Arc<Mutex<Vec<i16>>>,
    lost: Lost,
    _stream: Box<dyn aaacord_voice::devices::AudioStream>,
}

impl Ear {
    fn open(id: &str) -> Result<Self, DeviceError> {
        let sound = Arc::new(Mutex::new(Vec::new()));
        let lost = Lost::default();
        let into = sound.clone();
        let stream = SystemAudio.capture(
            id,
            Box::new(move |mono| into.lock().unwrap().extend_from_slice(mono)),
            lost.hook(),
        )?;
        Ok(Self {
            sound,
            lost,
            _stream: stream,
        })
    }

    fn listen(&self) -> Vec<i16> {
        self.sound.lock().unwrap().clear();
        sleep(Duration::from_millis(600));
        std::mem::take(&mut self.sound.lock().unwrap())
    }

    fn hears(&self, hz: f64) -> bool {
        let heard = self.listen();
        let found = level(&heard, hz);
        println!(
            "  capture at {hz} Hz: {found:.0} over {} samples",
            heard.len()
        );
        found > 1000.0
    }
}

#[test]
#[ignore = "needs a private PipeWire server; see the module docs"]
fn streams_on_a_private_server() {
    if std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref() != Ok("1")
        || std::env::var_os("PULSE_SERVER").is_none()
    {
        return;
    }
    let outputs = ids(Direction::Output);
    assert!(
        outputs.iter().any(|id| id == "sink-a") && outputs.iter().any(|id| id == "sink-b"),
        "not the test server: {outputs:?}"
    );

    println!("listing");
    let _mic_a = microphone("mic-a", 440);
    let mic_b = microphone("mic-b", 660);
    let inputs = SystemAudio.endpoints(Direction::Input, "gone");
    println!("  inputs {inputs:?}");
    println!(
        "  outputs {:?}",
        SystemAudio.endpoints(Direction::Output, "sink-b")
    );
    assert_eq!(inputs[0].id, "");
    assert_eq!(inputs.last().unwrap().label, "Saved device unavailable");
    assert!(inputs.iter().all(|e| !e.id.ends_with(".monitor")));

    println!("a chosen microphone and the default one");
    make_default("source", "mic-a");
    let chosen = Ear::open("mic-b").unwrap();
    assert!(chosen.hears(660.0) && !chosen.hears(440.0));
    let default = Ear::open("").unwrap();
    assert!(default.hears(440.0));
    make_default("source", "mic-b");
    assert!(default.hears(660.0), "the default is followed");
    assert!(chosen.hears(660.0));
    make_default("source", "mic-a");
    assert!(chosen.hears(660.0), "a chosen device stays");
    assert_eq!(default.lost.count() + chosen.lost.count(), 0);

    println!("dropping stops the callbacks");
    let sound = default.sound.clone();
    drop(default);
    sound.lock().unwrap().clear();
    sleep(Duration::from_millis(300));
    assert!(sound.lock().unwrap().is_empty());

    println!("chosen and default output");
    make_default("sink", "sink-a");
    let lost_b = Lost::default();
    let on_b = SystemAudio
        .play_call("sink-b", tone(1000.0), lost_b.hook())
        .unwrap();
    assert!(hears("sink-b", 1000.0) && !hears("sink-a", 1000.0));
    let lost_default = Lost::default();
    let on_default = SystemAudio
        .play("", tone(1500.0), lost_default.hook())
        .unwrap();
    assert!(hears("sink-a", 1500.0) && !hears("sink-b", 1500.0));
    make_default("sink", "sink-b");
    assert!(hears("sink-b", 1500.0) && !hears("sink-a", 1500.0));
    make_default("sink", "sink-a");
    assert!(hears("sink-b", 1000.0) && !hears("sink-a", 1000.0));
    assert_eq!(lost_b.count() + lost_default.count(), 0);
    drop(on_default);

    println!("a mixer may not move a chosen stream");
    move_every_stream_of_ours_to("sink-a");
    sleep(Duration::from_millis(500));
    assert!(hears("sink-b", 1000.0) && !hears("sink-a", 1000.0));

    println!("a voice memo recorded and played back");
    let mut recorder = MemoRecorder::default();
    recorder.start(&SystemAudio, "mic-b").unwrap();
    until("a second is recorded", || recorder.seconds() > 1.0);
    let memo = Memo::encode(&recorder.stop()).unwrap();
    println!("  {:.1} s, {} bytes", memo.seconds, memo.bytes.len());
    let preview = cyclic(Memo::decode(&memo.bytes).unwrap());
    let playing = SystemAudio
        .play("sink-a", preview, Box::new(|| {}))
        .unwrap();
    assert!(hears("sink-a", 660.0), "the memo is heard");
    drop(playing);

    println!("a custom sound file and a built-in one");
    let file = std::env::temp_dir().join(format!("houki-sound-{}.wav", std::process::id()));
    std::fs::write(&file, wave_of(1200.0)).unwrap();
    let custom = cues::scale_wave(&std::fs::read(&file).unwrap(), 50).into_owned();
    let _ = std::fs::remove_file(&file);
    for (wav, hz) in [(custom, 1200.0), (cues::wave(Cue::Ping, 100), 880.0)] {
        let samples = cues::parse_wave(&wav).unwrap().to_render();
        let playing = SystemAudio
            .play("sink-a", cyclic(samples), Box::new(|| {}))
            .unwrap();
        assert!(hears("sink-a", hz), "the sound at {hz} Hz is heard");
        drop(playing);
    }

    println!("missing devices");
    for id in ["nothing", "sink-a.monitor"] {
        assert_eq!(
            Ear::open(id).err(),
            Some(DeviceError::Unavailable {
                input: true,
                default: false
            })
        );
    }
    assert_eq!(
        SystemAudio
            .play("nothing", tone(1.0), Box::new(|| {}))
            .err(),
        Some(DeviceError::Unavailable {
            input: false,
            default: false
        })
    );

    println!("unplugging");
    drop(mic_b);
    until("the microphone is reported lost", || {
        chosen.lost.count() > 0
    });
    run("pw-cli", &["destroy", "sink-b"]);
    until("the output is reported lost", || lost_b.count() > 0);
    sleep(Duration::from_secs(1));
    assert_eq!((chosen.lost.count(), lost_b.count()), (1, 1), "once each");
    assert!(chosen.listen().is_empty());
    assert!(!hears("sink-a", 1000.0), "nothing else took its place");
    assert!(
        SystemAudio
            .play("sink-b", tone(1.0), Box::new(|| {}))
            .is_err()
    );
    drop((chosen, on_b));
    recreate_sink_b();

    println!("the default microphone unplugged");
    let mic_c = microphone("mic-c", 880);
    make_default("source", "mic-c");
    let default = Ear::open("").unwrap();
    assert!(default.hears(880.0));
    drop(mic_c);
    sleep(Duration::from_secs(1));
    assert!(default.hears(440.0), "the other one takes over");
    assert_eq!(default.lost.count(), 0);
    drop(_mic_a);
    until("the last microphone is reported lost", || {
        default.lost.count() > 0
    });
    sleep(Duration::from_millis(500));
    assert_eq!(default.lost.count(), 1);
    drop(default);

    println!("no microphone at all");
    assert_eq!(ids(Direction::Input), [""]);
    assert_eq!(
        Ear::open("").err(),
        Some(DeviceError::Unavailable {
            input: true,
            default: true
        }),
        "never what an output plays"
    );

    println!("the media clock");
    let mut output = MediaOutput::new(Arc::new(SystemAudio), "");
    assert_eq!(output.write(&[1000; 96_000]).unwrap(), 96_000);
    let start = Instant::now();
    output.set_playing(true);
    let mut furthest = 0.0f64;
    let mut nearest = f64::MAX;
    for _ in 0..8 {
        sleep(Duration::from_millis(100));
        let lead = output.played() as f64 / 48_000.0 - start.elapsed().as_secs_f64();
        (furthest, nearest) = (furthest.max(lead), nearest.min(lead));
    }
    println!("  played leads the clock by {nearest:.3} to {furthest:.3} s");
    assert!(furthest < 0.15 && nearest > -0.1);
}

fn recreate_sink_b() {
    run(
        "pw-cli",
        &[
            "create-node",
            "adapter",
            "{ factory.name=support.null-audio-sink node.name=sink-b node.description=\"Sink B\" \
             media.class=Audio/Sink object.linger=true audio.position=[FL FR] \
             priority.session=1000 }",
        ],
    );
    until("sink-b is back", || {
        ids(Direction::Output).iter().any(|id| id == "sink-b")
    });
}

/// As a volume mixer does.
fn move_every_stream_of_ours_to(sink: &str) {
    use aaacord_pulse::protocol::{Command, MoveStreamParams, SinkInputInfoList};
    let server = aaacord_pulse::reachable().unwrap();
    let mut client = aaacord_pulse::Client::connect(&server).unwrap();
    let inputs: SinkInputInfoList = client.request(&Command::GetSinkInputInfoList).unwrap();
    let mut ours = 0;
    for input in inputs {
        if aaacord_pulse::is_own(&input.props) {
            ours += 1;
            let moved = client.ack(&Command::MoveSinkInput(MoveStreamParams {
                index: Some(input.index),
                device_index: None,
                device_name: Some(std::ffi::CString::new(sink).unwrap()),
            }));
            println!("  move refused: {}", moved.is_err());
        }
    }
    assert!(ours > 0, "our own stream is listed as ours");
}
