//! The lifecycle of guild, DM and group calls as a pure state machine. Feed it user
//! actions, main gateway events, transport status and the clock; carry out the
//! [`Effect`]s it returns, in order.
//!
//! Rules that matter:
//! - Opening a channel never calls anyone. Only a new outgoing private call rings,
//!   once, after connecting.
//! - Waiting for the first encrypted peer keeps the chosen mute state. Losing a ready
//!   call, a resume, or a lifted server mute never reopens the microphone.
//! - Losing the main gateway keeps the voice connection, which is separate, for
//!   [`GATEWAY_GRACE`]. [`Calls::resync`] follows the dispatches replayed since.
//! - A moved voice server is followed. What a resume cannot fix is rejoined, a few
//!   times at growing intervals; being kicked, refused or moved is never undone.

use crate::audio::{AudioGate, MicMode, VoiceOptions};
use crate::cues::{Cue, silenced};
use crate::gateway::{Credentials, MOVED, SERVER_CHANGED, Status, VoiceJoin, VoiceStateRequest};
use aaacord_types::diag::{self, End, Event, Fault};
use aaacord_types::json::Json;
use aaacord_types::{GatewayEvent, Id};
use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

pub const JOIN_TIMEOUT: Duration = Duration::from_secs(15);
pub const RING_INTERVAL: Duration = Duration::from_secs(3);
pub const RING_TIMEOUT: Duration = Duration::from_secs(30);
/// How long a call outlives the main gateway connection.
pub const GATEWAY_GRACE: Duration = Duration::from_secs(60);
/// Between the leave and the join of a rejoin.
pub const REJOIN_GAP: Duration = Duration::from_secs(1);
/// The wait before each automatic rejoin; there are no more than these.
pub const REJOIN_DELAYS: [Duration; 3] = [
    Duration::from_secs(1),
    Duration::from_secs(5),
    Duration::from_secs(15),
];
/// Connected this long, a call has its rejoin attempts back.
pub const REJOIN_RESET: Duration = Duration::from_secs(60);
/// How long a 4014 close waits for the main gateway to say why.
pub const EVICT_HOLD: Duration = Duration::from_secs(5);
const JOIN_TIMED_OUT: &str = "Voice join timed out. Check channel permissions and availability.";
const GATEWAY_LOST: &str = "Disconnected. Rejoin voice to continue.";
/// The id under which private channels are muted together.
pub const DM_GROUP: &str = "dm";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallTarget {
    Guild {
        guild: Id,
        channel: Id,
    },
    /// A DM or group DM registered with [`Calls::set_private_channel`].
    Private {
        channel: Id,
    },
    /// Offline rehearsal: the microphone loops back to the speakers.
    Local,
}

