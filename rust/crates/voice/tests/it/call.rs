//! Offline call lifecycle checks.

use aaacord_types::{GatewayEvent, Id};
use aaacord_voice::audio::{AudioGate, MicMode, VoiceOptions};
use aaacord_voice::call::{
    CallError, CallEvent, CallTarget, Calls, DM_GROUP, Effect, JOIN_TIMEOUT, Phase, RING_INTERVAL,
    RING_TIMEOUT, StartOptions,
};
use aaacord_voice::cues::Cue;
use aaacord_voice::gateway::{Status, VoiceStateRequest};
use serde_json::{Value, json};
use std::collections::HashSet;
use std::sync::Arc;
use std::time::{Duration, Instant};

use Cue::{Incoming, Join, Leave, Outgoing};

#[derive(Default)]
struct Log {
    cues: Vec<Cue>,
    rings: Vec<String>,
    declines: Vec<String>,
    states: Vec<VoiceStateRequest>,
    connects: Vec<String>,
    disconnects: usize,
    events: Vec<CallEvent>,
    audio: Option<AudioGate>,
}

struct Harness {
    calls: Calls,
    now: Instant,
    log: Log,
}

const MUTED: StartOptions = StartOptions {
    can_speak: true,
    muted: true,
    deafened: false,
    watch: false,
};

fn dm(channel: &str) -> CallTarget {
    CallTarget::Private {
        channel: channel.into(),
    }
}

impl Harness {
    fn new() -> Self {
        let now = Instant::now();
        let mut calls = Calls::new("101".into(), VoiceOptions::default());
        calls.set_private_channel("111".into(), false);
        calls.set_private_channel("222".into(), true);
        calls.set_private_channel("333".into(), false);
        let mut harness = Self {
            calls,
            now,
            log: Log::default(),
        };
        let effects = harness.calls.set_live(true, now);
        harness.apply(effects);
        harness
    }

    fn apply(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            let log = &mut self.log;
            match effect {
                Effect::Cue { cue, .. } => log.cues.push(cue),
                Effect::Ring { channel } => log.rings.push(channel.to_string()),
                Effect::StopRinging { channel } => log.declines.push(channel.to_string()),
                Effect::VoiceState(request) => log.states.push(request),
                Effect::Connect(credentials) => log.connects.push(credentials.token.to_string()),
                Effect::Disconnect => log.disconnects += 1,
                Effect::Event(event) => log.events.push(event),
                Effect::Audio(gate) => log.audio = Some(gate),
                Effect::Restrictions { .. } | Effect::StopRingSound | Effect::EndStreams => {}
            }
        }
    }

    fn event(&mut self, kind: &str, data: Value) {
        let event = GatewayEvent {
            kind: kind.into(),
            data: Arc::new(data),
        };
        let effects = self.calls.gateway(&event, self.now);
        self.apply(effects);
    }

    fn start(&mut self, target: CallTarget, options: StartOptions) {
        let effects = self.calls.start(target, options, self.now).unwrap();
        self.apply(effects);
    }

    fn answer(&mut self, channel: &str) {
        let effects = self.calls.answer(channel, MUTED, self.now).unwrap();
        self.apply(effects);
    }

    fn leave(&mut self) {
        let effects = self.calls.leave(self.now);
        self.apply(effects);
    }

    fn tick(&mut self, after: Duration) {
        self.now += after;
        let effects = self.calls.tick(self.now);
        self.apply(effects);
    }

    fn status(&mut self, connected: bool, ready: bool, resuming: bool) {
        let status = Status {
            connected,
            ready,
            resuming,
            ..Status::default()
        };
        let effects = self.calls.transport(status, self.now);
        self.apply(effects);
    }

    fn self_state(&mut self, channel: Option<&str>, session: &str) {
        self.event(
            "VOICE_STATE_UPDATE",
            json!({ "channel_id": channel, "user_id": "101", "session_id": session }),
        );
    }

    fn peer(&mut self, user: &str, channel: Option<&str>) {
        self.event(
            "VOICE_STATE_UPDATE",
            json!({ "channel_id": channel, "user_id": user }),
        );
    }

    fn server(&mut self, channel: &str) {
        self.event(
            "VOICE_SERVER_UPDATE",
            json!({ "channel_id": channel, "endpoint": "voice.discord.media", "token": format!("tok-{channel}") }),
        );
    }

    /// Both join events, then the transport connects.
    fn connect(&mut self, channel: &str) {
        self.self_state(Some(channel), &format!("sess-{channel}"));
        self.server(channel);
        assert_eq!(self.log.connects.last().unwrap(), &format!("tok-{channel}"));
        self.status(true, false, false);
    }

    /// The other side rings us.
    fn ringing(&mut self, channel: &str, caller: &str) {
        self.event(
            "CALL_CREATE",
            json!({ "channel_id": channel, "ringing": ["101"], "voice_states": [{ "user_id": caller, "channel_id": channel }] }),
        );
    }

    fn call(&mut self, kind: &str, channel: &str, ringing: &[&str], users: &[&str]) {
        let states: Vec<Value> = users
            .iter()
            .map(|u| json!({ "user_id": u, "channel_id": channel }))
            .collect();
        self.event(
            kind,
            json!({ "channel_id": channel, "ringing": ringing, "voice_states": states }),
        );
    }

    fn delete(&mut self, channel: &str) {
        self.event("CALL_DELETE", json!({ "channel_id": channel }));
    }

    fn take_cues(&mut self) -> Vec<Cue> {
        std::mem::take(&mut self.log.cues)
    }

    fn in_call(&self) -> bool {
        self.calls.target().is_some()
    }
}

