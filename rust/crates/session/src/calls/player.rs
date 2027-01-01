//! Notification sounds. The engine decides which one with [`aaacord_voice::cues::choose`];
//! a [`CuePlayer`] makes the noise.

use aaacord_voice::cues::{Clip, Sound};
use aaacord_voice::devices::{AudioDevices, AudioStream};
use std::sync::Arc;
use std::sync::mpsc::{self, RecvTimeoutError};
use std::time::{Duration, Instant};

/// Message alerts and previews stop here, however long the file.
pub const ALERT_LIMIT: Duration = Duration::from_secs(10);

/// Where call sounds stop: past the length of any CD-quality stereo file that can be
/// loaded, while a long low-rate one cannot take gigabytes once resampled.
pub const CALL_LIMIT: Duration = Duration::from_secs(5 * 60);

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
    limit: Duration,
}

impl DeviceCues {
    /// For call sounds, which play up to [`CALL_LIMIT`].
    pub fn new(devices: Arc<dyn AudioDevices>) -> Self {
        Self {
            devices,
            thread: None,
            output: String::new(),
            limit: CALL_LIMIT,
        }
    }

    /// Stops every sound after `limit` instead.
    pub fn limited(mut self, limit: Duration) -> Self {
        self.limit = limit;
        self
    }

    fn send(&mut self, message: Message) {
        let devices = &self.devices;
        let limit = self.limit;
        let sender = self.thread.get_or_insert_with(|| {
            let (sender, receiver) = mpsc::channel();
            let devices = devices.clone();
            // A thread that cannot start drops the receiver: sounds are then silent.
            let _ = std::thread::Builder::new()
                .name("aaacord-cues".into())
                .spawn(move || run(&*devices, limit, &receiver));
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

fn start(
    devices: &dyn AudioDevices,
    sound: &Sound,
    ring: bool,
    output: &str,
    limit: Duration,
) -> Option<Playing> {
    let clip = Clip::from_wave_capped(&sound.wav(), limit).ok()?;
    let length = clip.duration();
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

fn run(devices: &dyn AudioDevices, limit: Duration, messages: &mpsc::Receiver<Message>) {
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
                current = start(devices, &sound, ring, &output, limit);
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
