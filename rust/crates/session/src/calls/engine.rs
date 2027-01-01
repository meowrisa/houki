//! The engine task: its handle, its loop, the user's commands and the call effects.

use super::contract::{CallCmd, CallSnapshot, CallTarget, CallUpdate, StartOptions};
use super::deps::{AnyConnector, AnyDatagrams, CallDeps, StreamRequest};
use super::local::{Memos, MicTest};
use super::playback::{Playback, Played};
use super::streams::{Event, Purpose, Streams};
use super::supervise;
use super::updates::{CallUpdates, Updates};
use super::view::Member;
use aaacord_net::Error;
use aaacord_net::error::Rejection;
use aaacord_net::gateway::VoiceHook;
use aaacord_state::settings::VoiceOptions;
use aaacord_state::{Layout, Settings};
use aaacord_types::diag::{self, CallFault};
use aaacord_types::{Access, GatewayEvent, Id, MAX_VOLUME, Text, UserStatus};
use aaacord_voice::audio::{AudioEngine, AudioLink};
use aaacord_voice::call::{CallError, CallEvent, Calls, Effect};
use aaacord_voice::cues::{Cue, CueSettings, choose, silenced};
use aaacord_voice::gateway::{
    Credentials, SessionError, SocketError, Status, Talkers, VoiceStateRequest,
};
use aaacord_voice::memo::{Memo, MemoError};
use aaacord_voice::transport::{Channels, Control};
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::{mpsc, oneshot, watch};
use tokio::task::JoinHandle;

/// The C# meter timer: push to talk, meters and speaking indicators.
pub const POLL_INTERVAL: Duration = Duration::from_millis(80);
/// A microphone test stops by itself.
pub const TEST_LIMIT: Duration = Duration::from_secs(60);
/// How long a closing engine waits for its tasks before cancelling them.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(2);
const STATE_FAILED: &str = "Voice state update failed. Audio stopped.";

pub(super) fn now() -> Instant {
    tokio::time::Instant::now().into_std()
}

/// The preferences a call reads. Rebuild and send it when settings or layout change.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CallSettings {
    pub voice: VoiceOptions,
    pub sounds: CueSettings,
    /// Do not disturb silences rings.
    pub dnd: bool,
    pub auto_reconnect: bool,
    /// Muted channel and guild ids, plus `dm`.
    pub muted_rooms: HashSet<Id>,
    /// Saved volume per participant, 0 to [`MAX_VOLUME`].
    pub volumes: HashMap<Id, i32>,
}

impl CallSettings {
    pub fn new(settings: &Settings, layout: &Layout) -> Self {
        let mut voice = settings.audio.clone();
        voice.normalize();
        Self {
            voice,
            sounds: CueSettings {
                notify_sound: settings.notify_sound,
                sound_volume: settings.sound_volume,
                notify_none: settings.notify_none,
                message_pings: settings.message_pings,
                ring_sounds: settings.ring_sounds,
                voice_sounds: settings.voice_sounds,
                disconnect_sounds: settings.disconnect_sounds,
                ping_enabled: settings.ping_sound_enabled,
                mention_enabled: settings.mention_sound_enabled,
                join_enabled: settings.join_sound_enabled,
                leave_enabled: settings.leave_sound_enabled,
                mute_enabled: settings.mute_sounds.0,
                call_enabled: settings.call_sound_enabled,
                ping_sound: settings.ping_sound.clone(),
                mention_sound: settings.mention_sound.clone(),
                join_sound: settings.join_sound.clone(),
                leave_sound: settings.leave_sound.clone(),
                disconnect_sound: settings.disconnect_sound.clone(),
                call_sound: settings.call_sound.clone(),
            },
            dnd: settings.presence == UserStatus::DoNotDisturb,
            auto_reconnect: settings.auto_reconnect,
            muted_rooms: layout.muted.iter().cloned().collect(),
            volumes: layout
                .volumes
                .iter()
                .map(|(id, volume)| (id.clone(), (*volume).clamp(0, MAX_VOLUME)))
                .collect(),
        }
    }
}

enum Input {
    Command(CallCmd),
    Gateway(GatewayEvent),
    Voice { kind: Text, data: Arc<Value> },
    Disconnected(SystemTime),
    Closed,
    Focus(bool),
    Settings(Box<CallSettings>),
    Access { channel: Id, access: Option<Access> },
    Notify(Cue),
    Shutdown(oneshot::Sender<()>),
}

