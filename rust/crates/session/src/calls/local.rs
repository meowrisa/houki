//! What needs no call: device listing, the microphone test and voice memos.

use super::contract::{CallUpdate, DeviceList};
use super::engine::{Report, State, TEST_LIMIT, now};
use aaacord_voice::audio::{AudioEngine, AudioGate, MicMode};
use aaacord_voice::devices::Direction;
use aaacord_voice::memo::{Memo, MemoError, MemoRecorder};
use std::time::Instant;

const TEST_FAILED: &str = "Test failed. Check device selection and microphone access.";

/// The microphone looped back to the speakers, outside any call. Nothing is sent.
pub(super) struct MicTest {
    pub audio: AudioEngine,
    pub sequence: u16,
    pub until: Instant,
}

#[derive(Default)]
pub(super) struct Memos {
    recorder: Option<MemoRecorder>,
    pub since: Option<Instant>,
    /// Bumped to discard a recording that is still being encoded.
    epoch: u64,
}

impl Memos {
    pub fn recording(&self) -> bool {
        self.recorder.is_some()
    }

    pub fn level(&self) -> Option<u32> {
        self.recorder.as_ref().map(MemoRecorder::level)
    }

    /// The limit was reached or the device went away.
    pub fn ended(&self) -> bool {
        self.recorder.as_ref().is_some_and(MemoRecorder::ended)
    }
}

impl State {
    pub fn list_devices(&mut self) {
        let list = |direction, current: &str| {
            self.deps
                .devices
                .endpoints(direction, current)
                .into_iter()
                // The system default is the empty id.
                .filter(|e| !e.id.is_empty())
                .map(|e| (e.id, e.label))
                .collect()
        };
        let devices = DeviceList {
            inputs: list(Direction::Input, &self.settings.voice.input),
            outputs: list(Direction::Output, &self.settings.voice.output),
        };
        self.send(CallUpdate::Devices(devices));
    }

    fn test_gate(&self) -> AudioGate {
        let mut options = self.settings.voice.clone();
        options.mode = MicMode::Open;
        AudioGate {
            ready: true,
            muted: false,
            ..AudioGate::new(options)
        }
    }

    pub fn test_microphone(&mut self, on: bool) {
        if !on {
            self.test = None;
            return;
        }
        if self.calls.target().is_some() {
            return self.fail("Leave voice before testing.");
        }
        if self.memos.recording() {
            return self.fail("Finish or cancel the voice memo first.");
        }
        if self.test.is_some() {
            return;
        }
        self.stop_memo();
        let mut audio = AudioEngine::new(self.deps.devices.clone());
        match audio.configure(self.test_gate()) {
            Ok(()) => {
                self.test = Some(MicTest {
                    audio,
                    sequence: 0,
                    until: now() + TEST_LIMIT,
                });
            }
            Err(_) => self.fail(TEST_FAILED),
        }
    }

    /// Device and slider changes apply to a running test.
    pub fn retune_test(&mut self) {
        let gate = self.test_gate();
        if let Some(test) = &mut self.test
            && test.audio.configure(gate).is_err()
        {
            self.test_failed();
        }
    }

    pub fn test_failed(&mut self) {
        self.test = None;
        self.fail(TEST_FAILED);
    }

    /// Refused during a call, as the C# client does.
    pub fn record_memo(&mut self) {
        if self.calls.target().is_some() {
            return self.fail("Leave voice before recording a separate memo.");
        }
        if self.memos.recording() {
            return;
        }
        self.test = None;
        self.stop_memo();
        let mut recorder = MemoRecorder::default();
        match recorder.start(&*self.deps.devices, &self.settings.voice.input) {
            Ok(()) => {
                self.memos.recorder = Some(recorder);
                self.memos.since = Some(now());
            }
            Err(_) => self.fail(if cfg!(windows) {
                "Could not start recording. Check the selected device and Windows microphone privacy."
            } else {
                "Could not start recording. Check the selected device."
            }),
        }
    }

    /// Closes the microphone at once and encodes beside the engine.
    pub fn finish_memo(&mut self) {
        let Some(mut recorder) = self.memos.recorder.take() else {
            return;
        };
        self.memos.since = None;
        let samples = recorder.stop();
        let epoch = self.memos.epoch;
        let report = self.report.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || Memo::encode(&samples))
                .await
                .unwrap_or(Err(MemoError::Encode));
            let _ = report.send(Report::Memo { epoch, result });
        });
    }

    pub fn cancel_memo(&mut self) {
        self.memos.recorder = None;
        self.memos.since = None;
        self.memos.epoch += 1;
    }

    pub fn memo_ready(&mut self, epoch: u64, result: Result<Memo, MemoError>) {
        if epoch != self.memos.epoch {
            return;
        }
        match result {
            Ok(memo) => self.send(CallUpdate::Memo {
                data: memo.bytes.into(),
                seconds: memo.seconds,
                waveform: memo.waveform.into(),
            }),
            Err(_) => self.fail("Could not prepare a memo. Record at least 0.2 seconds."),
        }
    }
}
