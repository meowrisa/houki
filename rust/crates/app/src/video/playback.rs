//! The real [`Playback`]: `aaacord_video::Player` with its sound on an audio output
//! through [`MediaOutput`]. Nothing is opened until a player is asked to play, and the
//! output device only while there is something to hear.

use super::player::{Changed, Engine, OpenOptions, Playback, PlaybackStatus};
use aaacord_types::media::{MediaError, Picture};
use aaacord_video::{MediaSource, Player, PlayerOptions, SoundOutput};
use aaacord_voice::{
    devices::AudioDevices,
    output::{MediaOutput, OutputHandle},
};
use gpui::SharedString;
use std::{path::Path, rc::Rc, sync::Arc, time::Duration};

const UNAVAILABLE: &str = "Video unavailable.";

/// The player's sound sink over [`MediaOutput`].
struct Sink(MediaOutput);

impl SoundOutput for Sink {
    fn write(&mut self, samples: &[i16]) -> Result<usize, MediaError> {
        self.0
            .write(samples)
            .map_err(|error| MediaError(error.to_string().into()))
    }

    fn played(&self) -> u64 {
        self.0.played()
    }

    fn set_playing(&mut self, playing: bool) {
        self.0.set_playing(playing);
    }

    fn reset(&mut self) {
        self.0.reset();
    }
}

struct Native {
    devices: Arc<dyn AudioDevices>,
    device: String,
    player: Option<Player>,
    sound: Option<OutputHandle>,
    muted: bool,
    volume: f32,
}

impl Native {
    fn hush(&self) {
        if let Some(sound) = &self.sound {
            sound.set_silent(self.muted || self.volume <= 0.);
        }
    }
}

impl Playback for Native {
    fn open(
        &mut self,
        path: &Path,
        options: OpenOptions,
        changed: Changed,
    ) -> Result<(), SharedString> {
        self.muted = options.muted;
        self.volume = options.volume;
        let output = MediaOutput::new(self.devices.clone(), self.device.clone());
        self.sound = Some(output.handle());
        self.hush();
        let player = Player::open(
            MediaSource::File(path.to_path_buf()),
            PlayerOptions {
                looping: options.looping,
                muted: options.muted,
                volume: options.volume,
                ..PlayerOptions::default()
            },
            Some(Box::new(Sink(output))),
            move || changed(),
        )
        .map_err(|_| SharedString::from(UNAVAILABLE))?;
        self.player = Some(player);
        Ok(())
    }

    fn play(&mut self) {
        if let Some(player) = &self.player {
            player.play();
        }
    }

    fn pause(&mut self) {
        if let Some(player) = &self.player {
            player.pause();
        }
    }

    fn seek(&mut self, to: Duration) {
        if let Some(player) = &self.player {
            player.seek(to);
        }
    }

    fn set_looping(&mut self, looping: bool) {
        if let Some(player) = &self.player {
            player.set_looping(looping);
        }
    }

    fn set_volume(&mut self, volume: f32) {
        self.volume = volume;
        self.hush();
        if let Some(player) = &self.player {
            player.set_volume(volume);
        }
    }

    fn set_muted(&mut self, muted: bool) {
        self.muted = muted;
        self.hush();
        if let Some(player) = &self.player {
            player.set_muted(muted);
        }
    }

    fn set_visible(&mut self, visible: bool) {
        if let Some(player) = &self.player {
            player.set_visible(visible);
        }
    }

    fn status(&self) -> PlaybackStatus {
        let Some(player) = &self.player else {
            return PlaybackStatus::default();
        };
        let status = player.status();
        PlaybackStatus {
            ready: status.ready,
            playing: status.playing,
            buffering: status.buffering,
            ended: status.ended,
            has_audio: status.has_audio,
            duration: status.duration,
            position: status.position,
            // The player's messages carry at most a Windows error code.
            error: status
                .error
                .map(|error| SharedString::from(error.0.to_string())),
        }
    }

    fn take_picture(&mut self) -> Option<Picture> {
        self.player.as_ref()?.take_picture()
    }
}

/// Players that sound on `output` (an endpoint id, empty for the system default) of
/// `devices`. Making the engine or a player opens nothing.
pub fn playback_engine(devices: Arc<dyn AudioDevices>, output: impl Into<String>) -> Engine {
    let device = output.into();
    Rc::new(move || {
        Box::new(Native {
            devices: devices.clone(),
            device: device.clone(),
            player: None,
            sound: None,
            muted: false,
            volume: 1.,
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_voice::devices::fake::FakeDevices;
    use std::sync::mpsc;

    fn options() -> OpenOptions {
        OpenOptions {
            looping: false,
            muted: false,
            volume: 1.,
        }
    }

    #[test]
    fn nothing_is_opened_before_a_file_is_and_a_bad_file_is_an_error_not_a_sound() {
        let devices = FakeDevices::new();
        let engine = playback_engine(Arc::new(devices.clone()), "");
        let mut player = engine();
        assert_eq!(player.status(), PlaybackStatus::default());
        player.play();
        player.set_muted(true);
        player.set_volume(0.5);
        player.set_visible(false);
        assert!(player.take_picture().is_none());

        let path = std::env::temp_dir().join(format!("aaacord-playback-{}", std::process::id()));
        // The right first bytes for the system parser, and nothing behind them.
        std::fs::write(&path, b"\0\0\0\x18ftypmp42 not a video").unwrap();
        let (send, changes) = mpsc::channel();
        player
            .open(
                &path,
                options(),
                Arc::new(move || {
                    let _ = send.send(());
                }),
            )
            .unwrap();
        player.play();
        while player.status().error.is_none() {
            changes
                .recv_timeout(Duration::from_secs(20))
                .expect("the player reports its failure");
        }
        assert_eq!(devices.output(), None, "no sound device for no sound");
        drop(player);
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn the_sink_reports_device_trouble_as_a_media_error() {
        let devices = FakeDevices::new();
        devices.unplug("gone");
        let mut sink = Sink(MediaOutput::new(Arc::new(devices), "gone"));
        sink.set_playing(true);
        assert!(sink.write(&[0; 4]).is_err());
        sink.reset();
        assert_eq!(sink.played(), 0);
    }
}