/// What the engine's own tasks report.
pub(super) enum Report {
    Status {
        call: u64,
        transport: u64,
        status: Status,
    },
    Stopped {
        call: u64,
        transport: u64,
        result: Result<(), SessionError>,
    },
    StateFailed {
        call: u64,
        request: VoiceStateRequest,
        error: Error,
    },
    Ring {
        call: u64,
        result: Result<(), Error>,
    },
    Declined(Result<(), Error>),
    Memo {
        epoch: u64,
        result: Result<Memo, MemoError>,
    },
    Stream(Event),
    Playback {
        id: u64,
        played: Played,
    },
}

/// The only way to drive a [`CallEngine`]. Dropping it closes the engine.
pub struct CallHandle {
    inbox: mpsc::UnboundedSender<Input>,
    timer: Arc<AtomicBool>,
}

struct Hook(mpsc::WeakUnboundedSender<Input>);

impl Hook {
    fn send(&self, input: Input) {
        if let Some(inbox) = self.0.upgrade() {
            let _ = inbox.send(input);
        }
    }
}

impl VoiceHook for Hook {
    fn dispatch(&self, kind: &str, data: &Arc<Value>) {
        self.send(Input::Voice {
            kind: kind.into(),
            data: data.clone(),
        });
    }

    fn disconnected(&self, since: SystemTime) {
        self.send(Input::Disconnected(since));
    }

    fn closed(&self) {
        self.send(Input::Closed);
    }
}

impl CallHandle {
    fn input(&self, input: Input) {
        let _ = self.inbox.send(input);
    }

    pub fn command(&self, command: CallCmd) {
        self.input(Input::Command(command));
    }

    /// One main-gateway event, including `READY`, `RECONNECTING` and `RESUMED`.
    pub fn gateway(&self, event: GatewayEvent) {
        self.input(Input::Gateway(event));
    }

    /// For [`aaacord_net::rest::Session::set_voice_hook`].
    pub fn voice_hook(&self) -> Arc<dyn VoiceHook> {
        Arc::new(Hook(self.inbox.downgrade()))
    }

    /// Whether our window is focused. Unfocused until told.
    pub fn focus(&self, focused: bool) {
        self.input(Input::Focus(focused));
    }

    pub fn settings(&self, settings: CallSettings) {
        self.input(Input::Settings(Box::new(settings)));
    }

    /// The permissions of a voice channel changed; `None` when it is gone or hidden.
    pub fn access(&self, channel: Id, access: Option<Access>) {
        self.input(Input::Access { channel, access });
    }

    /// A message ping or mention, subject to deafen, do not disturb and sound settings.
    /// Muted rooms are the caller's decision.
    pub fn notify(&self, cue: Cue) {
        self.input(Input::Notify(cue));
    }

    /// Ends the call, closes every device, discards any recording and waits for the
    /// engine's tasks.
    pub async fn shutdown(&self) {
        let (done, finished) = oneshot::channel();
        self.input(Input::Shutdown(done));
        let _ = finished.await;
    }

    /// For the idle guard: a call, ring, test or recording has a timer armed.
    pub fn has_active_timer(&self) -> bool {
        self.timer.load(Ordering::SeqCst)
    }
}

/// Main-gateway writes, sent one at a time in this order.
pub(super) enum Outbound {
    Voice {
        call: u64,
        request: VoiceStateRequest,
    },
    Stream {
        stream: u64,
        purpose: Purpose,
        request: StreamRequest,
    },
}

/// The devices and transport of one call.
pub(super) struct Media {
    pub call: u64,
    pub audio: AudioEngine,
    pub talkers: Talkers,
    control: Option<mpsc::Sender<Control>>,
    /// What the current voice connection identified with; streams build on it.
    pub credentials: Option<Credentials>,
    /// Numbers the call's transports, so a replaced one's late reports are dropped.
    transport: u64,
    task: Option<JoinHandle<()>>,
    ring: Option<JoinHandle<()>>,
    /// Sequence numbers of the local rehearsal.
    echo: u16,
}

pub struct CallEngine {
    inbox: mpsc::UnboundedReceiver<Input>,
    reports: mpsc::UnboundedReceiver<Report>,
    state: State,
}