#[test]
fn outgoing_call_rings_once_and_ends_on_hangup() {
    let mut h = Harness::new();
    h.start(dm("111"), MUTED);
    assert_eq!(h.calls.phase(), Some(Phase::Joining));
    let join = &h.log.states[0];
    assert!(join.guild.is_none() && join.self_mute && !join.self_deaf);
    assert_eq!(join.channel.as_deref(), Some("111"));
    assert!(h.calls.can_toggle_mic() && !h.calls.can_toggle_deafen());

    h.self_state(Some("111"), "sess-111");
    assert!(h.log.connects.is_empty(), "voice state alone");
    h.server("222");
    assert!(h.log.connects.is_empty() && h.in_call(), "unrelated server");
    h.server("111");
    assert_eq!(h.log.connects, ["tok-111"]);
    assert_eq!(h.calls.phase(), Some(Phase::Connecting));
    h.status(true, false, false);
    assert_eq!(h.calls.phase(), Some(Phase::WaitingForPeers));
    assert_eq!(h.log.rings, ["111"]);
    assert_eq!(h.take_cues(), [Join, Outgoing]);
    assert!(
        h.log
            .events
            .contains(&CallEvent::WaitingForPeers { lost: false })
    );

    h.server("111");
    h.self_state(Some("111"), "sess-111");
    h.call("CALL_CREATE", "111", &["101"], &["101"]);
    h.call("CALL_UPDATE", "111", &["101"], &["101"]);
    h.status(true, false, false);
    assert!(h.in_call() && h.log.rings.len() == 1 && h.log.cues.is_empty());
    assert!(h.calls.ringing_out());

    h.peer("102", Some("111"));
    assert!(!h.calls.ringing_out());
    assert_eq!(h.take_cues(), [Join]);
    h.status(true, true, false);
    assert_eq!(h.calls.phase(), Some(Phase::Ready));

    // Unrelated rooms and stale sessions leave the call alone.
    h.call("CALL_CREATE", "222", &[], &["103"]);
    h.delete("222");
    h.peer("104", Some("333"));
    h.peer("104", None);
    h.self_state(None, "sess-222");
    h.self_state(None, "");
    h.server("222");
    assert!(h.in_call() && h.log.cues.is_empty());
    assert!(h.calls.listeners("111").contains(&Id::from("101")));

    h.peer("102", None);
    assert!(!h.in_call());
    assert_eq!(h.take_cues(), [Leave]);
    let leave = h.log.states.last().unwrap();
    assert!(leave.channel.is_none() && leave.self_mute && leave.self_deaf);
    assert_eq!(h.log.disconnects, 1);
    let audio = h.log.audio.as_ref().unwrap();
    assert!(!audio.ready && audio.muted);
}