impl CallTarget {
    pub fn channel(&self) -> Option<&Id> {
        match self {
            Self::Guild { channel, .. } | Self::Private { channel } => Some(channel),
            Self::Local => None,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct StartOptions {
    /// The channel's speak permission.
    pub can_speak: bool,
    pub muted: bool,
    pub deafened: bool,
    /// Join only to watch a stream: muted, and never rings.
    pub watch: bool,
}

impl Default for StartOptions {
    fn default() -> Self {
        Self {
            can_speak: true,
            muted: false,
            deafened: false,
            watch: false,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum CallError {
    #[error("Leave the current call first.")]
    Busy,
    #[error("Live updates are not connected.")]
    NotLive,
    #[error("Voice channel unavailable.")]
    Unavailable,
}

/// A lost transport the call may recover from. Anything else ends it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Loss {
    /// A fresh join may succeed where a resume cannot.
    Rejoin,
    /// Close 4014: kicked, channel deleted or server moved.
    Evicted,
}

/// How far a call is with replacing its voice connection.
enum Recovery {
    /// The voice server changed: the next usable one is awaited.
    Server,
    /// Held after a 4014 close until the main gateway says why.
    Evicted {
        until: Instant,
        why: End,
        reason: String,
    },
    /// Rejoining: we leave at `at`. Until then a kick or move still ends the call.
    Leaving { at: Instant },
    /// Rejoining: the join goes out at `at`.
    Waiting { at: Instant },
    /// Rejoining: the join was sent.
    Joining,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    /// Waiting for the main gateway to allocate a voice server.
    Joining,
    Connecting,
    /// Connected, alone: nobody to encrypt with yet, or the last peer left.
    WaitingForPeers,
    Ready,
    Resuming,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CallEvent {
    Joining {
        muted: bool,
    },
    Connected,
    Reconnecting,
    Ready,
    /// `lost` distinguishes losing a ready call from still waiting for the first peer.
    WaitingForPeers {
        lost: bool,
    },
    Ended {
        reason: Option<String>,
    },
    Incoming(Option<Id>),
    RingFailed,
}

#[derive(Clone, Debug)]
pub enum Effect {
    /// Send on the main gateway.
    VoiceState(VoiceStateRequest),
    /// Start the voice transport.
    Connect(Credentials),
    /// Stop the transport and close audio.
    Disconnect,
    /// The voice session is being replaced: its streams cannot follow it.
    EndStreams,
    /// Server mute or deafen changed: forward to the transport.
    Restrictions {
        muted: bool,
        deafened: bool,
    },
    /// Apply to the audio engine at once.
    Audio(AudioGate),
    /// `POST channels/{channel}/call/ring`. Report failure with [`Calls::ring_failed`].
    Ring {
        channel: Id,
    },
    /// `POST channels/{channel}/call/stop-ringing`.
    StopRinging {
        channel: Id,
    },
    /// Play through [`crate::cues::choose`]. DND and deafen are already applied.
    Cue {
        cue: Cue,
        disconnect: bool,
    },
    StopRingSound,
    Event(CallEvent),
}

struct PrivateRoom {
    channel: Id,
    group: bool,
    listeners: Vec<Id>,
    has_call: bool,
    ringing: bool,
}

struct Active {
    target: CallTarget,
    join: Option<VoiceJoin>,
    join_deadline: Option<Instant>,
    listen_only: bool,
    gate: AudioGate,
    status: Status,
    restrictions: (bool, bool),
    joined_once: bool,
    reconnect_announced: bool,
    joined_announced: bool,
    was_ready: bool,
    ring_on_join: bool,
    calling: bool,
    started_at: Option<Instant>,
    /// Armed while the main gateway is away.
    lost_deadline: Option<Instant>,
    /// `READY` arrived: the gateway session this call joined on is gone.
    new_session: bool,
    recovery: Option<Recovery>,
    /// Rejoins since the call was last stable, and what started them.
    attempts: usize,
    first_loss: Option<(End, String)>,
    connected_since: Option<Instant>,
    /// When a connection we had was lost.
    lost_at: Option<Instant>,
    /// [`VoiceJoin::server_revision`] of the transport.
    server_revision: u32,
    /// Our own leave ends a private call we were alone in.
    own_end: bool,
    /// Another of the account's sessions was seen in voice: never rejoin over it.
    superseded: bool,
}

impl Active {
    /// Call when the connection is lost: a stable stretch restores the rejoins.
    fn settle_attempts(&mut self, now: Instant) {
        let since = self.connected_since.take();
        if since.is_some_and(|at| now.saturating_duration_since(at) >= REJOIN_RESET) {
            self.attempts = 0;
            self.first_loss = None;
        }
    }
}

struct Ring {
    channel: Id,
    tone: Cue,
    until: Instant,
    next: Instant,
}

pub struct Calls {
    self_id: Id,
    live: bool,
    /// Automatic reconnection: whether a call may outlive a lost connection.
    reconnect: bool,
    /// A leave the gateway could not take, with the voice session it ends.
    owed_leave: Option<(VoiceStateRequest, String)>,
    dnd: bool,
    options: VoiceOptions,
    rooms: Vec<PrivateRoom>,
    /// (guild, user) to voice channel.
    guild_voice: HashMap<(Id, Id), Id>,
    muted: HashSet<Id>,
    current: Option<Active>,
    incoming: Option<Id>,
    ring: Option<Ring>,
    out: Vec<Effect>,
}

impl Calls {
    pub fn new(self_id: Id, options: VoiceOptions) -> Self {
        Self {
            self_id,
            live: false,
            reconnect: true,
            owed_leave: None,
            dnd: false,
            options,
            rooms: Vec::new(),
            guild_voice: HashMap::new(),
            muted: HashSet::new(),
            current: None,
            incoming: None,
            ring: None,
            out: Vec::new(),
        }
    }

    // Queries

    pub fn target(&self) -> Option<&CallTarget> {
        self.current.as_ref().map(|a| &a.target)
    }

    pub fn phase(&self) -> Option<Phase> {
        let active = self.current.as_ref()?;
        Some(match &active.join {
            None => Phase::Ready,
            Some(_) if active.status.resuming => Phase::Resuming,
            Some(_) if active.join_deadline.is_some() => Phase::Joining,
            Some(_) if !active.status.connected => Phase::Connecting,
            Some(_) if !active.status.ready => Phase::WaitingForPeers,
            Some(_) => Phase::Ready,
        })
    }

    pub fn gate(&self) -> Option<&AudioGate> {
        self.current.as_ref().map(|a| &a.gate)
    }

    pub fn privacy_code(&self) -> Option<&str> {
        self.current.as_ref()?.status.privacy_code.as_deref()
    }

    pub fn latency_ms(&self) -> Option<u32> {
        self.current.as_ref()?.status.latency_ms
    }

    pub fn started_at(&self) -> Option<Instant> {
        self.current.as_ref()?.started_at
    }

    pub fn can_toggle_mic(&self) -> bool {
        self.current.as_ref().is_some_and(|a| {
            !a.status.resuming
                && !a.gate.server_muted
                && !a.gate.server_deafened
                && !a.gate.deafened
        })
    }

    pub fn can_toggle_deafen(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|a| joined(a) && !a.gate.server_deafened)
    }

    /// The private channel currently ringing us.
    pub fn incoming(&self) -> Option<&Id> {
        self.incoming.as_ref()
    }

    /// We started a private call and nobody has answered yet.
    pub fn ringing_out(&self) -> bool {
        self.current.as_ref().is_some_and(|a| a.calling)
    }

    /// A call exists in this private channel.
    pub fn has_call(&self, channel: &str) -> bool {
        self.room(channel).is_some_and(|r| r.has_call)
    }

    pub fn listeners(&self, channel: &str) -> Vec<Id> {
        if let Some(room) = self.room(channel) {
            return room.listeners.clone();
        }
        self.guild_voice
            .iter()
            .filter(|(_, c)| &***c == channel)
            .map(|((_, user), _)| user.clone())
            .collect()
    }

    // Setup

    pub fn set_private_channel(&mut self, channel: Id, group: bool) {
        match self.rooms.iter_mut().find(|r| r.channel == channel) {
            Some(room) => room.group = group,
            None => self.rooms.push(PrivateRoom {
                channel,
                group,
                listeners: Vec::new(),
                has_call: false,
                ringing: false,
            }),
        }
    }

    /// Records who is already in a voice channel, without cues.
    pub fn seed_voice_state(&mut self, guild: Id, user: Id, channel: Id) {
        self.guild_voice.insert((guild, user), channel);
    }

    /// Muted channel and guild ids, plus [`DM_GROUP`].
    pub fn set_muted_rooms(&mut self, muted: HashSet<Id>, now: Instant) -> Vec<Effect> {
        self.muted = muted;
        self.update_ringing(now);
        self.drain()
    }

    pub fn set_dnd(&mut self, dnd: bool, now: Instant) -> Vec<Effect> {
        self.dnd = dnd;
        self.update_ringing(now);
        self.drain()
    }

    /// With automatic reconnection off, a lost connection ends the call at once.
    pub fn set_reconnect(&mut self, on: bool, now: Instant) -> Vec<Effect> {
        self.reconnect = on;
        if !on
            && let Some(active) = &self.current
            && active.join.is_some()
            && (!self.live || active.recovery.is_some())
        {
            self.stop(End::GatewayLost, Some(GATEWAY_LOST.into()), now);
        }
        self.drain()
    }

    /// The transport stopped on its own. `loss` says whether a new connection may get
    /// past it; `fault` is what the log says if the call ends.
    pub fn transport_failed(
        &mut self,
        loss: Option<Loss>,
        fault: Fault,
        reason: String,
        now: Instant,
    ) -> Vec<Effect> {
        let why = End::Voice(fault);
        let recover = self.reconnect
            && self
                .current
                .as_ref()
                .is_some_and(|a| a.join.is_some() && a.joined_once);
        match loss.filter(|_| recover) {
            None => self.stop(why, Some(reason), now),
            Some(Loss::Rejoin) => self.rejoin(why, reason, now),
            Some(Loss::Evicted) => {
                let until = now + EVICT_HOLD;
                if let Some(active) = &mut self.current {
                    active.settle_attempts(now);
                    active.recovery = Some(Recovery::Evicted { until, why, reason });
                }
                self.replace_transport(now);
            }
        }
        self.drain()
    }

    /// The main gateway is gone for good.
    pub fn gateway_closed(&mut self, now: Instant) -> Vec<Effect> {
        self.set_live_inner(false, now);
        if self.current.as_ref().is_some_and(|a| a.join.is_some()) {
            self.stop(End::GatewayLost, Some(GATEWAY_LOST.into()), now);
        }
        self.owed_leave = None;
        self.drain()
    }

    /// Call after `READY` or `RESUMED` and the dispatches held for it: publishes what
    /// the gateway missed, or rejoins on a new session.
    pub fn resync(&mut self, now: Instant) -> Vec<Effect> {
        if !self.live {
            return self.drain();
        }
        if let Some((leave, _)) = self.owed_leave.take() {
            self.out.push(Effect::VoiceState(leave));
        }
        let Some(active) = &mut self.current else {
            return self.drain();
        };
        if std::mem::take(&mut active.new_session) {
            self.rejoin_new_session(now);
        } else {
            match active.recovery {
                None | Some(Recovery::Server | Recovery::Joining) => {
                    self.publish_state();
                    self.refresh(now);
                }
                // We may have been kicked, or have left: an update would join us again.
                Some(
                    Recovery::Evicted { .. } | Recovery::Leaving { .. } | Recovery::Waiting { .. },
                ) => {}
            }
        }
        self.drain()
    }

    /// Whether the main gateway is connected.
    pub fn set_live(&mut self, live: bool, now: Instant) -> Vec<Effect> {
        self.set_live_inner(live, now);
        self.drain()
    }

    fn set_live_inner(&mut self, live: bool, now: Instant) {
        if self.live == live {
            return;
        }
        self.live = live;
        if !live {
            let in_call = self.current.as_ref().is_some_and(|a| a.join.is_some());
            diag::record(Event::GatewayDropped { in_call });
            for room in &mut self.rooms {
                room.ringing = false;
            }
            let reconnect = self.reconnect;
            if let Some(active) = &mut self.current
                && active.join.is_some()
            {
                if reconnect {
                    active.lost_deadline = Some(now + GATEWAY_GRACE);
                    active.calling = false;
                } else {
                    self.stop(End::GatewayLost, Some(GATEWAY_LOST.into()), now);
                }
            }
        } else if let Some(active) = &mut self.current {
            active.lost_deadline = None;
            // The answer may have been waiting for the gateway.
            if active.join_deadline.is_some() {
                active.join_deadline = Some(now + JOIN_TIMEOUT);
            }
            if let Some(Recovery::Evicted { until, .. }) = &mut active.recovery {
                *until = now + EVICT_HOLD;
            }
        }
        self.refresh_incoming(now);
    }

    /// Account switch or sign-out: ends the call with the disconnect cue and forgets
    /// everything about other people.
    pub fn reset(&mut self, now: Instant) -> Vec<Effect> {
        for room in &mut self.rooms {
            room.ringing = false;
        }
        self.incoming = None;
        self.stop(End::SignedOut, None, now);
        self.stop_ringing();
        self.owed_leave = None;
        self.rooms.clear();
        self.guild_voice.clear();
        self.live = false;
        self.drain()
    }

    // Actions

    pub fn start(
        &mut self,
        target: CallTarget,
        options: StartOptions,
        now: Instant,
    ) -> Result<Vec<Effect>, CallError> {
        if self.current.is_some() {
            return Err(CallError::Busy);
        }
        let local = target == CallTarget::Local;
        if !local && !self.live {
            return Err(CallError::NotLive);
        }
        let listen_only = !local && !options.can_speak;
        let join = match &target {
            CallTarget::Guild { guild, channel } => Some(VoiceJoin::new(
                Some(guild.clone()),
                channel.clone(),
                self.self_id.clone(),
            )),
            CallTarget::Private { channel } => {
                if self.room(channel).is_none() {
                    return Err(CallError::Unavailable);
                }
                Some(VoiceJoin::new(None, channel.clone(), self.self_id.clone()))
            }
            CallTarget::Local => None,
        };
        let mut gate = AudioGate::new(self.options.clone());
        gate.muted = local || options.watch || options.muted || options.deafened || listen_only;
        gate.deafened = options.deafened;
        gate.server_muted = listen_only;

        let mut ring_on_join = false;
        if let CallTarget::Private { channel } = &target {
            let alone = !self.has_peer(channel);
            if let Some(room) = self.room_mut(channel) {
                ring_on_join = !options.watch && !room.has_call && !room.ringing && alone;
                room.ringing = false;
            }
        }
        let request = join.as_ref().map(|j| j.state_request(true, gate.deafened));
        self.current = Some(Active {
            target,
            join,
            join_deadline: (!local).then(|| now + JOIN_TIMEOUT),
            listen_only,
            gate: gate.clone(),
            status: Status::default(),
            restrictions: (false, false),
            joined_once: false,
            reconnect_announced: false,
            joined_announced: false,
            was_ready: false,
            ring_on_join,
            calling: false,
            started_at: local.then_some(now),
            lost_deadline: None,
            new_session: false,
            recovery: None,
            attempts: 0,
            first_loss: None,
            connected_since: None,
            lost_at: None,
            server_revision: 0,
            own_end: false,
            superseded: false,
        });
        match request {
            Some(request) => {
                diag::record(Event::VoiceJoining);
                self.event(CallEvent::Joining { muted: gate.muted });
                self.out.push(Effect::VoiceState(request));
            }
            None => {
                let next = gate.connection(true, false, false, false);
                self.apply_gate(next);
                self.event(CallEvent::Connected);
            }
        }
        self.refresh_incoming(now);
        Ok(self.drain())
    }

    pub fn answer(
        &mut self,
        channel: &str,
        options: StartOptions,
        now: Instant,
    ) -> Result<Vec<Effect>, CallError> {
        if self.incoming.as_deref() != Some(channel) {
            return Err(CallError::Unavailable);
        }
        self.start(
            CallTarget::Private {
                channel: channel.into(),
            },
            options,
            now,
        )
    }

    /// Stops the ring here and on our other devices. Opens nothing.
    pub fn decline(&mut self, channel: &str, now: Instant) -> Vec<Effect> {
        if self.live
            && self.incoming.as_deref() == Some(channel)
            && let Some(room) = self.room_mut(channel)
        {
            room.ringing = false;
            let channel = room.channel.clone();
            self.refresh_incoming(now);
            self.out.push(Effect::StopRinging { channel });
        }
        self.drain()
    }

    pub fn leave(&mut self, now: Instant) -> Vec<Effect> {
        self.stop(End::Left, None, now);
        self.drain()
    }

    /// Ends the call for a channel that was deleted or lost permission.
    pub fn channel_unavailable(&mut self, channel: &str, now: Instant) -> Vec<Effect> {
        if self.current_channel() == Some(channel) {
            self.stop(
                End::ChannelUnavailable,
                Some("Voice channel unavailable.".into()),
                now,
            );
        }
        self.drain()
    }

    /// The transport or audio engine stopped on its own.
    pub fn failed(&mut self, reason: String, now: Instant) -> Vec<Effect> {
        self.stop(End::Failed, Some(reason), now);
        self.drain()
    }

    /// A leave the gateway dropped, to send when it is back.
    pub fn leave_unsent(&mut self, leave: VoiceStateRequest) {
        if self.current.is_none() && self.reconnect {
            self.owed_leave = Some((leave, String::new()));
        }
    }

    /// The user's mute button. Plays the matching cue.
    pub fn set_muted(&mut self, muted: bool, now: Instant) -> Vec<Effect> {
        if self.can_toggle_mic() && self.current.as_ref().is_some_and(|a| a.gate.muted != muted) {
            self.play(if muted { Cue::Mute } else { Cue::Unmute }, false);
            let deafened = self.current.as_ref().is_some_and(|a| a.gate.deafened);
            self.controls(muted, deafened, now);
        }
        self.drain()
    }

    /// The user's deafen button. Plays the matching cue.
    pub fn set_deafened(&mut self, deafened: bool, now: Instant) -> Vec<Effect> {
        if self.can_toggle_deafen()
            && self
                .current
                .as_ref()
                .is_some_and(|a| a.gate.deafened != deafened)
        {
            self.play(if deafened { Cue::Deafen } else { Cue::Undeafen }, false);
            let muted = self.current.as_ref().is_some_and(|a| a.gate.muted);
            self.controls(muted, deafened, now);
        }
        self.drain()
    }

    /// Changing the microphone, mode or talk key mutes; sliders apply live.
    pub fn set_options(&mut self, options: VoiceOptions, now: Instant) -> Vec<Effect> {
        self.options = options.clone();
        let Some(active) = &self.current else {
            return self.drain();
        };
        let old = &active.gate.options;
        if *old != options {
            let rearm = options.input != old.input
                || options.mode != old.mode
                || options.background_ptt != old.background_ptt
                || options.talk_key != old.talk_key;
            let mut next = active.gate.clone();
            next.options = options;
            next.holding &= !rearm;
            next.muted |= rearm;
            let deafened = next.deafened;
            self.apply_gate(next);
            if rearm {
                self.controls(true, deafened, now);
            }
        }
        self.drain()
    }

    /// Push-to-talk key state. Releasing cuts capture at once.
    pub fn hold(&mut self, down: bool) -> Vec<Effect> {
        if let Some(active) = &self.current {
            let gate = &active.gate;
            if gate.options.mode == MicMode::PushToTalk
                && gate.holding != down
                && gate.listen()
                && !gate.muted
            {
                let mut next = gate.clone();
                next.holding = down;
                self.apply_gate(next);
            }
        }
        self.drain()
    }

    pub fn ring_failed(&mut self, now: Instant) -> Vec<Effect> {
        if let Some(active) = &mut self.current
            && active.calling
        {
            active.calling = false;
            self.update_ringing(now);
            self.event(CallEvent::RingFailed);
        }
        self.drain()
    }

    // Inputs

    pub fn transport(&mut self, status: Status, now: Instant) -> Vec<Effect> {
        if let Some(active) = &mut self.current
            && active.join.is_some()
        {
            active.status = status;
            self.refresh(now);
        }
        self.drain()
    }

    pub fn gateway(&mut self, event: &GatewayEvent, now: Instant) -> Vec<Effect> {
        let kind = &*event.kind;
        let data = &*event.data;
        if kind == "CALL_DELETE" && self.own_end(data.str_("channel_id")) {
            return self.drain();
        }
        if matches!(
            kind,
            "VOICE_STATE_UPDATE" | "VOICE_SERVER_UPDATE" | "CALL_DELETE"
        ) && let Some(join) = self.current.as_mut().and_then(|a| a.join.as_mut())
        {
            join.receive(kind, data);
        }
        if kind == "VOICE_STATE_UPDATE" {
            self.disown_leave(data);
            self.note_other_session(data);
        }
        match kind {
            "READY" => self.ready(data, now),
            "RESUMED" => self.set_live_inner(true, now),
            "RECONNECTING" => self.set_live_inner(false, now),
            "GUILD_CREATE" => {
                if let Some(guild) = data.id("id") {
                    for state in data.list("voice_states") {
                        if let (Some(user), Some(channel)) =
                            (state.id("user_id"), state.id("channel_id"))
                        {
                            self.seed_voice_state(guild.clone(), user, channel);
                        }
                    }
                }
            }
            "VOICE_STATE_UPDATE" => {
                if let Some(user) = data.id("user_id") {
                    match data.id("guild_id") {
                        Some(guild) => self.guild_state(guild, user, data.id("channel_id")),
                        None => self.private_state(user, data, now),
                    }
                }
            }
            "CALL_CREATE" | "CALL_UPDATE" | "CALL_DELETE" => self.call_event(kind, data, now),
            _ => {}
        }
        self.follow_join(now);
        self.drain()
    }

    /// Join timeout and ring repeats.
    pub fn tick(&mut self, now: Instant) -> Vec<Effect> {
        if self.call_deadline().is_some_and(|at| now >= at) {
            self.deadline_passed(now);
        }
        if let Some(ring) = &self.ring
            && now >= ring.next
        {
            let (channel, tone, until) = (ring.channel.clone(), ring.tone, ring.until);
            if now >= until {
                if let Some(room) = self.room_mut(&channel) {
                    room.ringing = false;
                }
                if let Some(active) = &mut self.current {
                    active.calling = false;
                }
                self.stop_ringing();
                self.refresh_incoming(now);
            } else {
                if self.silent() || self.muted_room(&channel, None) {
                    self.out.push(Effect::StopRingSound);
                } else {
                    self.play(tone, false);
                }
                if let Some(ring) = &mut self.ring {
                    ring.next = now + RING_INTERVAL;
                }
            }
        }
        self.drain()
    }

    pub fn next_tick(&self) -> Option<Instant> {
        [self.call_deadline(), self.ring.as_ref().map(|r| r.next)]
            .into_iter()
            .flatten()
            .min()
    }

    // Internals

    /// Voice answers cannot arrive without the gateway, so only its own deadline
    /// runs while it is away.
    fn call_deadline(&self) -> Option<Instant> {
        let active = self.current.as_ref()?;
        if !self.live {
            return active.lost_deadline;
        }
        active.join_deadline.or(match active.recovery {
            Some(Recovery::Evicted { until, .. }) => Some(until),
            Some(Recovery::Leaving { at } | Recovery::Waiting { at }) => Some(at),
            _ => None,
        })
    }

    fn deadline_passed(&mut self, now: Instant) {
        if !self.live {
            return self.stop(End::GatewayLost, Some(GATEWAY_LOST.into()), now);
        }
        let Some(active) = &mut self.current else {
            return;
        };
        match active.recovery.take() {
            None => self.stop(End::JoinTimedOut, Some(JOIN_TIMED_OUT.into()), now),
            Some(Recovery::Server) => {
                self.stop(End::ServerChanged, Some(SERVER_CHANGED.into()), now)
            }
            Some(Recovery::Evicted { why, reason, .. }) => self.stop(why, Some(reason), now),
            Some(Recovery::Joining) => {
                self.rejoin(End::JoinTimedOut, JOIN_TIMED_OUT.into(), now);
            }
            Some(Recovery::Leaving { .. }) => self.leave_for_rejoin(now),
            Some(Recovery::Waiting { .. }) => {
                active.recovery = Some(Recovery::Joining);
                active.join_deadline = Some(now + JOIN_TIMEOUT);
                self.publish_state();
            }
        }
    }

    /// Op 4 for the channel we want to be in, with the current mute and deafen.
    fn publish_state(&mut self) {
        if let Some(active) = &self.current
            && let Some(join) = &active.join
        {
            let request = join.state_request(active.gate.wire_muted(), active.gate.deafened);
            self.out.push(Effect::VoiceState(request));
        }
    }

    /// Leaves and joins again after a growing wait, unless that has been tried
    /// enough: then the call ends with what first went wrong.
    ///
    /// Discord is assumed to send no new voice server for the channel we are already
    /// in, so a rejoin has to leave it first.
    fn rejoin(&mut self, why: End, reason: String, now: Instant) {
        let Some(active) = &mut self.current else {
            return;
        };
        if active.superseded {
            // The other session has the voice now: send it nothing.
            if let Some(join) = &mut active.join {
                join.end(MOVED);
            }
            return self.stop(End::Moved, Some(MOVED.into()), now);
        }
        active.settle_attempts(now);
        let (why, first) = active.first_loss.get_or_insert((why, reason)).clone();
        if active.attempts >= REJOIN_DELAYS.len() {
            diag::record(Event::VoiceRejoinsExhausted);
            return self.stop(why, Some(first), now);
        }
        active.attempts += 1;
        diag::record(Event::VoiceRejoin {
            attempt: active.attempts,
        });
        active.join_deadline = None;
        let delay = REJOIN_DELAYS[active.attempts - 1];
        active.recovery = Some(Recovery::Leaving { at: now + delay });
        self.replace_transport(now);
    }

    fn leave_for_rejoin(&mut self, now: Instant) {
        let alone = match self.current.as_ref().map(|a| &a.target) {
            Some(CallTarget::Private { channel }) => !self.has_peer(channel),
            _ => false,
        };
        let Some(active) = &mut self.current else {
            return;
        };
        let Some(join) = &active.join else {
            return;
        };
        self.out.push(Effect::VoiceState(join.leave_request()));
        // A fresh join ignores what the gateway says about the one we just left.
        let next = join.again();
        active.join = Some(next);
        active.own_end = alone;
        active.recovery = Some(Recovery::Waiting {
            at: now + REJOIN_GAP,
        });
    }

    /// The `CALL_DELETE` our own leave caused, once.
    fn own_end(&mut self, channel: &str) -> bool {
        let ours = self.current_channel() == Some(channel);
        ours && self
            .current
            .as_mut()
            .is_some_and(|a| std::mem::take(&mut a.own_end))
    }

    fn ready(&mut self, data: &serde_json::Value, now: Instant) {
        let moved = self.current.as_ref().is_some_and(|a| {
            let Some(join) = &a.join else {
                return false;
            };
            // Another device joined, in any server: an account has one voice session.
            let listed = data
                .list("guilds")
                .iter()
                .flat_map(|g| g.list("voice_states"))
                .any(|s| {
                    let session = s.str_("session_id");
                    s.str_("user_id") == &*self.self_id
                        && !s.str_("channel_id").is_empty()
                        && !session.is_empty()
                        && !join.session_id().is_empty()
                        && session != join.session_id()
                });
            a.superseded || listed
        });
        if moved {
            if let Some(join) = self.current.as_mut().and_then(|a| a.join.as_mut()) {
                join.end(MOVED);
            }
            self.owed_leave = None;
        } else if let Some(active) = &mut self.current
            && active.join.is_some()
        {
            active.new_session = true;
        }
        self.set_live_inner(true, now);
    }

    /// Another session is in voice now: our pending leave is not ours to send.
    fn disown_leave(&mut self, data: &serde_json::Value) {
        if self.owed_leave.as_ref().is_some_and(|(_, session)| {
            data.str_("user_id") == &*self.self_id
                && !data.str_("channel_id").is_empty()
                && data.str_("session_id") != session
        }) {
            self.owed_leave = None;
        }
    }

    fn note_other_session(&mut self, data: &serde_json::Value) {
        if data.str_("user_id") != &*self.self_id || data.str_("channel_id").is_empty() {
            return;
        }
        let session = data.str_("session_id");
        if let Some(active) = &mut self.current
            && let Some(join) = &active.join
            && !session.is_empty()
            && !join.known_session().is_empty()
            && session != join.known_session()
        {
            active.superseded = true;
        }
    }

    /// The old voice session went with the gateway session: join again, muted.
    fn rejoin_new_session(&mut self, now: Instant) {
        let Some(active) = &mut self.current else {
            return;
        };
        // The old session cannot tell us any more whether that was a kick.
        if let Some(Recovery::Evicted { why, reason, .. }) = &active.recovery {
            let (why, reason) = (*why, reason.clone());
            return self.stop(why, Some(reason), now);
        }
        let Some(join) = &active.join else {
            return;
        };
        let next = join.renewed();
        active.join = Some(next);
        active.own_end = false;
        active.recovery = None;
        if active.joined_once {
            active.settle_attempts(now);
            let (why, first) = active
                .first_loss
                .get_or_insert_with(|| (End::GatewayLost, GATEWAY_LOST.into()))
                .clone();
            if active.attempts >= REJOIN_DELAYS.len() {
                diag::record(Event::VoiceRejoinsExhausted);
                return self.stop(why, Some(first), now);
            }
            active.attempts += 1;
            diag::record(Event::VoiceRejoin {
                attempt: active.attempts,
            });
            active.recovery = Some(Recovery::Joining);
        }
        active.join_deadline = Some(now + JOIN_TIMEOUT);
        self.replace_transport(now);
        self.publish_state();
    }

    /// Drops the voice connection but keeps the call, muted as on a resume.
    fn replace_transport(&mut self, now: Instant) {
        let Some(active) = &mut self.current else {
            return;
        };
        active.status = Status {
            resuming: true,
            ..Status::default()
        };
        self.out.push(Effect::EndStreams);
        self.out.push(Effect::Disconnect);
        self.refresh(now);
    }

    fn drain(&mut self) -> Vec<Effect> {
        std::mem::take(&mut self.out)
    }

    fn event(&mut self, event: CallEvent) {
        self.out.push(Effect::Event(event));
    }

    fn room(&self, channel: &str) -> Option<&PrivateRoom> {
        self.rooms.iter().find(|r| &*r.channel == channel)
    }

    fn room_mut(&mut self, channel: &str) -> Option<&mut PrivateRoom> {
        self.rooms.iter_mut().find(|r| &*r.channel == channel)
    }

    fn has_peer(&self, channel: &str) -> bool {
        self.room(channel)
            .is_some_and(|r| r.listeners.iter().any(|id| *id != self.self_id))
    }

    fn current_channel(&self) -> Option<&str> {
        self.current.as_ref()?.target.channel().map(|c| &**c)
    }

    fn muted_room(&self, channel: &str, guild: Option<&Id>) -> bool {
        self.muted.contains(channel) || self.muted.contains(guild.map_or(DM_GROUP, |g| &**g))
    }

    fn current_muted(&self) -> bool {
        match self.current.as_ref().map(|a| &a.target) {
            Some(CallTarget::Guild { guild, channel }) => self.muted_room(channel, Some(guild)),
            Some(CallTarget::Private { channel }) => self.muted_room(channel, None),
            _ => false,
        }
    }

    fn deafened(&self) -> bool {
        self.current
            .as_ref()
            .is_some_and(|a| a.gate.deafened || a.gate.server_deafened)
    }

    fn silent(&self) -> bool {
        self.dnd || self.deafened()
    }

    fn play(&mut self, cue: Cue, disconnect: bool) {
        if !silenced(cue, self.dnd, self.deafened()) {
            self.out.push(Effect::Cue { cue, disconnect });
        }
    }

    fn apply_gate(&mut self, next: AudioGate) {
        let Some(active) = &mut self.current else {
            return;
        };
        if active.gate == next && active.join.is_some() {
            return;
        }
        active.gate = next.clone();
        // Even the output stays closed in local rehearsal until requested.
        let mut applied = next;
        if active.join.is_none() && !applied.speak() {
            applied.ready = false;
        }
        self.out.push(Effect::Audio(applied));
    }

    fn controls(&mut self, muted: bool, deafened: bool, now: Instant) {
        let Some(active) = &self.current else {
            return;
        };
        let mut next = active.gate.clone();
        next.muted = muted || next.server_muted || next.server_deafened;
        next.deafened = deafened;
        next.holding = false;
        let publish = active
            .join
            .as_ref()
            .filter(|j| joined(active) && j.ended().is_none() && self.live)
            .map(|j| j.state_request(next.wire_muted(), deafened));
        self.apply_gate(next);
        if let Some(request) = publish {
            self.out.push(Effect::VoiceState(request));
        }
        self.update_ringing(now);
    }

    /// Applies what the join learned: start the transport, restrictions or an end.
    fn follow_join(&mut self, now: Instant) {
        let Some(active) = &mut self.current else {
            return;
        };
        let Some(join) = &active.join else {
            return;
        };
        if let Some(reason) = join.ended() {
            self.stop(ended_as(reason), Some(reason.into()), now);
            return;
        }
        let restrictions = (join.server_muted(), join.server_deafened());
        // A new server, or none for now, replaces a connection we have or just lost.
        if active.join_deadline.is_none()
            && matches!(active.recovery, None | Some(Recovery::Evicted { .. }))
            && join.server_revision() != active.server_revision
        {
            if !self.reconnect {
                self.stop(End::ServerChanged, Some(SERVER_CHANGED.into()), now);
                return;
            }
            diag::record(Event::VoiceServerMoved {
                awaiting: !join.ready(),
            });
            active.settle_attempts(now);
            active.recovery = Some(Recovery::Server);
            active.join_deadline = Some(now + JOIN_TIMEOUT);
            self.replace_transport(now);
        }
        let Some(active) = &mut self.current else {
            return;
        };
        let Some(join) = &active.join else {
            return;
        };
        if active.join_deadline.is_some() {
            if !join.ready() {
                return;
            }
            let Some(credentials) = join.credentials() else {
                self.stop(End::Failed, Some("Voice channel unavailable.".into()), now);
                return;
            };
            active.join_deadline = None;
            active.restrictions = restrictions;
            active.server_revision = join.server_revision();
            active.own_end = false;
            let moved = matches!(active.recovery.take(), Some(Recovery::Server));
            self.out.push(Effect::Connect(credentials));
            // Still in the channel: the gateway has not heard our state since.
            if moved && self.live {
                self.publish_state();
            }
            self.out.push(Effect::Restrictions {
                muted: restrictions.0,
                deafened: restrictions.1,
            });
            self.refresh(now);
        } else if active.restrictions != restrictions {
            active.restrictions = restrictions;
            self.out.push(Effect::Restrictions {
                muted: restrictions.0,
                deafened: restrictions.1,
            });
            self.refresh(now);
        }
    }

    /// Re-derives the gate and announcements from the transport and server state.
    fn refresh(&mut self, now: Instant) {
        let muted_room = self.current_muted();
        let live = self.live;
        let Some(active) = &mut self.current else {
            return;
        };
        let Some(join) = &active.join else {
            return;
        };
        let status = active.status.clone();
        if status.connected && active.started_at.is_none() {
            active.started_at = Some(now);
        }
        let next = active.gate.connection(
            status.ready,
            status.resuming,
            active.listen_only || join.server_muted(),
            join.server_deafened(),
        );
        // While a join or a recovery is pending, an update could join us again.
        let publish = (next.wire_muted() != active.gate.wire_muted()
            && join.ended().is_none()
            && active.join_deadline.is_none()
            && active.recovery.is_none()
            && live)
            .then(|| join.state_request(next.wire_muted(), next.deafened));
        self.apply_gate(next);
        if let Some(request) = publish {
            self.out.push(Effect::VoiceState(request));
        }

        let Some(active) = &mut self.current else {
            return;
        };
        if status.connected {
            if active.connected_since.is_none() {
                diag::record(match active.lost_at.take() {
                    Some(at) => Event::VoiceRecovered {
                        seconds: now.saturating_duration_since(at).as_secs(),
                    },
                    None => Event::VoiceConnected,
                });
                active.connected_since = Some(now);
            }
        } else {
            if active.joined_once {
                active.lost_at.get_or_insert(now);
            }
            active.settle_attempts(now);
        }
        let mut connected = false;
        let mut ring = false;
        if status.resuming {
            if !active.reconnect_announced {
                active.reconnect_announced = true;
                active.joined_announced = false;
                self.out.push(Effect::Event(CallEvent::Reconnecting));
            }
        } else if status.connected && !active.joined_announced {
            connected = true;
            if live {
                ring = std::mem::take(&mut active.ring_on_join);
            }
        }
        if connected {
            let first = !active.joined_once;
            active.joined_once = true;
            active.joined_announced = true;
            active.reconnect_announced = false;
            if first && !muted_room {
                self.play(Cue::Join, false);
            }
            self.event(CallEvent::Connected);
            if status.connected && !status.ready && first {
                self.event(CallEvent::WaitingForPeers { lost: false });
            }
        }
        if let Some(active) = &mut self.current
            && active.was_ready != status.ready
        {
            active.was_ready = status.ready;
            if status.ready {
                self.event(CallEvent::Ready);
            } else if status.connected {
                self.event(CallEvent::WaitingForPeers { lost: true });
            }
        }
        if ring {
            self.ring_recipients();
        }
        self.refresh_incoming(now);
    }

    /// Only an explicit start rings, once, after voice connects.
    fn ring_recipients(&mut self) {
        let Some(CallTarget::Private { channel }) = self.current.as_ref().map(|a| &a.target) else {
            return;
        };
        let channel = channel.clone();
        if self.has_peer(&channel) {
            return;
        }
        if let Some(active) = &mut self.current {
            active.calling = true;
            self.out.push(Effect::Ring { channel });
        }
    }

    fn stop(&mut self, why: End, reason: Option<String>, now: Instant) {
        let Some(active) = &mut self.current else {
            return;
        };
        if active.join.is_some() {
            diag::record(Event::VoiceEnded {
                reason: why,
                asked: matches!(why, End::Left | End::SignedOut),
            });
        }
        active.ring_on_join = false;
        active.calling = false;
        let ours = active.target.channel().cloned();
        let audible = active.join.is_some() && (joined(active) || active.joined_once);
        if ours.is_some() && self.ring.as_ref().map(|r| &r.channel) == ours.as_ref() {
            self.stop_ringing();
        }
        if audible && !self.current_muted() {
            self.play(Cue::Leave, why == End::SignedOut);
        }
        let Some(mut active) = self.current.take() else {
            return;
        };
        active.gate.ready = false;
        active.gate.muted = true;
        active.gate.holding = false;
        self.out.push(Effect::Audio(active.gate));
        if let Some(join) = &active.join {
            self.out.push(Effect::Disconnect);
            if join.ended().is_none() || join.release_channel() {
                if self.live {
                    self.out.push(Effect::VoiceState(join.leave_request()));
                } else if self.reconnect {
                    let session = join.session_id().into();
                    self.owed_leave = Some((join.leave_request(), session));
                }
            }
        }
        self.event(CallEvent::Ended { reason });
        self.refresh_incoming(now);
    }

    fn refresh_incoming(&mut self, now: Instant) {
        let current = self.current_channel();
        let incoming = self
            .rooms
            .iter()
            .find(|r| self.live && r.ringing && Some(&*r.channel) != current)
            .map(|r| r.channel.clone());
        if incoming != self.incoming {
            self.incoming = incoming.clone();
            self.event(CallEvent::Incoming(incoming));
        }
        self.update_ringing(now);
    }

    fn update_ringing(&mut self, now: Instant) {
        let calling = self
            .current
            .as_ref()
            .filter(|a| a.calling)
            .and_then(|a| a.target.channel().cloned());
        let tone = if calling.is_some() {
            Cue::Outgoing
        } else {
            Cue::Incoming
        };
        let Some(channel) = calling
            .or_else(|| self.incoming.clone())
            .filter(|_| self.live)
        else {
            self.stop_ringing();
            return;
        };
        let muted = self.muted_room(&channel, None);
        if self
            .ring
            .as_ref()
            .is_some_and(|r| r.channel == channel && r.tone == tone)
        {
            if self.silent() || muted {
                self.out.push(Effect::StopRingSound);
            }
            return;
        }
        self.stop_ringing();
        self.ring = Some(Ring {
            channel,
            tone,
            until: now + RING_TIMEOUT,
            next: now + RING_INTERVAL,
        });
        if !muted {
            self.play(tone, false);
        }
    }

    fn stop_ringing(&mut self) {
        if self.ring.take().is_some() {
            self.out.push(Effect::StopRingSound);
        }
    }

    fn set_member(&mut self, channel: &Id, user: &Id) {
        let ours = *user == self.self_id;
        let in_call = self.current_channel() == Some(&**channel);
        if let Some(room) = self.room_mut(channel) {
            if !room.listeners.contains(user) {
                room.listeners.push(user.clone());
            }
            if ours {
                room.ringing = false;
            }
        }
        if !ours
            && in_call
            && let Some(active) = &mut self.current
        {
            active.ring_on_join = false;
            active.calling = false;
        }
    }

    fn peer_sound(&mut self, user: &Id, before: Option<&Id>, after: Option<&Id>) {
        if before == after || *user == self.self_id {
            return;
        }
        let Some(active) = &self.current else {
            return;
        };
        if active.join.is_none() || !joined(active) || self.current_muted() {
            return;
        }
        let ours = active.target.channel().cloned();
        if after == ours.as_ref() {
            self.play(Cue::Join, false);
        } else if before == ours.as_ref() {
            self.play(Cue::Leave, false);
        }
    }

    fn guild_state(&mut self, guild: Id, user: Id, channel: Option<Id>) {
        let key = (guild, user.clone());
        let before = self.guild_voice.remove(&key);
        if let Some(channel) = &channel {
            self.guild_voice.insert(key, channel.clone());
        }
        self.peer_sound(&user, before.as_ref(), channel.as_ref());
    }

    fn private_state(&mut self, user: Id, data: &serde_json::Value, now: Instant) {
        let channel = data.str_("channel_id");
        let target = self.room(channel).map(|r| r.channel.clone());
        if !channel.is_empty() && target.is_none() {
            return;
        }
        let previous = self
            .rooms
            .iter()
            .find(|r| r.listeners.contains(&user))
            .map(|r| r.channel.clone());
        // A leave from a session we have since replaced must not clear this call.
        if user == self.self_id
            && channel.is_empty()
            && previous.is_some()
            && self.current_channel() == previous.as_deref()
            && self
                .current
                .as_ref()
                .and_then(|a| a.join.as_ref())
                .is_some_and(|j| data.str_("session_id") != j.session_id())
        {
            return;
        }
        if previous != target
            && let Some(previous) = &previous
            && let Some(room) = self.room_mut(previous)
        {
            room.listeners.retain(|id| *id != user);
        }
        if let Some(target) = &target {
            if let Some(room) = self.room_mut(target) {
                room.has_call = true;
            }
            self.set_member(target, &user);
        }
        if previous.is_none() && target.is_none() {
            return;
        }
        let hung_up = previous != target
            && user != self.self_id
            && previous.as_deref().is_some_and(|p| {
                self.current_channel() == Some(p) && self.room(p).is_some_and(|r| !r.group)
            });
        if hung_up {
            self.stop(End::HungUp, None, now);
        } else {
            self.peer_sound(&user, previous.as_ref(), target.as_ref());
        }
        if previous != target
            && let Some(left) = &previous
        {
            let in_call = self.current_channel() == Some(&**left);
            if let Some(room) = self.room_mut(left)
                && room.listeners.is_empty()
                && !room.ringing
                && !in_call
            {
                room.has_call = false;
            }
        }
        self.refresh_incoming(now);
    }

    fn call_event(&mut self, kind: &str, data: &serde_json::Value, now: Instant) {
        let Some(channel) = self
            .room(data.str_("channel_id"))
            .map(|r| r.channel.clone())
        else {
            return;
        };
        if kind == "CALL_DELETE" {
            if let Some(room) = self.room_mut(&channel) {
                room.has_call = false;
                room.ringing = false;
                room.listeners.clear();
            }
            if self.current_channel() == Some(&*channel) {
                self.stop(End::CallOver, None, now);
            }
        } else {
            if let Some(room) = self.room_mut(&channel) {
                room.has_call = true;
            }
            if data.field("voice_states").is_array() {
                let had_peer = self.has_peer(&channel);
                if let Some(room) = self.room_mut(&channel) {
                    room.listeners.clear();
                }
                for state in data.list("voice_states") {
                    if let Some(user) = state.id("user_id") {
                        self.set_member(&channel, &user);
                    }
                }
                if had_peer
                    && !self.has_peer(&channel)
                    && self.current_channel() == Some(&*channel)
                    && self.room(&channel).is_some_and(|r| !r.group)
                {
                    self.stop(End::HungUp, None, now);
                }
            }
            if data.field("ringing").is_array() {
                let ringing: Vec<&str> = data
                    .list("ringing")
                    .iter()
                    .filter_map(|v| v.as_str())
                    .collect();
                let in_call = self.current_channel() == Some(&*channel);
                let us = ringing.contains(&&*self.self_id);
                if let Some(room) = self.room_mut(&channel) {
                    room.ringing = us && !in_call;
                }
                if in_call
                    && ringing.is_empty()
                    && let Some(active) = &mut self.current
                {
                    active.calling = false;
                }
            }
        }
        self.refresh_incoming(now);
    }
}

/// Which of the reasons a join gives for being over this is.
fn ended_as(reason: &str) -> End {
    match reason {
        MOVED => End::Moved,
        SERVER_CHANGED => End::ServerChanged,
        "Call ended." => End::CallOver,
        _ => End::Failed,
    }
}

/// Signaling is up. A local rehearsal is always joined.
fn joined(active: &Active) -> bool {
    active.join.is_none() || active.status.connected
}