/// Everything but the channels the loop waits on.
pub(super) struct State {
    pub deps: CallDeps,
    pub settings: CallSettings,
    pub calls: Calls,
    pub self_id: Id,
    /// The main gateway is ready.
    pub live: bool,
    /// Voice dispatches held until `READY` or `RESUMED` has seeded the state.
    pub held: Option<Vec<(Text, Arc<Value>)>>,
    /// How many of them, from the first, came on a connection that has ended since.
    pub missed: usize,
    /// Registered DMs and group DMs.
    pub private: HashMap<Id, bool>,
    /// (guild or empty, user) to where they are and how.
    pub members: HashMap<(Id, Id), Member>,
    /// `CALL_DELETE`s taken from the hook whose queued copy is still to come.
    pub deleted_calls: HashSet<Id>,
    pub ready_guilds: Vec<Id>,
    pub media: Option<Media>,
    /// Numbers calls, so late reports about an old one are dropped.
    call: u64,
    retired: Vec<JoinHandle<()>>,
    pub requests: mpsc::UnboundedSender<Outbound>,
    queued: Option<mpsc::UnboundedReceiver<Outbound>>,
    pub report: mpsc::UnboundedSender<Report>,
    pub updates: Updates,
    pub last: Arc<CallSnapshot>,
    pub focused: bool,
    pub meters: bool,
    /// Meters showed something that still has to be cleared.
    pub metered: bool,
    pub poll_at: Option<Instant>,
    pub voiced_until: Option<Instant>,
    pub test: Option<MicTest>,
    pub memos: Memos,
    pub streams: Streams,
    pub playback: Playback,
    timer: Arc<AtomicBool>,
}

enum Wake {
    Report(Option<Report>),
    Input(Option<Input>),
    Timer,
    Echo,
}

impl CallEngine {
    /// Opens nothing. Run the engine on a Tokio runtime with [`CallEngine::run`].
    pub fn new(deps: CallDeps, settings: CallSettings) -> (Self, CallHandle, CallUpdates) {
        let (inbox_tx, inbox) = mpsc::unbounded_channel();
        let (report, reports) = mpsc::unbounded_channel();
        let (requests, queued) = mpsc::unbounded_channel();
        let (updates, updates_rx) = CallUpdates::channel();
        let timer = Arc::new(AtomicBool::new(false));
        let state = State {
            calls: new_calls("".into(), &settings),
            deps,
            settings,
            self_id: "".into(),
            live: false,
            held: Some(Vec::new()),
            missed: 0,
            private: HashMap::new(),
            members: HashMap::new(),
            deleted_calls: HashSet::new(),
            ready_guilds: Vec::new(),
            media: None,
            call: 0,
            retired: Vec::new(),
            requests,
            queued: Some(queued),
            report,
            updates,
            last: Arc::default(),
            focused: false,
            meters: false,
            metered: false,
            poll_at: None,
            voiced_until: None,
            test: None,
            memos: Memos::default(),
            streams: Streams::default(),
            playback: Playback::default(),
            timer: timer.clone(),
        };
        let engine = Self {
            inbox,
            reports,
            state,
        };
        let handle = CallHandle {
            inbox: inbox_tx,
            timer,
        };
        (engine, handle, updates_rx)
    }

    /// Runs until [`CallHandle::shutdown`] or until the handle is dropped.
    pub async fn run(self) {
        let Self {
            mut inbox,
            mut reports,
            mut state,
        } = self;
        // Gateway writes keep their order and never hold the engine.
        let sender = state.queued.take().map(|mut queued| {
            let signal = state.deps.signal.clone();
            let report = state.report.clone();
            tokio::spawn(async move {
                while let Some(outbound) = queued.recv().await {
                    let sent = match outbound {
                        Outbound::Voice { call, request } => signal
                            .voice_state(request.clone())
                            .await
                            .err()
                            .map(|error| Report::StateFailed {
                                call,
                                request,
                                error,
                            }),
                        Outbound::Stream {
                            stream,
                            purpose,
                            request,
                        } => {
                            let result = signal.stream(request).await;
                            Some(Report::Stream(Event::Sent {
                                stream,
                                purpose,
                                result,
                            }))
                        }
                    };
                    if let Some(sent) = sent {
                        let _ = report.send(sent);
                    }
                }
            })
        });
        let done = loop {
            let deadline = state.deadline();
            let echo = state.echo_link();
            let wake = tokio::select! {
                biased;
                report = reports.recv() => Wake::Report(report),
                () = async {
                    match deadline {
                        Some(at) => tokio::time::sleep_until(at.into()).await,
                        None => std::future::pending().await,
                    }
                } => Wake::Timer,
                input = inbox.recv() => Wake::Input(input),
                () = async {
                    match &echo {
                        Some(link) => link.changed().await,
                        None => std::future::pending().await,
                    }
                } => Wake::Echo,
            };
            match wake {
                Wake::Report(Some(report)) => state.report(report),
                Wake::Report(None) => {}
                Wake::Input(Some(Input::Shutdown(done))) => break Some(done),
                Wake::Input(Some(input)) => state.input(input),
                Wake::Input(None) => break None,
                Wake::Timer => state.timer(),
                Wake::Echo => state.echo(),
            }
            state.settle();
        };
        state.close(sender).await;
        if let Some(done) = done {
            let _ = done.send(());
        }
    }
}

