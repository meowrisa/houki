//! Notification sounds. The engine decides which one with [`aaacord_voice::cues::choose`];
//! a [`CuePlayer`] makes the noise.

use aaacord_voice::cues::{Clip, Sound, Source, parse_wave, scale_wave, wave};
use aaacord_voice::devices::{AudioDevices, AudioStream};
use std::io::Read as _;
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Largest custom sound file read.
const MAX_FILE: u64 = 32 * 1024 * 1024;

/// One sound at a time, as Windows `SoundPlayer` behaves. Both calls return at once.
pub trait CuePlayer: Send {
    /// `ring` marks the call ringtones, which [`CuePlayer::stop_ring`] may cut short.
    fn play(&mut self, sound: Sound, ring: bool);
    fn stop_ring(&mut self);
    /// The output device chosen for voice, empty for the system default. Applies to the
    /// sounds played after it.
    fn set_output(&mut self, _device: &str) {}
}

enum Message {
    Play(Sound, bool, String),
    StopRing,
}

/// Plays on the chosen output from a thread of its own, which sleeps between sounds and
/// closes the device after each one. A sound that cannot play is silent.
pub struct DeviceCues {
    devices: Arc<dyn AudioDevices>,
    thread: Option<mpsc::Sender<Message>>,
    output: String,
}

impl DeviceCues {
    pub fn new(devices: Arc<dyn AudioDevices>) -> Self {
        Self {
            devices,
            thread: None,
            output: String::new(),
        }
    }

    fn send(&mut self, message: Message) {
        let devices = &self.devices;
        let sender = self.thread.get_or_insert_with(|| {
            let (sender, receiver) = mpsc::channel();
            let devices = devices.clone();
            // A thread that cannot start drops the receiver: sounds are then silent.
            let _ = std::thread::Builder::new()
                .name("aaacord-cues".into())
                .spawn(move || run(&*devices, &receiver));
            sender
        });
        let _ = sender.send(message);
    }
}

impl CuePlayer for DeviceCues {
    fn play(&mut self, sound: Sound, ring: bool) {
        self.send(Message::Play(sound, ring, self.output.clone()));
    }

    fn set_output(&mut self, device: &str) {
        device.clone_into(&mut self.output);
    }

    fn stop_ring(&mut self) {
        if self.thread.is_some() {
            self.send(Message::StopRing);
        }
    }
}

struct Playing {
    _stream: Box<dyn AudioStream>,
    until: Instant,
    ring: bool,
}

fn load(sound: &Sound) -> Option<(Clip, Duration)> {
    let volume = i32::from(sound.volume);
    let bytes = match &sound.source {
        Source::Builtin(cue) => wave(*cue, volume),
        Source::File(path) => {
            let mut bytes = Vec::new();
            std::fs::File::open(path)
                .ok()?
                .take(MAX_FILE + 1)
                .read_to_end(&mut bytes)
                .ok()?;
            if bytes.len() as u64 > MAX_FILE {
                return None;
            }
            scale_wave(&bytes, volume).into_owned()
        }
    };
    let pcm = parse_wave(&bytes).ok()?;
    let frames = pcm.samples.len() as u64 / u64::from(pcm.channels.max(1));
    let length = Duration::from_millis(frames * 1000 / u64::from(pcm.rate.max(1)));
    Some((Clip::from_wave(&bytes).ok()?, length))
}

fn start(devices: &dyn AudioDevices, sound: &Sound, ring: bool, output: &str) -> Option<Playing> {
    let (clip, length) = load(sound)?;
    let open = |id: &str| {
        let mut clip = clip.clone();
        devices.play(
            id,
            Box::new(move |out| {
                clip.fill(out);
            }),
            Box::new(|| {}),
        )
    };
    // A chosen device that is gone falls back to the default one.
    let stream = open(output)
        .or_else(|error| {
            if output.is_empty() {
                Err(error)
            } else {
                open("")
            }
        })
        .ok()?;
    Some(Playing {
        _stream: stream,
        // Room for the device buffer to drain.
        until: Instant::now() + length + Duration::from_millis(150),
        ring,
    })
}

fn run(devices: &dyn AudioDevices, messages: &mpsc::Receiver<Message>) {
    let mut current: Option<Playing> = None;
    loop {
        let message = match &current {
            Some(playing) => {
                match messages.recv_timeout(playing.until.saturating_duration_since(Instant::now()))
                {
                    Ok(message) => message,
                    Err(RecvTimeoutError::Timeout) => {
                        current = None;
                        continue;
                    }
                    Err(RecvTimeoutError::Disconnected) => break,
                }
            }
            None => match messages.recv() {
                Ok(message) => message,
                Err(_) => break,
            },
        };
        match message {
            Message::Play(sound, ring, output) => {
                // The old device closes before the next one opens.
                drop(current.take());
                current = start(devices, &sound, ring, &output);
            }
            Message::StopRing => {
                if current.as_ref().is_some_and(|p| p.ring) {
                    current = None;
                }
            }
        }
    }
    // The engine is gone; let the leave sound finish.
    if let Some(playing) = current.filter(|p| !p.ring) {
        std::thread::sleep(playing.until.saturating_duration_since(Instant::now()));
    }
}