#[test]
fn answering_never_dials_and_declining_opens_nothing() {
    let mut h = Harness::new();
    h.ringing("111", "102");
    assert_eq!(h.calls.incoming().map(|c| &**c), Some("111"));
    assert_eq!(h.take_cues(), [Incoming]);
    assert!(!h.in_call() && h.log.audio.is_none());
    h.answer("111");
    assert!(h.calls.incoming().is_none());
    h.connect("111");
    assert!(h.log.rings.is_empty());
    assert_eq!(h.take_cues(), [Join]);
    h.peer("102", None);
    assert!(!h.in_call());
    assert_eq!(h.take_cues(), [Leave]);
    h.self_state(None, "sess-111");
    h.delete("111");

    h.ringing("111", "102");
    h.ringing("111", "102");
    h.call("CALL_UPDATE", "111", &["101"], &["102"]);
    assert_eq!(h.take_cues(), [Incoming], "duplicates are quiet");
    let effects = h.calls.decline("111", h.now);
    h.apply(effects);
    assert_eq!(h.log.declines, ["111"]);
    assert!(h.calls.incoming().is_none() && h.calls.next_tick().is_none());
    h.tick(RING_INTERVAL);
    h.call("CALL_UPDATE", "111", &[], &["102"]);
    assert!(h.log.cues.is_empty() && !h.in_call());
    // A second ring can still be answered.
    h.call("CALL_UPDATE", "111", &["101"], &["102"]);
    assert_eq!(h.take_cues(), [Incoming]);
}

#[test]
fn rings_repeat_then_time_out() {
    let mut h = Harness::new();
    h.ringing("111", "102");
    for _ in 0..9 {
        h.tick(RING_INTERVAL);
    }
    assert_eq!(h.take_cues(), [Incoming; 10]);
    h.tick(RING_INTERVAL);
    assert!(h.log.cues.is_empty() && h.calls.incoming().is_none());
    assert!(h.calls.next_tick().is_none() && !h.in_call());

    let mut h = Harness::new();
    h.start(dm("111"), MUTED);
    h.connect("111");
    assert_eq!(h.take_cues(), [Join, Outgoing]);
    h.tick(RING_INTERVAL);
    assert_eq!(h.take_cues(), [Outgoing]);
    h.tick(RING_TIMEOUT);
    assert!(h.log.cues.is_empty() && !h.calls.ringing_out() && h.in_call());
    h.peer("102", Some("111"));
    assert_eq!(h.take_cues(), [Join]);
    assert_eq!(h.log.rings.len(), 1);
}

#[test]
fn group_calls_join_quietly_and_outlive_their_members() {
    let mut h = Harness::new();
    h.call("CALL_CREATE", "222", &[], &["102", "103"]);
    assert!(h.log.cues.is_empty() && h.calls.has_call("222"));
    h.start(dm("222"), MUTED);
    h.connect("222");
    assert!(h.log.rings.is_empty());
    assert_eq!(h.take_cues(), [Join]);
    h.peer("102", None);
    h.peer("103", None);
    h.call("CALL_UPDATE", "222", &[], &[]);
    assert!(h.in_call());
    h.leave();
    assert_eq!(h.take_cues(), [Leave, Leave, Leave]);

    let mut h = Harness::new();
    h.start(dm("222"), MUTED);
    h.connect("222");
    assert_eq!(h.log.rings, ["222"], "a new group call rings");
    h.call("CALL_CREATE", "222", &[], &["102"]);
    assert!(!h.calls.ringing_out());
}

#[test]
fn cancelling_before_connection_is_silent() {
    let mut h = Harness::new();
    h.start(dm("111"), MUTED);
    h.leave();
    assert!(h.log.cues.is_empty() && h.log.rings.is_empty() && !h.in_call());
    assert!(h.log.states.last().unwrap().channel.is_none());
    h.server("111");
    h.self_state(Some("111"), "sess-canceled");
    h.self_state(None, "sess-canceled");
    assert!(!h.in_call() && h.log.cues.is_empty() && !h.calls.has_call("111"));

    h.start(dm("111"), MUTED);
    h.self_state(None, "sess-canceled");
    assert!(h.in_call(), "a stale leave does not cancel the new join");
    h.connect("111");
    assert_eq!(h.take_cues(), [Join, Outgoing]);
    h.delete("111");
    assert!(!h.in_call() && h.log.cues == [Leave]);
}