pub(super) fn new_calls(self_id: Id, settings: &CallSettings) -> Calls {
    let time = now();
    let mut calls = Calls::new(self_id, settings.voice.clone());
    let _ = calls.set_dnd(settings.dnd, time);
    let _ = calls.set_muted_rooms(settings.muted_rooms.clone(), time);
    let _ = calls.set_reconnect(settings.auto_reconnect, time);
    calls
}

impl State {
    fn input(&mut self, input: Input) {
        match input {
            Input::Command(command) => self.command(command),
            Input::Gateway(event) => self.gateway(&event),
            Input::Voice { kind, data } => self.voice(kind, data),
            Input::Disconnected(since) => self.disconnected(since),
            Input::Closed => self.gateway_closed(),
            Input::Focus(focused) => {
                self.focused = focused;
                // Background push to talk keeps reading the key, so it keeps its state.
                if !focused && self.calls.gate().is_some_and(|g| !g.options.background_ptt) {
                    let effects = self.calls.hold(false);
                    self.apply(effects);
                }
            }
            Input::Settings(settings) => self.settings(*settings),
            Input::Access { channel, access } => self.access(&channel, access),
            Input::Notify(cue) => self.notify(cue),
            // Handled by the loop.
            Input::Shutdown(_) => {}
        }
    }

    /// A sound asked for from outside a call's own state.
    fn notify(&mut self, cue: Cue) {
        let deafened = self
            .calls
            .gate()
            .is_some_and(|g| g.deafened || g.server_deafened);
        if !silenced(cue, self.settings.dnd, deafened) {
            self.play(cue, false);
        }
    }

    fn command(&mut self, command: CallCmd) {
        match command {
            CallCmd::Join { target, options } => self.join(target, options, false),
            CallCmd::Answer { channel, options } => {
                self.join(CallTarget::Private { channel }, options, true);
            }
            CallCmd::Decline { channel } => {
                let effects = self.calls.decline(&channel, now());
                self.apply(effects);
            }
            CallCmd::Leave => {
                let effects = self.calls.leave(now());
                self.apply(effects);
            }
            CallCmd::Mute(muted) => {
                let effects = self.calls.set_muted(muted, now());
                self.apply(effects);
                self.announce_local_mic();
            }
            CallCmd::Deafen(deafened) => {
                let effects = self.calls.set_deafened(deafened, now());
                self.apply(effects);
            }
            CallCmd::Cue(cue) => self.notify(cue),
            CallCmd::Talk(down) => {
                if self.focused || !down {
                    let effects = self.calls.hold(down);
                    self.apply(effects);
                }
            }
            CallCmd::Options(mut options) => {
                options.normalize();
                self.options(options);
            }
            CallCmd::Volume { user, percent } => {
                let percent = percent.clamp(0, MAX_VOLUME);
                self.set_volume(&user, percent);
                self.settings.volumes.insert(user, percent);
            }
            CallCmd::Meters(on) => self.meters = on,
            CallCmd::ListDevices => self.list_devices(),
            CallCmd::TestMicrophone(on) => self.test_microphone(on),
            CallCmd::RecordMemo => self.record_memo(),
            CallCmd::FinishMemo => self.finish_memo(),
            CallCmd::CancelMemo => self.cancel_memo(),
            CallCmd::PlayMemo(data) => self.play_memo(data),
            CallCmd::StopMemo => self.stop_memo(),
            CallCmd::ListSources => self.list_sources(),
            CallCmd::Thumbnail { source, max } => self.thumbnail(source, max),
            command @ (CallCmd::Preview { .. }
            | CallCmd::StopPreview
            | CallCmd::GoLive { .. }
            | CallCmd::PauseStream(_)
            | CallCmd::StopStream
            | CallCmd::Watch { .. }
            | CallCmd::StopWatching { .. }
            | CallCmd::StreamVolume { .. }) => self.stream_command(command),
        }
    }

    pub fn send(&self, update: CallUpdate) {
        self.updates.send(update);
    }

    pub fn notice(&self, text: &str) {
        self.send(CallUpdate::Notice(text.into()));
    }

    pub fn fail(&self, text: &str) {
        self.send(CallUpdate::Failed(text.into()));
    }

