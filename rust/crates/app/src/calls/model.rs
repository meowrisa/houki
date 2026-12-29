//! Wording, limits and layout rules shared by the call views; nothing here sends anything.

use super::CallCenter;
use crate::{face, store::Store};
use aaacord_session::calls::contract::{CallSnapshot, CallState, Participant, Phase};
use aaacord_state::settings::{MicMode, VoiceOptions};
use aaacord_types::{Id, Text};
use gpui::SharedString;
use std::time::Duration;

/// Why call controls are disabled, or `None` while an engine is connected.
pub fn unavailable_reason(store: &Store, center: &CallCenter) -> Option<&'static str> {
    if center.available() {
        None
    } else if store.workspace().is_demo() {
        Some("Voice is unavailable in the demo.")
    } else {
        Some("Voice is unavailable until you sign in.")
    }
}

/// `Call.Joined`: connected to the voice server, with or without peers to talk to.
pub fn joined(phase: Phase) -> bool {
    matches!(
        phase,
        Phase::WaitingForPeers | Phase::Ready | Phase::Resuming
    )
}

/// Human-readable label for how the microphone is opened.
pub fn action_text(options: &VoiceOptions) -> String {
    match options.mode {
        MicMode::PushToTalk => format!("Hold {} to talk", options.talk_key.name()),
        MicMode::VoiceActivity => "Voice activity".into(),
        MicMode::Open => "Open mic".into(),
    }
}

/// The one-line state of a call. Order matters: it is the order of the C# call bar.
pub fn state_text(call: &CallState, options: &VoiceOptions) -> String {
    let fixed = match call.phase {
        Phase::Resuming => "Reconnecting muted…",
        Phase::Joining | Phase::Connecting if call.muted => "Joining muted…",
        Phase::Joining | Phase::Connecting => "Joining…",
        _ if call.ringing_out => "Ringing…",
        Phase::WaitingForPeers => "Waiting for others",
        _ if call.server_deafened => "Server deafened",
        _ if call.deafened => "Deafened",
        _ if call.server_muted => "Listen only",
        _ if call.muted => "Muted",
        _ if call.speaking => "Speaking",
        _ => return action_text(options),
    };
    fixed.into()
}

/// The mixer's footer words its states a little differently.
pub fn mixer_state_text(call: &CallState, options: &VoiceOptions) -> String {
    let fixed = match call.phase {
        Phase::Resuming => "Reconnecting muted…",
        Phase::Joining | Phase::Connecting => "Connecting…",
        Phase::WaitingForPeers => "Waiting for others…",
        _ if call.server_deafened => "Server deafened",
        _ if call.deafened => "Deafened",
        _ if call.server_muted => "Listen only",
        _ if call.muted => "Microphone off",
        _ if call.speaking => "Speaking",
        _ => {
            return match options.mode {
                MicMode::PushToTalk => format!("Hold {} to talk", options.talk_key.name()),
                MicMode::VoiceActivity => "Below gate".into(),
                MicMode::Open => "Mic on".into(),
            };
        }
    };
    fixed.into()
}

/// `mm:ss`, or `h:mm:ss` past an hour.
pub fn clock(elapsed: Duration) -> String {
    let seconds = elapsed.as_secs();
    let (hours, minutes, seconds) = (seconds / 3600, seconds / 60 % 60, seconds % 60);
    if hours > 0 {
        format!("{hours}:{minutes:02}:{seconds:02}")
    } else {
        format!("{minutes:02}:{seconds:02}")
    }
}