#[test]
fn a_call_update_without_the_peer_ends_a_one_to_one_call() {
    let mut h = Harness::new();
    h.start(dm("111"), MUTED);
    h.connect("111");
    h.call("CALL_UPDATE", "111", &[], &["102"]);
    assert!(!h.calls.ringing_out());
    h.take_cues();
    h.call("CALL_UPDATE", "111", &[], &[]);
    assert!(!h.in_call());
    assert_eq!(h.take_cues(), [Leave]);
}

#[test]
fn resume_is_silent_muted_and_never_redials() {
    let mut h = Harness::new();
    h.start(
        dm("111"),
        StartOptions {
            muted: false,
            ..MUTED
        },
    );
    h.connect("111");
    h.peer("102", Some("111"));
    h.status(true, true, false);
    assert!(!h.calls.gate().unwrap().muted);
    h.take_cues();

    h.status(false, false, true);
    assert_eq!(h.calls.phase(), Some(Phase::Resuming));
    assert!(!h.calls.can_toggle_mic() && !h.calls.can_toggle_deafen());
    assert!(h.log.events.contains(&CallEvent::Reconnecting));
    assert!(h.calls.gate().unwrap().muted);
    h.status(true, true, false);
    assert_eq!(h.calls.phase(), Some(Phase::Ready));
    assert!(h.calls.gate().unwrap().muted, "stays muted");
    assert!(h.log.cues.is_empty() && h.log.rings.len() == 1);

    h.status(false, false, true);
    let effects = h.calls.failed("Voice disconnected (4006).".into(), h.now);
    h.apply(effects);
    assert!(!h.in_call());
    assert_eq!(h.take_cues(), [Leave]);
    assert!(h.log.states.last().unwrap().channel.is_none());
}

#[test]
fn losing_the_last_peer_rearms_muted() {
    let mut h = Harness::new();
    h.start(
        dm("222"),
        StartOptions {
            muted: false,
            ..MUTED
        },
    );
    h.connect("222");
    assert!(!h.calls.gate().unwrap().muted, "choice survives the wait");
    assert!(h.log.states.iter().all(|s| s.self_mute));
    h.status(true, true, false);
    assert!(!h.log.states.last().unwrap().self_mute);
    assert!(h.log.events.contains(&CallEvent::Ready));
    h.status(true, false, false);
    assert!(
        h.log
            .events
            .contains(&CallEvent::WaitingForPeers { lost: true })
    );
    assert!(h.log.states.last().unwrap().self_mute);
    h.status(true, true, false);
    assert!(h.calls.gate().unwrap().muted);
}

#[test]
fn incoming_calls_wait_behind_the_current_one() {
    let mut h = Harness::new();
    h.start(dm("111"), MUTED);
    h.connect("111");
    h.ringing("222", "103");
    assert_eq!(h.calls.incoming().map(|c| &**c), Some("222"));
    assert_eq!(h.take_cues(), [Join, Outgoing]);
    assert_eq!(
        h.calls.start(dm("222"), MUTED, h.now).unwrap_err(),
        CallError::Busy
    );

    let effects = h.calls.set_muted(false, h.now);
    h.apply(effects);
    assert!(h.log.states.last().unwrap().self_mute, "not ready yet");
    assert!(!h.calls.gate().unwrap().muted);
    let effects = h.calls.set_muted(true, h.now);
    h.apply(effects);
    let effects = h.calls.set_deafened(true, h.now);
    h.apply(effects);
    assert!(h.log.states.last().unwrap().self_deaf);
    assert!(!h.calls.can_toggle_mic());
    let effects = h.calls.set_deafened(false, h.now);
    h.apply(effects);
    assert_eq!(
        h.take_cues(),
        [Cue::Unmute, Cue::Mute, Cue::Deafen, Cue::Undeafen]
    );

    h.leave();
    assert_eq!(h.take_cues(), [Leave, Incoming], "the ring takes over");
}