    /// The only path that opens a call: an explicit `Join` or `Answer`.
    fn join(&mut self, target: CallTarget, options: StartOptions, answer: bool) {
        if let Some(current) = self.calls.target() {
            if *current == target {
                return;
            }
            if answer {
                return self.fail(&CallError::Busy.to_string());
            }
        }
        // Refuse before leaving the current call for one that cannot start.
        if target != CallTarget::Local {
            if self.deps.guard.is_offline() {
                // Counted by the guard; nothing is built.
                let Err(refused) = self.deps.guard.resolve() else {
                    return;
                };
                return self.fail(&refused.to_string());
            }
            if !self.live {
                return self.fail(&CallError::NotLive.to_string());
            }
            if let CallTarget::Private { channel } = &target
                && (!self.private.contains_key(channel)
                    || answer && self.calls.incoming() != Some(channel))
            {
                return self.fail(&CallError::Unavailable.to_string());
            }
        }
        if self.memos.recording() {
            return self.fail("Finish or cancel the voice memo first.");
        }
        self.test = None;
        self.stop_memo();
        if self.calls.target().is_some() {
            let effects = self.calls.leave(now());
            self.apply(effects);
        }
        self.call += 1;
        self.voiced_until = None;
        self.media = Some(Media {
            call: self.call,
            audio: AudioEngine::new(self.deps.devices.clone()),
            talkers: Talkers::default(),
            credentials: None,
            transport: 0,
            control: None,
            task: None,
            ring: None,
            echo: 0,
        });
        for (user, percent) in &self.settings.volumes {
            self.set_volume(user, *percent);
        }
        let started = if answer {
            match &target {
                CallTarget::Private { channel } => self.calls.answer(channel, options, now()),
                _ => Err(CallError::Unavailable),
            }
        } else {
            self.calls.start(target, options, now())
        };
        match started {
            Ok(effects) => self.apply(effects),
            Err(error) => {
                self.media = None;
                self.fail(&error.to_string());
            }
        }
    }

    pub fn set_volume(&self, user: &str, percent: i32) {
        if let Some(media) = &self.media {
            media
                .audio
                .mixer()
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .set_volume(user, percent);
        }
    }

    fn options(&mut self, options: VoiceOptions) {
        self.settings.voice = options.clone();
        let effects = self.calls.set_options(options, now());
        self.apply(effects);
        self.retune_test();
    }

    fn settings(&mut self, next: CallSettings) {
        let previous = std::mem::replace(&mut self.settings, next);
        if previous.dnd != self.settings.dnd {
            let effects = self.calls.set_dnd(self.settings.dnd, now());
            self.apply(effects);
        }
        if previous.muted_rooms != self.settings.muted_rooms {
            let effects = self
                .calls
                .set_muted_rooms(self.settings.muted_rooms.clone(), now());
            self.apply(effects);
        }
        if previous.voice != self.settings.voice {
            self.options(self.settings.voice.clone());
        }
        if previous.auto_reconnect != self.settings.auto_reconnect {
            self.control(Control::CanResume(self.settings.auto_reconnect));
            let effects = self
                .calls
                .set_reconnect(self.settings.auto_reconnect, now());
            self.apply(effects);
        }
        for user in previous.volumes.keys() {
            if !self.settings.volumes.contains_key(user) {
                self.set_volume(user, 100);
            }
        }
        for (user, percent) in &self.settings.volumes {
            self.set_volume(user, *percent);
        }
    }

    /// Losing permission ends the call and closes the devices at once.
    fn access(&mut self, channel: &Id, access: Option<Access>) {
        self.stream_access(channel, access.is_none_or(|a| a.stream));
        if self.calls.target().and_then(CallTarget::channel) != Some(channel) {
            return;
        }
        let effects = match access {
            None => self.calls.channel_unavailable(channel, now()),
            Some(access) => {
                let server_muted = self.calls.gate().is_some_and(|g| g.server_muted);
                if access.join && (access.speak || server_muted) {
                    return;
                }
                diag::record(diag::Event::CallFault(CallFault::Permissions));
                self.calls
                    .failed("Voice permissions changed. Audio stopped.".into(), now())
            }
        };
        self.apply(effects);
    }

    /// Carries out effects in order, without waiting for anything.
    pub fn apply(&mut self, effects: Vec<Effect>) {
        for effect in effects {
            match effect {
                Effect::Audio(gate) => {
                    let Some(media) = &mut self.media else {
                        continue;
                    };
                    if let Err(error) = media.audio.configure(gate)
                        && self.calls.target().is_some()
                    {
                        diag::record(diag::Event::CallFault(CallFault::Device));
                        // The rest of this batch belongs to a call that just failed.
                        return self.failed(error.to_string());
                    }
                }
                Effect::VoiceState(request) => {
                    let call = self.call;
                    let _ = self.requests.send(Outbound::Voice { call, request });
                }
                Effect::Connect(credentials) => {
                    if let Err(reason) = self.connect(credentials) {
                        diag::record(diag::Event::CallFault(CallFault::Setup));
                        return self.failed(reason);
                    }
                }
                Effect::Disconnect => self.stop_transport(),
                Effect::EndStreams => self.replace_streams(),
                Effect::Restrictions { muted, deafened } => {
                    self.control(Control::Restrictions { muted, deafened });
                }
                Effect::Ring { channel } => {
                    let call = self.call;
                    let request = self.deps.signal.ring(channel);
                    let report = self.report.clone();
                    if let Some(media) = &mut self.media {
                        media.ring = Some(tokio::spawn(async move {
                            let result = request.await;
                            let _ = report.send(Report::Ring { call, result });
                        }));
                    }
                }
                Effect::StopRinging { channel } => {
                    let request = self.deps.signal.stop_ringing(channel);
                    let report = self.report.clone();
                    tokio::spawn(async move {
                        let _ = report.send(Report::Declined(request.await));
                    });
                }
                Effect::Cue { cue, disconnect } => self.play(cue, disconnect),
                Effect::StopRingSound => self.deps.cues.stop_ring(),
                Effect::Event(event) => self.announce(event),
            }
        }
    }