/// A gain or volume percentage in decibels, as the mixer labels it.
pub fn db(percent: i32) -> String {
    if percent <= 0 {
        return "−∞ dB".into();
    }
    let value = 20. * (f64::from(percent) / 100.).log10();
    let rounded = (value * 10.).round() / 10.;
    if rounded > 0. {
        format!("+{rounded:.1} dB")
    } else if rounded < 0. {
        format!("{rounded:.1} dB")
    } else {
        "0.0 dB".into()
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct StageFit {
    pub columns: usize,
    pub tile_height: f32,
    /// Height of the scrolling tile area.
    pub height: f32,
}

/// `FitStage`: how many tiles go across, how tall they are and how much room they get.
pub fn stage_fit(count: usize, width: f32, window_height: f32) -> StageFit {
    let count = count.max(1);
    let columns = (((width - 18.) / 178.) as i64).clamp(1, count.min(5) as i64) as usize;
    let rows = count.div_ceil(columns);
    let columns = count.div_ceil(rows);
    let max = (window_height * 0.42 - 20.)
        .min(window_height - 336.)
        .clamp(94., 600.);
    let tile_height = ((max - 5.) / rows as f32).floor().clamp(84., 160.);
    StageFit {
        columns,
        tile_height,
        height: max.min(rows as f32 * tile_height + 5.),
    }
}

/// One person shown on a strip, stage or mixer.
#[derive(Clone, Debug, PartialEq)]
pub struct Person {
    pub id: Id,
    pub name: Text,
    pub me: bool,
    pub muted: bool,
    pub deafened: bool,
    pub streaming: bool,
    /// Heard or sending now; never set for a muted or deafened person.
    pub speaking: bool,
    /// The account's picture; see [`crate::face`].
    pub face: Option<SharedString>,
}

impl Person {
    /// The accessible name: everything the marks on the row say.
    pub fn describe(&self) -> String {
        let mut text = self.name.to_string();
        if self.deafened {
            text.push_str(", deafened");
        } else if self.muted {
            text.push_str(", muted");
        }
        if self.streaming {
            text.push_str(", live");
        }
        if self.speaking {
            text.push_str(", speaking");
        }
        text
    }
}

/// The best name the workspace has for a user in a channel.
pub fn name_of(store: &Store, channel: Option<&str>, user: &str) -> Text {
    let workspace = store.workspace();
    let room = channel.and_then(|id| workspace.room(id));
    if let Some(room) = room {
        if let Some(found) = room.listeners.get(user).filter(|v| !v.name.is_empty()) {
            return found.name.clone();
        }
        if let Some(member) = workspace
            .group(&room.group_id)
            .and_then(|group| group.member(user))
        {
            return member.display().clone();
        }
        if let Some(member) = room.channel.recipients.iter().find(|m| &*m.id == user) {
            return member.display().clone();
        }
    }
    if user == &**workspace.id() && !workspace.user.is_empty() {
        return workspace.user.clone();
    }
    "Unknown user".into()
}

/// The picture of a user in a channel, from the call's own list or what is cached.
fn face_of(store: &Store, channel: Option<&str>, user: &str) -> Option<SharedString> {
    let room = channel.and_then(|id| store.workspace().room(id));
    let guild = room.and_then(|room| room.channel.guild_id.as_deref());
    room.and_then(|room| {
        let person = room.listeners.get(user)?;
        guild
            .and_then(|guild| face::in_server(guild, user, person.guild_avatar.as_deref()?))
            .or_else(|| face::account(user, person.avatar.as_deref()?))
    })
    .or_else(|| store.face(guild, user))
}

/// Who is in the call, ourselves first. The engine's list decides who and in what state;
/// the workspace supplies names.
pub fn call_people(store: &Store, center: &CallCenter, call: &CallState) -> Vec<Person> {
    let channel = call.target.channel().map(|id| &**id);
    let me = center.self_id();
    let snapshot = center.snapshot();
    let person = |p: &Participant| {
        let own = &p.id == me;
        let muted = if own {
            call.muted || call.server_muted
        } else {
            p.muted
        };
        let deafened = if own {
            call.deafened || call.server_deafened
        } else {
            p.deafened
        };
        Person {
            id: p.id.clone(),
            name: name_of(store, channel, &p.id),
            me: own,
            muted,
            deafened,
            streaming: if own {
                snapshot.sharing.is_some()
            } else {
                p.streaming
            },
            speaking: if own { call.speaking } else { p.speaking } && !muted && !deafened,
            face: face_of(store, channel, &p.id),
        }
    };
    let mut people: Vec<Person> = call.participants.iter().map(person).collect();
    match people.iter().position(|p| p.me) {
        Some(at) => people[..=at].rotate_right(1),
        None if joined(call.phase) && !me.is_empty() => {
            let mut own = person(&Participant {
                id: me.clone(),
                speaking: call.speaking,
                muted: call.muted,
                deafened: call.deafened,
                streaming: false,
                volume: 100,
            });
            if let Some(name) = Some(store.workspace().user.clone()).filter(|n| !n.is_empty()) {
                own.name = name;
            }
            people.insert(0, own);
        }
        None => {}
    }
    people
}

/// Who the gateway says is in a channel we have not joined.
pub fn lobby_people(store: &Store, channel: &str) -> Vec<Person> {
    let Some(room) = store.workspace().room(channel) else {
        return Vec::new();
    };
    room.listeners
        .values()
        .map(|v| Person {
            id: v.id.clone(),
            name: name_of(store, Some(channel), &v.id),
            me: &v.id == store.workspace().id(),
            muted: v.muted,
            deafened: v.deafened,
            streaming: v.streaming,
            speaking: false,
            face: face_of(store, Some(channel), &v.id),
        })
        .collect()
}

/// The call, when it belongs to `channel`.
pub fn call_in<'a>(snapshot: &'a CallSnapshot, channel: &str) -> Option<&'a CallState> {
    snapshot
        .call
        .as_ref()
        .filter(|c| c.target.channel().is_some_and(|id| &**id == channel))
}