#[test]
fn without_reconnect_gateway_loss_ends_the_call_once_without_a_leave_request() {
    let mut h = Harness::new();
    let _ = h.calls.set_reconnect(false, h.now);
    h.start(dm("111"), MUTED);
    h.connect("111");
    h.peer("102", Some("111"));
    h.take_cues();
    let sent = h.log.states.len();
    h.event("RECONNECTING", json!({}));
    h.event("RECONNECTING", json!({}));
    assert!(!h.in_call());
    assert_eq!(h.take_cues(), [Leave]);
    assert_eq!(h.log.states.len(), sent);
    assert!(h.log.events.contains(&CallEvent::Ended {
        reason: Some("Disconnected. Rejoin voice to continue.".into())
    }));
    assert_eq!(
        h.calls.start(dm("111"), MUTED, h.now).unwrap_err(),
        CallError::NotLive
    );
    h.event("RESUMED", json!({}));
    assert!(!h.in_call(), "never rejoins by itself");
    h.start(dm("111"), MUTED);
}

#[test]
fn guild_calls_cue_members_and_obey_mutes_and_dnd() {
    let mut h = Harness::new();
    let room = CallTarget::Guild {
        guild: "900".into(),
        channel: "901".into(),
    };
    let state = |h: &mut Harness, user: &str, channel: Option<&str>| {
        h.event(
            "VOICE_STATE_UPDATE",
            json!({ "guild_id": "900", "channel_id": channel, "user_id": user, "session_id": "g" }),
        );
    };
    state(&mut h, "102", Some("901"));
    h.start(room.clone(), StartOptions::default());
    assert_eq!(h.log.states[0].guild.as_deref(), Some("900"));
    state(&mut h, "101", Some("901"));
    h.event(
        "VOICE_SERVER_UPDATE",
        json!({ "guild_id": "900", "token": "g", "endpoint": "voice.discord.gg" }),
    );
    h.status(true, true, false);
    assert!(h.log.rings.is_empty(), "guild channels never ring");
    state(&mut h, "103", Some("901"));
    state(&mut h, "103", Some("901"));
    state(&mut h, "103", Some("902"));
    assert_eq!(h.take_cues(), [Join, Join, Leave]);

    let effects = h
        .calls
        .set_muted_rooms(HashSet::from(["900".into()]), h.now);
    h.apply(effects);
    state(&mut h, "103", Some("901"));
    h.leave();
    assert!(h.log.cues.is_empty());

    let effects = h
        .calls
        .set_muted_rooms(HashSet::from([DM_GROUP.into()]), h.now);
    h.apply(effects);
    h.ringing("111", "102");
    assert!(h.log.cues.is_empty() && h.calls.incoming().is_some());
    let effects = h.calls.set_muted_rooms(HashSet::new(), h.now);
    h.apply(effects);
    h.call("CALL_UPDATE", "111", &[], &["102"]);
    let effects = h.calls.set_dnd(true, h.now);
    h.apply(effects);
    h.call("CALL_UPDATE", "111", &["101"], &["102"]);
    assert!(h.log.cues.is_empty() && h.calls.incoming().is_some());
    h.answer("111");
    h.connect("111");
    assert_eq!(h.take_cues(), [Join], "DND keeps join cues");
}

#[test]
fn server_moves_and_restrictions_are_followed() {
    let mut h = Harness::new();
    let room = CallTarget::Guild {
        guild: "900".into(),
        channel: "901".into(),
    };
    let options = VoiceOptions {
        mode: MicMode::Open,
        ..VoiceOptions::default()
    };
    let effects = h.calls.set_options(options, h.now);
    h.apply(effects);
    let state = |h: &mut Harness, channel: &str, muted: bool| {
        h.event(
            "VOICE_STATE_UPDATE",
            json!({ "guild_id": "900", "channel_id": channel, "user_id": "101", "session_id": "g", "mute": muted }),
        );
    };
    h.start(room, StartOptions::default());
    state(&mut h, "901", false);
    h.event(
        "VOICE_SERVER_UPDATE",
        json!({ "guild_id": "900", "token": "g", "endpoint": "voice.discord.gg" }),
    );
    h.status(true, true, false);
    assert!(h.calls.gate().unwrap().speak());
    state(&mut h, "901", true);
    assert!(h.calls.gate().unwrap().server_muted && !h.calls.can_toggle_mic());
    assert!(h.log.states.last().unwrap().self_mute);
    state(&mut h, "901", false);
    assert!(h.calls.gate().unwrap().muted, "lifting never opens the mic");
    state(&mut h, "905", false);
    assert!(!h.in_call());
    assert!(h.log.events.contains(&CallEvent::Ended {
        reason: Some("Left or moved out of the voice channel.".into())
    }));
}