    pub fn failed(&mut self, reason: String) {
        let effects = self.calls.failed(reason, now());
        self.apply(effects);
    }

    fn play(&mut self, cue: Cue, disconnect: bool) {
        if let Some(sound) = choose(cue, disconnect, &self.settings.sounds) {
            let ring = matches!(cue, Cue::Incoming | Cue::Outgoing);
            self.deps.cues.set_output(&self.settings.voice.output);
            self.deps.cues.play(sound, ring);
        }
    }

    fn control(&mut self, control: Control) {
        if let Some(sender) = self.media.as_ref().and_then(|m| m.control.as_ref())
            && let Err(mpsc::error::TrySendError::Full(_)) = sender.try_send(control)
        {
            // A restriction that cannot be delivered must not be ignored.
            diag::record(diag::Event::CallFault(CallFault::ControlLost));
            self.failed("Lost the voice server connection. Rejoin to retry.".into());
        }
    }

    fn connect(&mut self, credentials: Credentials) -> Result<(), String> {
        let dave = (self.deps.dave)().map_err(|error| error.to_string())?;
        let connector = AnyConnector((self.deps.connector)());
        let datagrams = AnyDatagrams((self.deps.datagrams)());
        let resume = self.settings.auto_reconnect;
        let report = self.report.clone();
        let Some(media) = &mut self.media else {
            return Ok(());
        };
        media.credentials = Some(credentials.clone());
        media.transport += 1;
        let transport = media.transport;
        let (control, commands) = mpsc::channel(64);
        // The channel is empty, so this cannot fail.
        let _ = control.try_send(Control::CanResume(resume));
        let (status, _) = watch::channel(Status::default());
        media.control = Some(control);
        media.talkers = Talkers::default();
        let call = media.call;
        let channels = Channels {
            control: commands,
            status,
            talkers: media.talkers.clone(),
        };
        let link = media.audio.link();
        media.task = Some(tokio::spawn(async move {
            let changed = |status| {
                let _ = report.send(Report::Status {
                    call,
                    transport,
                    status,
                });
            };
            let result = supervise::run(
                credentials,
                dave,
                connector,
                datagrams,
                link,
                channels,
                changed,
            )
            .await;
            let _ = report.send(Report::Stopped {
                call,
                transport,
                result,
            });
        }));
        Ok(())
    }

    /// Stops the call's transport at once: nothing of it may reach the mixer or us.
    fn stop_transport(&mut self) {
        let Some(media) = &mut self.media else {
            return;
        };
        media.control = None;
        media.credentials = None;
        media.transport += 1;
        media
            .audio
            .mixer()
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .reset();
        if let Some(task) = media.task.take() {
            task.abort();
            self.track(task);
        }
    }

    fn announce(&mut self, event: CallEvent) {
        let local = self.calls.target() == Some(&CallTarget::Local);
        match event {
            CallEvent::Joining { muted: true } => self.notice("Joining voice muted…"),
            CallEvent::Joining { muted: false } => self.notice("Joining voice…"),
            CallEvent::Connected if local => {
                self.notice("Unmute to test. Headphones recommended.");
            }
            CallEvent::Connected => self.notice("Voice connected"),
            CallEvent::Reconnecting => self.notice("Reconnecting voice…"),
            CallEvent::Ended { reason } => {
                self.retire();
                match reason {
                    Some(reason) => self.send(CallUpdate::Failed(reason.into())),
                    None => self.notice("Left voice"),
                }
            }
            CallEvent::RingFailed => {
                self.notice("Connected, but couldn’t ring the other participants.");
            }
            CallEvent::Ready | CallEvent::WaitingForPeers { .. } | CallEvent::Incoming(_) => {}
        }
    }

    fn announce_local_mic(&self) {
        if self.calls.target() != Some(&CallTarget::Local) {
            return;
        }
        match self.calls.gate().map(|g| g.muted) {
            Some(true) => self.notice("Microphone muted."),
            Some(false) => self.notice("Microphone on. Headphones recommended."),
            None => {}
        }
    }