/// The room's name, or what kind of call it is.
pub fn call_title(store: &Store, call: &CallState) -> Text {
    match call.target.channel() {
        None => "Local echo".into(),
        Some(id) => store
            .workspace()
            .room(id)
            .map(|room| room.channel.name.clone())
            .filter(|name| !name.is_empty())
            .unwrap_or_else(|| "Voice".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_session::calls::contract::CallTarget;
    use aaacord_state::shortcuts::Key;

    fn call(phase: Phase) -> CallState {
        CallState {
            target: CallTarget::Local,
            phase,
            started_at: None,
            latency_ms: None,
            muted: false,
            deafened: false,
            server_muted: false,
            server_deafened: false,
            can_toggle_mic: true,
            can_toggle_deafen: true,
            speaking: false,
            ringing_out: false,
            participants: Vec::new(),
        }
    }

    #[test]
    fn state_words_follow_the_csharp_order() {
        let options = VoiceOptions::default();
        let text = |c: &CallState| state_text(c, &options);
        let mut c = call(Phase::Joining);
        assert_eq!(text(&c), "Joining…");
        c.muted = true;
        assert_eq!(text(&c), "Joining muted…");
        c.phase = Phase::Resuming;
        assert_eq!(text(&c), "Reconnecting muted…");
        c.phase = Phase::WaitingForPeers;
        assert_eq!(text(&c), "Waiting for others");
        c.ringing_out = true;
        assert_eq!(text(&c), "Ringing…");
        c.ringing_out = false;
        c.phase = Phase::Ready;
        assert_eq!(text(&c), "Muted");
        c.server_muted = true;
        assert_eq!(text(&c), "Listen only");
        c.deafened = true;
        assert_eq!(text(&c), "Deafened");
        c.server_deafened = true;
        assert_eq!(text(&c), "Server deafened");
        let mut c = call(Phase::Ready);
        assert_eq!(text(&c), "Hold F8 to talk");
        c.speaking = true;
        assert_eq!(text(&c), "Speaking");
        let open = VoiceOptions {
            mode: MicMode::Open,
            ..VoiceOptions::default()
        };
        assert_eq!(state_text(&call(Phase::Ready), &open), "Open mic");
        let held = VoiceOptions {
            talk_key: Key::LEFT_CTRL,
            ..VoiceOptions::default()
        };
        assert_eq!(action_text(&held), "Hold LeftCtrl to talk");
    }

    #[test]
    fn durations_and_decibels_format_like_the_mixer() {
        assert_eq!(clock(Duration::from_secs(5)), "00:05");
        assert_eq!(clock(Duration::from_secs(754)), "12:34");
        assert_eq!(clock(Duration::from_secs(3723)), "1:02:03");
        assert_eq!(db(0), "−∞ dB");
        assert_eq!(db(100), "0.0 dB");
        assert_eq!(db(200), "+6.0 dB");
        assert_eq!(db(90), "-0.9 dB");
        assert_eq!(db(3), "-30.5 dB");
    }

    #[test]
    fn the_stage_fits_like_fitstage() {
        // Five people in the reference window: three across, two down.
        let fit = stage_fit(5, 800., 754.);
        assert_eq!((fit.columns, fit.tile_height), (3, 145.));
        assert_eq!(fit.height, 295.);
        // Never more than five across.
        assert_eq!(stage_fit(12, 3000., 1400.).columns, 4);
        assert_eq!(stage_fit(5, 3000., 1400.).columns, 5);
        // A narrow or short window keeps the floors.
        let small = stage_fit(9, 120., 300.);
        assert_eq!(
            (small.columns, small.tile_height, small.height),
            (1, 84., 94.)
        );
        let one = stage_fit(1, 900., 1200.);
        assert_eq!((one.columns, one.tile_height), (1, 160.));
        assert_eq!(one.height, 165.);
    }
}