#[test]
fn listen_only_timeouts_and_push_to_talk() {
    let mut h = Harness::new();
    h.start(
        dm("222"),
        StartOptions {
            can_speak: false,
            ..StartOptions::default()
        },
    );
    let gate = h.calls.gate().unwrap();
    assert!(gate.muted && gate.server_muted && !h.calls.can_toggle_mic());
    assert_eq!(h.calls.next_tick(), Some(h.now + JOIN_TIMEOUT));
    h.tick(JOIN_TIMEOUT);
    assert!(!h.in_call());
    assert!(h.log.events.contains(&CallEvent::Ended {
        reason: Some("Voice join timed out. Check channel permissions and availability.".into())
    }));
    assert!(h.log.states.last().unwrap().channel.is_none());

    // Watching a stream joins muted and never rings.
    h.start(
        dm("111"),
        StartOptions {
            watch: true,
            ..StartOptions::default()
        },
    );
    h.connect("111");
    assert!(h.log.rings.is_empty() && h.calls.gate().unwrap().muted);
    h.leave();

    h.start(dm("333"), StartOptions::default());
    h.connect("333");
    h.status(true, true, false);
    let effects = h.calls.hold(true);
    h.apply(effects);
    assert!(h.log.audio.as_ref().unwrap().speak());
    let effects = h.calls.hold(false);
    h.apply(effects);
    assert!(!h.log.audio.as_ref().unwrap().speak());

    let effects = h.calls.hold(true);
    h.apply(effects);
    let changed = VoiceOptions {
        input: "other".into(),
        ..VoiceOptions::default()
    };
    let effects = h.calls.set_options(changed, h.now);
    h.apply(effects);
    let gate = h.calls.gate().unwrap();
    assert!(gate.muted && !gate.holding, "a new microphone rearms muted");
    let effects = h.calls.ring_failed(h.now);
    h.apply(effects);
    assert!(!h.calls.ringing_out());
    assert!(h.log.events.contains(&CallEvent::RingFailed));

    h.take_cues();
    let effects = h.calls.reset(h.now);
    h.apply(effects);
    assert_eq!(h.take_cues(), [Leave]);
    assert!(!h.in_call() && h.calls.listeners("333").is_empty());
}

#[test]
fn local_rehearsal_needs_no_network() {
    let mut h = Harness::new();
    h.start(CallTarget::Local, StartOptions::default());
    assert!(h.log.states.is_empty() && h.log.connects.is_empty());
    assert_eq!(h.calls.phase(), Some(Phase::Ready));
    let audio = h.log.audio.clone().unwrap();
    assert!(!audio.ready, "nothing opens until requested");
    let effects = h.calls.set_muted(false, h.now);
    h.apply(effects);
    let effects = h.calls.hold(true);
    h.apply(effects);
    assert!(h.log.audio.as_ref().unwrap().speak());
    h.leave();
    assert!(h.log.states.is_empty() && h.log.disconnects == 0);
}

#[test]
fn late_4014_does_not_replace_a_pending_new_session_join() {
    use aaacord_types::diag::Fault;
    use aaacord_voice::call::Loss;

    let mut h = Harness::new();
    h.start(dm("222"), StartOptions::default());
    h.connect("222");
    h.event("RECONNECTING", json!({}));
    h.event("READY", json!({"session_id":"new"}));
    let effects = h.calls.resync(h.now);
    h.apply(effects);
    let effects = h.calls.transport_failed(
        Some(Loss::Evicted),
        Fault::Closed(4014),
        "closed".into(),
        h.now,
    );
    h.apply(effects);
    assert_eq!(h.log.states.len(), 1);
    h.event("READY_SUPPLEMENTAL", json!({}));
    assert_eq!(h.log.states.len(), 2);
    assert!(h.log.states.last().unwrap().self_mute);
    h.self_state(Some("222"), "new");
    h.server("222");
    h.status(true, true, false);
    h.tick(Duration::from_secs(6));
    assert_eq!(h.calls.phase(), Some(Phase::Ready));
    assert!(h.calls.gate().unwrap().muted);
}