    /// A task the engine waits for when it closes.
    pub fn track(&mut self, task: JoinHandle<()>) {
        self.retired.retain(|task| !task.is_finished());
        self.retired.push(task);
    }

    /// Closes the devices now; the transport winds down on its own.
    fn retire(&mut self) {
        self.end_streams();
        self.voiced_until = None;
        let Some(mut media) = self.media.take() else {
            return;
        };
        media.audio.close();
        media.control = None;
        if let Some(ring) = media.ring.take() {
            ring.abort();
        }
        self.retired.retain(|task| !task.is_finished());
        self.retired.extend(media.task.take());
    }

    fn report(&mut self, report: Report) {
        let current = |call: u64| self.media.as_ref().is_some_and(|m| m.call == call);
        let live = |call: u64, transport: u64| {
            let media = self.media.as_ref();
            media.is_some_and(|m| m.call == call && m.transport == transport)
        };
        match report {
            Report::Status {
                call,
                transport,
                status,
            } if live(call, transport) => {
                let effects = self.calls.transport(status, now());
                self.apply(effects);
            }
            Report::Stopped {
                call,
                transport,
                result: Err(error),
            } if live(call, transport) => {
                let (loss, fault) = (error.loss(), error.fault());
                let reason = match error {
                    SessionError::Socket(SocketError::Closed(4017)) => {
                        "Discord rejected this voice encryption version.".into()
                    }
                    other => other.to_string(),
                };
                let effects = self.calls.transport_failed(loss, fault, reason, now());
                self.apply(effects);
            }
            Report::StateFailed {
                error: Error::SessionRejected(why),
                ..
            }
            | Report::Ring {
                result: Err(Error::SessionRejected(why)),
                ..
            }
            | Report::Declined(Err(Error::SessionRejected(why))) => self.rejected(why),
            // The connection broke under the write: the resume publishes the latest.
            Report::StateFailed {
                call,
                request,
                error: Error::NotConnected | Error::Uncertain(_),
            } if self.settings.auto_reconnect && call == self.call => {
                if request.channel.is_none() {
                    self.calls.leave_unsent(request);
                }
            }
            // A refused leave has nothing left to stop.
            Report::StateFailed { call, request, .. }
                if current(call) && request.channel.is_some() =>
            {
                diag::record(diag::Event::CallFault(CallFault::StateRefused));
                self.failed(STATE_FAILED.into());
            }
            Report::Ring {
                call,
                result: Err(_),
            } if current(call) => {
                let effects = self.calls.ring_failed(now());
                self.apply(effects);
            }
            Report::Declined(Err(_)) => self.notice("Couldn’t decline on other devices."),
            Report::Memo { epoch, result } => self.memo_ready(epoch, result),
            Report::Stream(event) => self.stream_event(event),
            Report::Playback { id, played } => self.played(id, played),
            Report::Status { .. }
            | Report::Stopped { .. }
            | Report::StateFailed { .. }
            | Report::Ring { .. }
            | Report::Declined(Ok(())) => {}
        }
    }

    /// Discord ended the session: the call ends and nothing else is sent.
    pub fn rejected(&mut self, why: Rejection) {
        self.cancel_memo();
        self.test = None;
        self.stop_memo();
        self.failed(why.reason().into());
        self.disconnected(SystemTime::now());
    }

    /// The gateway task ended for good.
    fn gateway_closed(&mut self) {
        self.disconnected(SystemTime::now());
        let effects = self.calls.gateway_closed(now());
        self.apply(effects);
    }

    /// The gateway is ready and the held dispatches have been applied.
    pub fn resync(&mut self, new_session: bool) {
        self.resume_streams(new_session);
        let effects = self.calls.resync(now());
        self.apply(effects);
    }

    /// When the engine next has to act on its own.
    fn deadline(&self) -> Option<Instant> {
        [
            self.calls.next_tick(),
            self.poll_at,
            self.test.as_ref().map(|t| t.until),
            self.streams.deadline(),
        ]
        .into_iter()
        .flatten()
        .min()
    }

    fn timer(&mut self) {
        let time = now();
        if self.calls.next_tick().is_some_and(|at| time >= at) {
            let effects = self.calls.tick(time);
            self.apply(effects);
        }
        self.streams_timer(time);
        if self.test.as_ref().is_some_and(|t| time >= t.until) {
            self.test = None;
        }
        if self.poll_at.is_some_and(|at| time >= at) {
            self.poll_at = None;
            self.poll();
        }
    }

