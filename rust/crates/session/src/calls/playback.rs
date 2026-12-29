//! Playing a finished voice memo through the chosen output, outside any call.

use super::engine::{Report, State};
use aaacord_voice::devices::AudioStream;
use aaacord_voice::memo::{Memo, MemoError};
use std::sync::Arc;

const PLAY_FAILED: &str = "Could not play this recording. Check the audio and output device.";

#[derive(Default)]
pub(super) struct Playback {
    /// Numbers requests, so a replaced or stopped one is ignored.
    id: u64,
    /// From the request until it ends or is stopped.
    playing: bool,
    stream: Option<Box<dyn AudioStream>>,
}

impl Playback {
    pub fn playing(&self) -> bool {
        self.playing
    }
}

pub(super) enum Played {
    Decoded(Result<Vec<i16>, MemoError>),
    Finished,
    Lost,
}

impl State {
    /// Replaces whatever is playing.
    pub fn play_memo(&mut self, data: Arc<[u8]>) {
        if self.calls.target().is_some() {
            return self.fail("Leave voice before playing a memo.");
        }
        if self.memos.recording() {
            return self.fail("Finish or cancel the voice memo first.");
        }
        self.stop_memo();
        self.test = None;
        self.playback.playing = true;
        let id = self.playback.id;
        let report = self.report.clone();
        tokio::spawn(async move {
            let decoded = tokio::task::spawn_blocking(move || Memo::decode(&data))
                .await
                .unwrap_or(Err(MemoError::Unsupported));
            let _ = report.send(Report::Playback {
                id,
                played: Played::Decoded(decoded),
            });
        });
    }

    pub fn stop_memo(&mut self) {
        self.playback.id += 1;
        self.playback.playing = false;
        self.playback.stream = None;
    }

    pub fn played(&mut self, id: u64, played: Played) {
        if id != self.playback.id {
            return;
        }
        match played {
            Played::Decoded(Ok(samples)) => self.start_playback(id, samples),
            Played::Decoded(Err(_)) | Played::Lost => {
                self.stop_memo();
                self.fail(PLAY_FAILED);
            }
            Played::Finished => self.stop_memo(),
        }
    }

    fn start_playback(&mut self, id: u64, samples: Vec<i16>) {
        let report = self.report.clone();
        let lost = self.report.clone();
        let mut position = 0;
        let mut finished = false;
        let opened = self.deps.devices.play(
            &self.settings.voice.output,
            Box::new(move |out| {
                let count = out.len().min(samples.len() - position);
                out[..count].copy_from_slice(&samples[position..position + count]);
                out[count..].fill(0);
                position += count;
                // Reported one buffer late, so the last one has been played.
                if count == 0 && !finished {
                    finished = true;
                    let _ = report.send(Report::Playback {
                        id,
                        played: Played::Finished,
                    });
                }
            }),
            Box::new(move || {
                let _ = lost.send(Report::Playback {
                    id,
                    played: Played::Lost,
                });
            }),
        );
        match opened {
            Ok(stream) => self.playback.stream = Some(stream),
            Err(_) => {
                self.stop_memo();
                self.fail(PLAY_FAILED);
            }
        }
    }
}
