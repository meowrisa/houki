//! What the UI sees: deduplicated snapshots, meter levels, and the periodic poll behind
//! push to talk and speaking indicators.

use super::contract::{
    CallSnapshot, CallState, CallTarget, CallUpdate, Levels, Participant, Phase,
};
use super::engine::{State, now};
use aaacord_types::{Id, compare_ids};
use aaacord_voice::audio::MicMode;
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

/// How one participant is doing, from their voice state.
pub(super) struct Member {
    pub channel: Id,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
}

impl State {
    /// Whether anything has to be sampled. Never without a call or recording, or a test
    /// with meters on screen.
    pub fn wants_poll(&self) -> bool {
        let phase = self.calls.phase();
        phase == Some(Phase::Ready)
            || self.memos.recording()
            || self.meters && (phase == Some(Phase::WaitingForPeers) || self.test.is_some())
    }

    /// The key to poll: only in a call, unmuted and in push to talk. With background push to
    /// talk the poll decides. Otherwise key events open the microphone and the poll can only
    /// close it, in case the release never reached our window.
    fn talk_key(&self) -> Option<u16> {
        let gate = self.calls.gate()?;
        (gate.options.mode == MicMode::PushToTalk
            && gate.listen()
            && !gate.muted
            && (gate.holding || gate.options.background_ptt))
            .then(|| gate.options.talk_key.talk_virtual_key())
            .flatten()
    }

    pub fn poll(&mut self) {
        if let Some(key) = self.talk_key() {
            let down = self.deps.keys.down(key);
            let background = self.calls.gate().is_some_and(|g| g.options.background_ptt);
            if background || !down {
                let effects = self.calls.hold(down);
                self.apply(effects);
            }
        }
        if self.memos.ended() {
            self.finish_memo();
        }
        if let (Some(gate), Some(media)) = (self.calls.gate(), &self.media)
            && gate.options.mode == MicMode::VoiceActivity
            && gate.speak()
            && media.audio.level() >= u32::try_from(gate.options.threshold).unwrap_or(0)
        {
            let hold = u64::try_from(gate.options.release_ms).unwrap_or(0);
            self.voiced_until = Some(now() + Duration::from_millis(hold.max(1)));
        }
        self.hear_stream();
        self.levels();
    }

    fn levels(&mut self) {
        if !self.meters {
            return;
        }
        let audio = match (&self.media, &self.test) {
            (Some(media), _) => Some(&media.audio),
            (None, Some(test)) => Some(&test.audio),
            (None, None) => None,
        };
        let levels = match (audio, self.memos.level()) {
            (Some(audio), _) => {
                let mixer = audio.mixer().lock().unwrap_or_else(PoisonError::into_inner);
                let participants = self
                    .last
                    .call
                    .iter()
                    .flat_map(|call| &call.participants)
                    .filter(|p| p.id != self.self_id)
                    .map(|p| (p.id.clone(), mixer.level_for(&p.id)))
                    .collect();
                Levels {
                    microphone: audio.level(),
                    output: mixer.output_level(),
                    participants,
                }
            }
            (None, Some(microphone)) => Levels {
                microphone,
                ..Levels::default()
            },
            (None, None) => return,
        };
        self.metered = true;
        self.send(CallUpdate::Levels(levels));
    }

    /// One last empty reading, so no meter stays lit after its source is gone.
    pub fn clear_meters(&mut self) {
        if !self.meters {
            self.metered = false;
        } else if self.metered
            && self.media.is_none()
            && self.test.is_none()
            && !self.memos.recording()
        {
            self.metered = false;
            self.send(CallUpdate::Levels(Levels::default()));
        }
    }

    /// Our own microphone is open and passing sound.
    fn speaking(&self, time: Instant) -> bool {
        self.calls.gate().is_some_and(|gate| {
            gate.speak()
                && (gate.options.mode != MicMode::VoiceActivity
                    || self.voiced_until.is_some_and(|until| time < until))
        })
    }

    fn call_state(&self) -> Option<CallState> {
        let target = self.calls.target()?.clone();
        let gate = self.calls.gate()?;
        let phase = self.calls.phase()?;
        let time = now();
        let speaking = self.speaking(time);
        let guild: Id = match &target {
            CallTarget::Guild { guild, .. } => guild.clone(),
            _ => "".into(),
        };
        let mut participants = Vec::new();
        if let Some(channel) = target.channel() {
            let mut ids = self.calls.listeners(channel);
            ids.sort_by(|a, b| compare_ids(a, b));
            ids.dedup();
            participants = ids
                .into_iter()
                .map(|id| {
                    let member = self
                        .members
                        .get(&(guild.clone(), id.clone()))
                        .filter(|m| m.channel == *channel);
                    Participant {
                        speaking: if id == self.self_id {
                            speaking
                        } else {
                            phase == Phase::Ready
                                && self
                                    .media
                                    .as_ref()
                                    .is_some_and(|m| m.talkers.speaking(&id, time))
                        },
                        muted: member.is_some_and(|m| m.muted),
                        deafened: member.is_some_and(|m| m.deafened),
                        streaming: member.is_some_and(|m| m.streaming),
                        volume: self.settings.volumes.get(&id).copied().unwrap_or(100),
                        id,
                    }
                })
                .collect();
        }
        Some(CallState {
            phase,
            started_at: self.calls.started_at(),
            latency_ms: self.calls.latency_ms(),
            muted: gate.muted,
            deafened: gate.deafened,
            server_muted: gate.server_muted,
            server_deafened: gate.server_deafened,
            can_toggle_mic: self.calls.can_toggle_mic(),
            can_toggle_deafen: self.calls.can_toggle_deafen(),
            speaking,
            ringing_out: self.calls.ringing_out(),
            participants,
            target,
        })
    }

    /// Sends the state if it differs from the last one sent.
    pub fn publish(&mut self) {
        let (sharing, watching) = self.stream_states();
        let snapshot = CallSnapshot {
            call: self.call_state(),
            incoming: self.calls.incoming().cloned(),
            sharing,
            watching,
            previewing: self.streams.previewing(),
            testing_microphone: self.test.is_some(),
            recording_since: self.memos.since,
            playing_memo: self.playback.playing(),
        };
        if snapshot != *self.last {
            self.last = Arc::new(snapshot);
            self.send(CallUpdate::Snapshot(self.last.clone()));
        }
    }
}