    /// Re-arms the poll and publishes what changed.
    fn settle(&mut self) {
        self.sync_streams();
        if self.wants_poll() {
            self.poll_at.get_or_insert_with(|| now() + POLL_INTERVAL);
        } else {
            self.poll_at = None;
        }
        self.clear_meters();
        self.publish();
        self.timer.store(
            self.deadline().is_some() || self.streams.active() || self.playback.playing(),
            Ordering::SeqCst,
        );
    }

    /// The microphone or mixer that needs echoing back.
    fn echo_link(&self) -> Option<AudioLink> {
        match (&self.media, &self.test) {
            (Some(media), _) if self.calls.target() == Some(&CallTarget::Local) => {
                Some(media.audio.link())
            }
            (_, Some(test)) => Some(test.audio.link()),
            _ => None,
        }
    }

    fn echo(&mut self) {
        let Some(link) = self.echo_link() else {
            return;
        };
        let local = self.calls.target() == Some(&CallTarget::Local);
        if link.device_failed() {
            if local {
                self.failed("Audio device disconnected.".into());
            } else {
                self.test_failed();
            }
        } else if local && let Some(media) = &mut self.media {
            link.echo(&mut media.echo);
        } else if let Some(test) = &mut self.test {
            link.echo(&mut test.sequence);
        }
    }

    async fn close(mut self, sender: Option<JoinHandle<()>>) {
        self.test = None;
        self.cancel_memo();
        self.stop_memo();
        self.forget_thumbnails();
        self.held = Some(Vec::new());
        let effects = self.calls.reset(now());
        self.apply(effects);
        self.retire();
        self.settle();
        for task in std::mem::take(&mut self.retired) {
            finish(task).await;
        }
        // Let the queued leave go out while the session is still open.
        drop(self.requests);
        if let Some(sender) = sender {
            finish(sender).await;
        }
        self.timer.store(false, Ordering::SeqCst);
    }
}

async fn finish(mut task: JoinHandle<()>) {
    if tokio::time::timeout(CLOSE_TIMEOUT, &mut task)
        .await
        .is_err()
    {
        task.abort();
        let _ = task.await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::calls::{CallSignal, CuePlayer, GlobalKeys, SignalFuture};
    use crate::transport::TransportGuard;
    use aaacord_voice::cues::Sound;
    use aaacord_voice::devices::fake::FakeDevices;

    /// Nothing here is reached: the call has no transport of its own.
    struct Inert;

    impl CallSignal for Inert {
        fn voice_state(&self, _: VoiceStateRequest) -> SignalFuture {
            Box::pin(async { Ok(()) })
        }
        fn ring(&self, _: Id) -> SignalFuture {
            Box::pin(async { Ok(()) })
        }
        fn stop_ringing(&self, _: Id) -> SignalFuture {
            Box::pin(async { Ok(()) })
        }
        fn stream(&self, _: StreamRequest) -> SignalFuture {
            Box::pin(async { Ok(()) })
        }
    }

    impl CuePlayer for Inert {
        fn play(&mut self, _: Sound, _: bool) {}
        fn stop_ring(&mut self) {}
    }

    #[test]
    // The codecs are a unit struct on Linux only.
    #[cfg_attr(target_os = "linux", allow(clippy::default_constructed_unit_structs))]
    fn a_replaced_transport_cannot_report_on_the_same_call() {
        let devices = Arc::new(FakeDevices::new());
        let deps = CallDeps {
            guard: Arc::new(TransportGuard::offline()),
            connector: Box::new(|| unreachable!()),
            datagrams: Box::new(|| unreachable!()),
            devices: devices.clone(),
            dave: Box::new(|| unreachable!()),
            keys: Box::new(GlobalKeys),
            cues: Box::new(Inert),
            capture: Arc::new(aaacord_video::FakeCapture::default()),
            codecs: Arc::new(aaacord_video::SystemCodecs::default()),
            signal: Arc::new(Inert),
        };
        let (mut engine, _handle, _updates) = CallEngine::new(deps, CallSettings::default());
        let state = &mut engine.state;
        let room = CallTarget::Guild {
            guild: "1".into(),
            channel: "2".into(),
        };
        let _ = state.calls.set_live(true, now());
        let _ = state.calls.start(room, Default::default(), now());
        state.call = 1;
        state.media = Some(Media {
            call: 1,
            audio: AudioEngine::new(devices),
            talkers: Talkers::default(),
            control: None,
            credentials: None,
            transport: 3,
            task: None,
            ring: None,
            echo: 0,
        });
        let stopped = |transport| Report::Stopped {
            call: 1,
            transport,
            result: Err(SessionError::Timeout),
        };

        state.report(stopped(1));
        assert!(state.calls.target().is_some());
        state.report(stopped(3));
        assert!(state.calls.target().is_none());
    }
}
