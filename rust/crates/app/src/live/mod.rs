//! Background Tokio bridge connecting [`aaacord_session::SessionController`] to the GPUI
//! [`Store`](crate::store::Store) and UI panes.
//!
//! Design:
//! - [`LiveBridge::offline`] keeps `TransportGuard::offline()` and spawns **no** Tokio thread.
//! - [`LiveBridge::with_guard`] runs a single lightweight Tokio worker thread owning
//!   [`SessionController`], optional [`AccountsManager`] (explicit path only — never
//!   `%LOCALAPPDATA%\RelayDiscord`), [`EmailAuthController`], and [`RemoteAuthController`].
//! - Wakeup is strictly event-driven over an unbounded Tokio channel (`rx.recv().await`).
//!   **Zero** idle polling or timers.
//! - Never logs tokens, message text, key material, or user IDs.

mod calls;
mod local;
pub mod models;
pub mod sink;

pub use calls::{CallDepsFactory, CallFeed, CallLink};
use local::Local;
pub use local::LocalOptions;
pub(crate) use local::launch_address;
pub use sink::LiveSink;

use crate::social::FriendEntry;
use aaacord_directory::UserCache;
use aaacord_net::accounts::StoredAccount;
use aaacord_net::api::{CommandValue, InviteInfo, ModalSubmit, Target};
use aaacord_net::cooldown::Cooldowns;
use aaacord_net::email_auth::{AuthMethods, AuthResult, MfaMethod as NetMfaMethod};
use aaacord_net::error::Rejection;
use aaacord_net::identity::Identity;
use aaacord_net::remote_auth::{RemoteAuthError, RemoteAuthStage, RemoteAuthUpdate};
use aaacord_net::secret::Secret;
use aaacord_net::transport::BoxFuture;
use aaacord_session::{
    AccountSlot, AccountStoreError, AccountsManager, ActivityHit, AlertList, ConnectError,
    ControllerState, Dropped, EmailAuthController, EmailFlowError, NotificationItem,
    PresenceAction, QrRunner, SendOutcome, SessionController, SessionUpdate, TransportGuard,
    TransportGuardError, actions, should_clear_session_key,
};
use aaacord_state::{
    IndexMap, Layout, Settings, Workspace,
    alerts::Ping,
    workspace::{Group, QueuedSend},
};
use aaacord_types::{
    Channel, Id, Post, Reaction, Relationship, User, UserStatus, VoiceMember,
    activity::OwnActivity, compare_ids,
};
use chrono::Utc;
use std::path::{Path, PathBuf};
use std::sync::mpsc::RecvTimeoutError;
use std::sync::{
    Arc, OnceLock,
    atomic::{AtomicBool, AtomicU64, Ordering},
};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

/// GIFs asked for at a time.
const GIF_PAGE: u32 = 24;

/// The account to sign in with at startup: the last one used, else the first with a sign-in.
/// `None` when the settings say not to, or nothing has one.
pub fn startup_account<'a>(
    slots: &'a [AccountSlot],
    settings: &Settings,
) -> Option<&'a AccountSlot> {
    if !settings.connect_on_startup {
        return None;
    }
    let signed_in = || slots.iter().filter(|slot| slot.session_key.is_some());
    signed_in()
        .find(|slot| *slot.id == *settings.last_account_id)
        .or_else(|| signed_in().next())
}

/// Explicit accounts file path placed beside the dev settings file.
/// Never references `%LOCALAPPDATA%\RelayDiscord`.
pub fn accounts_path_beside(settings_path: &Path) -> PathBuf {
    let mut name = settings_path.as_os_str().to_owned();
    name.push(".accounts");
    PathBuf::from(name)
}

/// Wrapper allowing `Arc<dyn QrRunner>` to satisfy `RemoteAuthController::start<R: QrRunner>`.
struct DynQrRunner(Arc<dyn QrRunner>);

impl QrRunner for DynQrRunner {
    fn run<'a>(
        &'a self,
        update: &'a (dyn Fn(RemoteAuthUpdate) + Send + Sync),
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<Secret, RemoteAuthError>> {
        self.0.run(update, cancel)
    }
}

/// Snapshot of a single room sent to GPUI when the reducer modifies its messages or metadata.
#[derive(Clone, Debug)]
pub struct RoomDelta {
    pub id: Id,
    pub group_id: Id,
    pub group_name: aaacord_types::Text,
    pub channel: Channel,
    pub unread: u32,
    pub loaded: bool,
    pub loading: bool,
    pub at_latest: bool,
    pub history_end: bool,
    pub messages: Vec<std::sync::Arc<Post>>,
    /// Who is in the voice channel or private call.
    pub listeners: IndexMap<Id, VoiceMember>,
    pub has_call: bool,
}

/// Snapshot of a single server group sent to GPUI when the reducer updates it.
#[derive(Clone, Debug)]
pub struct GroupDelta {
    pub group: Group,
}

/// Commands sent from the GPUI UI thread to the background Tokio actor.
pub enum BridgeCmd {
    Connect {
        token: Secret,
        account_name: String,
        expected_id: Option<String>,
    },
    SwitchAccount {
        token: Secret,
        account_name: String,
        expected_id: Option<String>,
    },
    Disconnect,
    /// Our window gained or lost focus.
    CallFocus(bool),
    SyncSettings(Box<Settings>),
    SyncLayout(Box<Layout>),
    SyncCurrent(Option<Id>),
    SyncTabs(Vec<Id>),
    MarkRead {
        channel_id: Id,
        explicit: bool,
        persist: bool,
    },
    SendDraft {
        room_id: Id,
        draft: QueuedSend,
    },
    ConfirmFirstSend,
    EditMessage {
        room_id: Id,
        message_id: Id,
        text: String,
    },
    DeleteMessage {
        room_id: Id,
        message_id: Id,
    },
    SetReaction {
        room_id: Id,
        message_id: Id,
        reaction: Reaction,
        add: bool,
    },
    SetPin {
        room_id: Id,
        message_id: Id,
        pin: bool,
    },
    LoadHistory {
        room_id: Id,
        older: bool,
    },
    LoadAround {
        room_id: Id,
        message_id: Id,
    },
    SetPresence(UserStatus),
    /// Sets the effective gateway presence (e.g., auto-away Idle) without changing `settings.presence`.
    SetEffectivePresence(UserStatus),
    ReportTyping {
        room_id: Id,
        focused: bool,
    },
    /// Invites the people in a room to what this account is doing.
    InviteToActivity {
        room_id: Id,
        /// `None` for the song that is playing.
        app_id: Option<Id>,
    },
    /// Asks someone to let this account into their game.
    AskToJoin {
        user_id: Id,
        app_id: Id,
    },
    /// Accepts an invitation.
    JoinActivity {
        user_id: Id,
        app_id: Id,
        room_id: Id,
        message_id: Id,
    },
    /// Plays what someone else hears, until told to stop.
    ListenAlong {
        user_id: Id,
    },
    StopListening,
    /// Looks up the address behind a button on someone's activity and opens it.
    OpenActivityButton {
        user_id: Id,
        app_id: Id,
        index: usize,
    },
    RosterShow {
        guild_id: Id,
        room_id: Id,
        is_thread: bool,
        list_id: Option<String>,
        first_row: usize,
        last_row: usize,
    },
    RosterHide,
    EmailLogin {
        login: String,
        password: Secret,
    },
    VerifyMfa {
        method: NetMfaMethod,
        ticket: Secret,
        login_instance_id: String,
        code: String,
    },
    SendSms {
        ticket: Secret,
    },
    StartQr {
        runner: Arc<dyn QrRunner>,
    },
    CancelQr,
    LoadAccounts,
    RemoveAccount(Id),
    SignOutAccount(Id),
    SaveAccount {
        id: Id,
        name: String,
        handle: String,
        avatar: String,
        token: Secret,
    },
    LoadFriends,
    AddFriend {
        username: String,
    },
    AcceptFriend {
        user_id: Id,
    },
    IgnoreFriend {
        user_id: Id,
    },
    RemoveFriend {
        user_id: Id,
    },
    CreateDm {
        user_id: Id,
    },
    LoadProfile {
        user_id: Id,
        guild_id: Option<Id>,
    },
    LoadMentions,
    /// Drops an alert by its channel and message, or with `None` the whole list.
    ForgetAlerts {
        list: AlertList,
        message: Option<(Id, Id)>,
    },
    SearchGuild {
        guild_id: Id,
        query: String,
        offset: u32,
    },
    LoadPins {
        channel_id: Id,
        before: Option<Id>,
    },
    LoadActiveThreads {
        guild_id: Id,
    },
    CreateThread {
        channel_id: Id,
        guild_id: Id,
        title: String,
        auto_archive: u32,
        kind: u8,
    },
    CreateForumPost {
        channel_id: Id,
        guild_id: Id,
        title: String,
        message: String,
        auto_archive: u32,
        tags: Vec<String>,
    },
    JoinThread {
        thread_id: Id,
    },
    LeaveThread {
        thread_id: Id,
    },
    /// The commands of a server, or those for direct messages.
    LoadCommands {
        guild_id: Option<Id>,
    },
    RunCommand {
        room: Id,
        guild_id: Option<Id>,
        command: Box<crate::tools::StagedCommand>,
        nonce: String,
    },
    /// Asks the app for values that match what has been typed for the next option.
    Autocomplete {
        room: Id,
        guild_id: Option<Id>,
        command: Box<crate::tools::StagedCommand>,
        query: String,
        nonce: String,
    },
    SubmitModal {
        modal: Box<crate::tools::CommandModal>,
        values: Vec<crate::tools::ModalFieldValue>,
        nonce: String,
    },
    /// The favorites of the account, which Discord keeps for its own client.
    LoadFavoriteGifs,
    /// Trending without a query.
    LoadGifs {
        query: Option<String>,
    },
    PreviewInvite {
        input: String,
    },
    AcceptInvite {
        input: String,
    },
    CreateServer {
        name: String,
    },
    LeaveServer {
        guild_id: Id,
    },
    CreateInvite {
        channel_id: Id,
    },
    RevokeInvite {
        code: String,
    },
    /// Your own nickname in a server; `None` clears it.
    SetNickname {
        guild_id: Id,
        nick: Option<String>,
    },
    Shutdown,
}

/// A message about an activity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActivitySend {
    /// See [`BridgeCmd::InviteToActivity`].
    Invite { room_id: Id, app_id: Option<Id> },
    /// See [`BridgeCmd::AskToJoin`].
    Ask { user_id: Id, app_id: Id },
}

impl From<ActivitySend> for BridgeCmd {
    fn from(send: ActivitySend) -> Self {
        match send {
            ActivitySend::Invite { room_id, app_id } => Self::InviteToActivity { room_id, app_id },
            ActivitySend::Ask { user_id, app_id } => Self::AskToJoin { user_id, app_id },
        }
    }
}

/// Snapshot of reducer state relevant to UI views (pushed only on changes).
#[derive(Clone, Debug)]
pub struct SocialSnapshot {
    pub relationships: Vec<Relationship>,
    pub notifications: Vec<NotificationItem>,
    pub activity: Vec<ActivityHit>,
}

/// A server that was joined or created.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JoinedServer {
    pub name: String,
    pub outcome: JoinOutcome,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum JoinOutcome {
    Joined,
    Created,
    /// The account was in it before.
    Already,
}

/// Who is typing in a room, as shown under its message box.
#[derive(Clone, Debug)]
pub struct TypingLine {
    pub text: String,
    /// How long until nobody named here can still be typing.
    pub lasts: Duration,
}

/// Events emitted by the background Tokio actor to wake the GPUI UI thread.
#[derive(Clone, Debug)]
pub enum BridgeEvent {
    StateChanged(ControllerState),
    /// Who is typing changed without anything else having happened.
    Typing(Vec<(Id, Option<TypingLine>)>),
    Ready {
        self_id: Id,
        self_user_name: String,
        self_user: Option<User>,
        custom_status: Option<aaacord_net::api::CustomStatus>,
        groups: Vec<Group>,
        rooms: Vec<RoomDelta>,
        relationships: Vec<Relationship>,
        friends: Vec<FriendEntry>,
        presences: std::collections::HashMap<Id, aaacord_directory::presence::Presence>,
        users: UserCache,
        accounts: Vec<AccountSlot>,
    },
    Updates {
        state: ControllerState,
        updates: Vec<SessionUpdate>,
        groups: Vec<Group>,
        removed_groups: Vec<Id>,
        rooms: Vec<RoomDelta>,
        removed_rooms: Vec<Id>,
        relationships: Option<Vec<Relationship>>,
        friends: Option<Vec<FriendEntry>>,
        notifications: Option<Vec<NotificationItem>>,
        activity: Option<Vec<ActivityHit>>,
        typing: Vec<(Id, Option<TypingLine>)>,
        member_rows: Option<(Id, Vec<crate::members::Row>)>,
        presence_updates: Vec<(Id, aaacord_directory::presence::Presence)>,
    },
    /// The messages around one that was jumped to, or why they could not be had.
    AroundLoaded {
        room: Box<RoomDelta>,
        message_id: Id,
        error: Option<&'static str>,
    },
    HistoryLoaded {
        room: Box<RoomDelta>,
        older: bool,
        loaded: usize,
        end_reached: bool,
    },
    SendResult {
        room_id: Id,
        outcome: SendOutcome,
        draft: Option<Box<QueuedSend>>,
        restored_draft: Option<Box<RoomDelta>>,
    },
    Notice {
        text: String,
        is_error: bool,
    },
    Rejected {
        rejection: Rejection,
        reason: &'static str,
    },
    OfflineRefused {
        operation: &'static str,
    },
    EmailAuthResult {
        signed_in: Option<Secret>,
        mfa: Option<(Secret, String, AuthMethods)>,
        error: Option<String>,
        captcha: bool,
    },
    SmsSent {
        phone: Option<String>,
        error: Option<String>,
    },
    QrUpdate(RemoteAuthUpdate),
    QrFinished {
        token: Option<Secret>,
        stage: RemoteAuthStage,
        error: Option<String>,
    },
    AccountsChanged {
        slots: Vec<AccountSlot>,
        notice: Option<String>,
    },
    /// Linux: the saved accounts were read, or `error` says why not.
    AccountsLoaded {
        slots: Vec<AccountSlot>,
        error: Option<String>,
    },
    SearchResults {
        guild_id: Id,
        hits: Vec<(Id, Post)>,
    },
    InvitePreview(Result<InviteInfo, String>),
    InviteCreated {
        channel_id: Id,
        result: Result<String, String>,
    },
    InviteRevoked {
        code: String,
        result: Result<(), String>,
    },
    /// The answer to joining or creating a server.
    ServerJoined(Result<JoinedServer, String>),
    NicknameSet {
        guild_id: Id,
        nick: Option<String>,
        result: Result<(), String>,
    },
    ProfileLoaded(Box<models::LoadedProfile>),
    FriendsRefreshed(Vec<Relationship>),
    MentionsRefreshed(Vec<NotificationItem>),
    /// `None` if they could not be had.
    CommandsLoaded {
        guild_id: Option<Id>,
        commands: Option<Arc<[crate::tools::AppCommand]>>,
    },
    /// A command that never reached its app.
    CommandFailed {
        nonce: String,
        error: String,
    },
    ModalSent {
        nonce: String,
        error: Option<String>,
    },
    /// `None` if they could not be had.
    FavoriteGifsLoaded(Option<Vec<crate::tools::GifItem>>),
    GifsLoaded {
        query: Option<String>,
        result: Result<Vec<crate::tools::GifItem>, String>,
    },
    ThreadsLoaded {
        guild_id: Id,
        threads: Vec<Channel>,
    },
    PinsLoaded {
        channel_id: Id,
        appended: bool,
        posts: Vec<std::sync::Arc<Post>>,
        next_before: Option<Id>,
        error: Option<String>,
    },
    PresenceStatus {
        status: UserStatus,
        deferred: bool,
    },
    /// What this account shares now.
    OwnActivities(Vec<OwnActivity>),
    /// Whose music is being followed.
    Listening(Option<Id>),
    /// An address the user asked for.
    OpenUrl(String),
    /// An invite or request held back until the first send of the session is allowed.
    ConfirmActivity {
        prompt: String,
        send: ActivitySend,
    },
    /// A game to start, for an invitation that was accepted.
    LaunchGame(Id),
    DmCreated(Id),
    /// The account that is ready has a call engine. Repeats after a new `READY`.
    CallsReady {
        self_id: Id,
        link: CallLink,
    },
    /// That engine has stopped. Nothing from it follows.
    CallsStopped {
        epoch: u64,
    },
    /// Updates are waiting in the feed.
    CallUpdates(Arc<CallFeed>),
}

/// Owned handle to the background Tokio live session actor and runtime guard.
pub struct LiveBridge {
    guard: Arc<TransportGuard>,
    identity: OnceLock<Arc<Identity>>,
    cmd_tx: Option<mpsc::UnboundedSender<BridgeCmd>>,
    event_rx: Option<mpsc::UnboundedReceiver<BridgeEvent>>,
    worker: Option<std::thread::JoinHandle<()>>,
    /// Kept explicitly so callers can inspect whether an accounts path was configured.
    accounts_path: Option<PathBuf>,
    state: ControllerState,
    first_send_confirmed: bool,
    /// Number of times `Offline` refused a live call via this bridge.
    qr_started_count: usize,
    /// True only while the Tokio session actor has a transient roster/typing timer armed.
    has_active_timer: Arc<AtomicBool>,
    /// The running call engine, for the idle guard.
    engine: calls::ActiveEngine,
    /// Disconnects when the worker thread ends.
    done: Option<std::sync::mpsc::Receiver<()>>,
}

impl std::fmt::Debug for LiveBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LiveBridge")
            .field("guard", &self.guard)
            .field("has_worker", &self.worker.is_some())
            .field("has_accounts_path", &self.accounts_path.is_some())
            .field("state", &self.state)
            .field("first_send_confirmed", &self.first_send_confirmed)
            .finish()
    }
}

impl LiveBridge {
    /// Creates an offline/demo bridge. Always uses `TransportGuard::offline()`,
    /// spawns **zero** background threads, and never sets an accounts path.
    pub fn offline() -> Self {
        Self {
            guard: Arc::new(TransportGuard::offline()),
            identity: OnceLock::new(),
            cmd_tx: None,
            event_rx: None,
            worker: None,
            accounts_path: None,
            state: ControllerState::Offline,
            first_send_confirmed: false,
            qr_started_count: 0,
            has_active_timer: Arc::new(AtomicBool::new(false)),
            engine: calls::ActiveEngine::default(),
            done: None,
        }
    }

    /// Creates a bridge with the provided [`TransportGuard`] (injected fake transports or
    /// `TransportGuard::live()`) and optional explicit accounts file path.
    ///
    /// Pass `accounts_path: None` in `--shot`, `--bench`, demo mode, and all tests.
    pub fn with_guard(
        guard: Arc<TransportGuard>,
        accounts_path: Option<PathBuf>,
        settings: Settings,
        self_id: Id,
    ) -> Self {
        let call_deps = calls::default_deps(&guard);
        Self::with_call_deps(guard, accounts_path, settings, self_id, call_deps)
    }

    /// [`Self::with_guard`] with the call engine's outside world supplied: `None` runs no
    /// engine. An offline guard ignores it.
    pub fn with_call_deps(
        guard: Arc<TransportGuard>,
        accounts_path: Option<PathBuf>,
        settings: Settings,
        self_id: Id,
        call_deps: Option<CallDepsFactory>,
    ) -> Self {
        let options = local::default_options(&guard);
        Self::with_local(guard, accounts_path, settings, self_id, call_deps, options)
    }

    /// [`Self::with_call_deps`] with the use of this computer for rich presence supplied:
    /// `None` leaves games and Spotify alone.
    pub fn with_local(
        guard: Arc<TransportGuard>,
        accounts_path: Option<PathBuf>,
        settings: Settings,
        self_id: Id,
        call_deps: Option<CallDepsFactory>,
        local: Option<LocalOptions>,
    ) -> Self {
        if guard.is_offline() {
            return Self {
                guard,
                identity: OnceLock::new(),
                cmd_tx: None,
                event_rx: None,
                worker: None,
                accounts_path: None,
                state: ControllerState::Offline,
                first_send_confirmed: false,
                qr_started_count: 0,
                has_active_timer: Arc::new(AtomicBool::new(false)),
                engine: calls::ActiveEngine::default(),
                done: None,
            };
        }

        let identity = Arc::new(Identity::new());
        let identity_cell = OnceLock::new();
        let _ = identity_cell.set(identity.clone());

        let (cmd_tx, cmd_rx) = mpsc::unbounded_channel();
        let (event_tx, event_rx) = mpsc::unbounded_channel();
        let actor_guard = guard.clone();
        let actor_accounts_path = accounts_path.clone();
        let call_events = event_tx.clone();
        let has_active_timer = Arc::new(AtomicBool::new(false));
        let actor_timer = has_active_timer.clone();
        let engine = calls::ActiveEngine::default();
        let actor_engine = engine.clone();
        let (done_tx, done) = std::sync::mpsc::channel::<()>();

        let worker = std::thread::Builder::new()
            .name("aaacord-session".into())
            .spawn(move || {
                let _done = done_tx;
                let rt = match tokio::runtime::Builder::new_current_thread()
                    .enable_all()
                    .build()
                {
                    Ok(rt) => rt,
                    Err(_) => return,
                };
                rt.block_on(run_actor(
                    actor_guard,
                    identity,
                    actor_accounts_path,
                    settings,
                    self_id,
                    cmd_rx,
                    event_tx,
                    actor_timer,
                    calls::ActorCalls::new(call_deps, actor_engine, call_events),
                    local,
                ));
                // Quitting must not wait for an unlock prompt nobody is answering.
                if cfg!(target_os = "linux") {
                    rt.shutdown_timeout(Duration::from_secs(2));
                }
            })
            .ok();

        Self {
            guard,
            identity: identity_cell,
            cmd_tx: worker.as_ref().map(|_| cmd_tx),
            event_rx: worker.as_ref().map(|_| event_rx),
            worker,
            accounts_path,
            state: ControllerState::Offline,
            first_send_confirmed: false,
            qr_started_count: 0,
            has_active_timer,
            engine,
            done: Some(done),
        }
    }

    pub fn guard(&self) -> &Arc<TransportGuard> {
        &self.guard
    }

    pub fn is_offline(&self) -> bool {
        self.guard.is_offline()
    }

    pub fn accounts_path(&self) -> Option<&Path> {
        self.accounts_path.as_deref()
    }

    pub fn state(&self) -> ControllerState {
        self.state
    }

    pub fn set_state(&mut self, state: ControllerState) {
        self.state = state;
    }

    pub fn first_send_confirmed(&self) -> bool {
        self.first_send_confirmed
    }

    pub fn mark_first_send_confirmed(&mut self) {
        self.first_send_confirmed = true;
    }

    pub fn qr_started_count(&self) -> usize {
        self.qr_started_count
    }

    /// True only while the session actor or the call engine has a timer armed.
    pub fn has_active_timer(&self) -> bool {
        self.has_active_timer.load(Ordering::SeqCst) || calls::has_active_timer(&self.engine)
    }

    pub fn identity(&self) -> &Arc<Identity> {
        self.identity.get_or_init(|| Arc::new(Identity::new()))
    }

    /// Ends the call and the session, waiting at most `limit` for the actor. For
    /// application exit; the bridge does nothing afterwards.
    pub fn shutdown(&mut self, limit: Duration) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(BridgeCmd::Shutdown);
        }
        let Some(worker) = self.worker.take() else {
            return;
        };
        let finished = self
            .done
            .take()
            .is_none_or(|done| !matches!(done.recv_timeout(limit), Err(RecvTimeoutError::Timeout)));
        if finished {
            let _ = worker.join();
        }
    }

    /// Takes the event receiver once to attach an async GPUI wakeup task.
    pub fn take_event_rx(&mut self) -> Option<mpsc::UnboundedReceiver<BridgeEvent>> {
        self.event_rx.take()
    }

    /// Non-blocking drain for `gpui::TestAppContext` tests (whose `TestScheduler` forbids
    /// waking foreground wakers from another OS thread). Production uses `take_event_rx`
    /// with `rx.recv().await`.
    #[cfg(test)]
    pub fn try_recv(&mut self) -> Option<BridgeEvent> {
        self.event_rx.as_mut()?.try_recv().ok()
    }

    /// Explicitly checks the offline guard and sends a command to the background actor.
    /// Returns `Err(TransportGuardError::OfflineRefused)` in demo/offline mode without
    /// ever touching `Transports::real()`.
    pub fn send(&mut self, cmd: BridgeCmd) -> Result<(), TransportGuardError> {
        let is_local_sync = matches!(
            cmd,
            BridgeCmd::SyncSettings(_)
                | BridgeCmd::SyncLayout(_)
                | BridgeCmd::SyncCurrent(_)
                | BridgeCmd::SyncTabs(_)
                | BridgeCmd::MarkRead { .. }
                | BridgeCmd::ForgetAlerts { .. }
                | BridgeCmd::ConfirmFirstSend
                | BridgeCmd::CancelQr
                | BridgeCmd::RosterHide
                | BridgeCmd::CallFocus(_)
                | BridgeCmd::Disconnect
                | BridgeCmd::Shutdown
        );
        if self.guard.is_offline() {
            if !is_local_sync {
                // Invoke resolve() so guard.refused_attempts() increments consistently.
                let _ = self.guard.resolve();
                return Err(TransportGuardError::OfflineRefused);
            }
            return Ok(());
        }
        if matches!(cmd, BridgeCmd::ConfirmFirstSend) {
            self.first_send_confirmed = true;
        }
        if matches!(cmd, BridgeCmd::StartQr { .. }) {
            self.qr_started_count = self.qr_started_count.saturating_add(1);
        }
        if let Some(tx) = &self.cmd_tx {
            let _ = tx.send(cmd);
        }
        Ok(())
    }

    /// Helper enforcing the runtime offline guard for connect calls.
    pub fn connect(
        &mut self,
        token: Secret,
        account_name: impl Into<String>,
        expected_id: Option<String>,
    ) -> Result<(), TransportGuardError> {
        self.send(BridgeCmd::Connect {
            token,
            account_name: account_name.into(),
            expected_id,
        })
    }

    /// Helper enforcing the runtime offline guard for email sign-in.
    pub fn email_login(
        &mut self,
        login: String,
        password: Secret,
    ) -> Result<(), TransportGuardError> {
        self.send(BridgeCmd::EmailLogin { login, password })
    }

    /// Helper enforcing the runtime offline guard for explicit QR sign-in.
    pub fn start_qr(&mut self, runner: Arc<dyn QrRunner>) -> Result<(), TransportGuardError> {
        self.send(BridgeCmd::StartQr { runner })
    }

    /// Helper enforcing the runtime offline guard for live sends.
    pub fn send_draft(
        &mut self,
        room_id: Id,
        draft: QueuedSend,
    ) -> Result<(), TransportGuardError> {
        self.send(BridgeCmd::SendDraft { room_id, draft })
    }
}

impl Drop for LiveBridge {
    fn drop(&mut self) {
        if let Some(tx) = self.cmd_tx.take() {
            let _ = tx.send(BridgeCmd::Shutdown);
        }
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

fn snapshot_room(room: &aaacord_state::Room) -> RoomDelta {
    RoomDelta {
        id: room.channel.id.clone(),
        group_id: room.group_id.clone(),
        group_name: room.group_name.clone(),
        channel: room.channel.clone(),
        unread: room.unread,
        loaded: room.loaded,
        loading: room.loading,
        at_latest: room.at_latest,
        history_end: room.history_end,
        messages: room.messages.clone(),
        listeners: room.listeners.clone(),
        has_call: room.has_call,
    }
}

fn emit_state(tx: &mpsc::UnboundedSender<BridgeEvent>, state: ControllerState) {
    let _ = tx.send(BridgeEvent::StateChanged(state));
}

/// Ends a session Discord no longer accepts, and says so.
async fn reject(
    controller: &mut SessionController,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
    rejection: Rejection,
) {
    controller.disconnect().await;
    let _ = event_tx.send(BridgeEvent::Rejected {
        rejection,
        reason: rejection.reason(),
    });
}

/// Ends the session if that is what Discord answered, and passes the result on.
async fn settle<T>(
    controller: &mut SessionController,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
    result: Result<T, aaacord_net::error::Error>,
) -> Result<T, aaacord_net::error::Error> {
    if let Err(aaacord_net::error::Error::SessionRejected(rejection)) = &result {
        reject(controller, event_tx, *rejection).await;
    }
    result
}

/// Why a server action was not done: `action` needs an account, or what `message` says.
fn refusal(
    error: &aaacord_net::error::Error,
    action: &str,
    message: impl Fn(&aaacord_net::error::Error) -> String,
) -> String {
    match error {
        aaacord_net::error::Error::NotConnected => format!("Sign in to {action}."),
        error => message(error),
    }
}

struct ResetTimer(Arc<AtomicBool>);

impl Drop for ResetTimer {
    fn drop(&mut self) {
        self.0.store(false, Ordering::SeqCst);
    }
}

type ActiveQr = (watch::Sender<bool>, tokio::task::JoinHandle<()>);

/// Account file work that finished off the actor.
enum AccountJob {
    Loaded(Result<Vec<StoredAccount>, AccountStoreError>),
    /// With what to add to the error if it failed.
    Saved(Result<Dropped, AccountStoreError>, &'static str),
}

type AccountJobs = mpsc::UnboundedSender<AccountJob>;

/// Saves the accounts. Windows waits. Linux does not, as the keyring may ask to be unlocked:
/// a failure arrives later as an [`AccountJob`] that says what was `lost`.
async fn persist_accounts(
    mgr: &mut AccountsManager,
    jobs: &AccountJobs,
    lost: &'static str,
) -> Result<(), AccountStoreError> {
    if !cfg!(target_os = "linux") {
        return mgr.persist().await;
    }
    let (job, jobs) = (mgr.save_job(), jobs.clone());
    tokio::spawn(async move {
        let _ = jobs.send(AccountJob::Saved(job.await, lost));
    });
    Ok(())
}

fn load_accounts_later(mgr: &AccountsManager, jobs: &AccountJobs) {
    let (job, jobs) = (mgr.load_job(), jobs.clone());
    tokio::spawn(async move {
        let _ = jobs.send(AccountJob::Loaded(job.await));
    });
}

const SIGN_IN_LOST: &str = "This sign-in lasts until you quit.";
const CHANGE_LOST: &str = "The change wasn’t saved.";

#[allow(clippy::too_many_arguments)]
async fn run_actor(
    guard: Arc<TransportGuard>,
    identity: Arc<Identity>,
    accounts_path: Option<PathBuf>,
    mut settings: Settings,
    self_id: Id,
    mut cmd_rx: mpsc::UnboundedReceiver<BridgeCmd>,
    event_tx: mpsc::UnboundedSender<BridgeEvent>,
    has_active_timer: Arc<AtomicBool>,
    mut calls: calls::ActorCalls,
    local: Option<LocalOptions>,
) {
    let _reset_timer = ResetTimer(has_active_timer.clone());
    let mut controller = SessionController::new(guard.clone(), identity.clone());
    let cooldowns = Arc::new(Cooldowns::new());
    let email_auth = EmailAuthController::new(guard.clone(), identity.clone(), cooldowns);
    let mut active_qr: Option<ActiveQr> = None;
    let qr_gen = Arc::new(AtomicU64::new(0));
    let mut active_token: Option<Secret> = None;
    let mut accounts = accounts_path.and_then(|p| AccountsManager::new(p).ok());
    let (account_jobs, mut account_done) = mpsc::unbounded_channel();
    // The last load failed, so a save that works is a reason to try again.
    let mut accounts_unread = false;
    if let Some(mgr) = &mut accounts {
        if cfg!(target_os = "linux") {
            load_accounts_later(mgr, &account_jobs);
        } else {
            let _ = mgr.load().await;
            let _ = event_tx.send(BridgeEvent::AccountsChanged {
                slots: mgr.slots.clone(),
                notice: None,
            });
        }
    }

    let mut workspace = Workspace::new(self_id, "");
    let mut layout = Layout::default();
    let mut presence_retry_due: Option<(Instant, UserStatus)> = None;
    let (mut local, mut local_rx) = Local::new(local, event_tx.clone());
    let (read_tx, mut read_rx) = mpsc::unbounded_channel();

    loop {
        let has_session = controller.session().is_some();
        let next_roster_due = has_session
            .then(|| controller.roster.pending_due())
            .flatten();
        let next_typing_due = controller.reducer.typing.next_expiry();
        let next_presence_due = has_session
            .then_some(presence_retry_due.map(|(due, _)| due))
            .flatten();
        let next_read_due = has_session.then(|| controller.reads.next_due()).flatten();
        let next_timer = [
            next_roster_due,
            next_typing_due,
            next_presence_due,
            next_read_due,
        ]
        .into_iter()
        .flatten()
        .min();
        has_active_timer.store(next_timer.is_some(), Ordering::SeqCst);

        tokio::select! {
            maybe_cmd = cmd_rx.recv() => {
                let Some(cmd) = maybe_cmd else {
                    if let Some((tx, handle)) = active_qr.take() {
                        qr_gen.fetch_add(1, Ordering::SeqCst);
                        let _ = tx.send(true);
                        handle.abort();
                    }
                    let _ = controller.disconnect().await;
                    break;
                };
                if matches!(cmd, BridgeCmd::Shutdown) {
                    if let Some((tx, handle)) = active_qr.take() {
                        qr_gen.fetch_add(1, Ordering::SeqCst);
                        let _ = tx.send(true);
                        handle.abort();
                    }
                    let _ = controller.disconnect().await;
                    break;
                }
                let status = matches!(
                    cmd,
                    BridgeCmd::SetPresence(_) | BridgeCmd::SetEffectivePresence(_)
                );
                let preferences = matches!(
                    cmd,
                    BridgeCmd::SyncSettings(_)
                        | BridgeCmd::SyncLayout(_)
                        | BridgeCmd::SetPresence(_)
                        | BridgeCmd::SetEffectivePresence(_)
                );
                let (cmd, send) = local
                    .command(cmd, &mut controller, &mut workspace, &settings)
                    .await;
                if send {
                    share(&mut controller, &mut local, &settings, &mut presence_retry_due, &event_tx).await;
                }
                if let Some(cmd) = cmd {
                    handle_command(
                        cmd,
                        &mut local,
                        &guard,
                        &identity,
                        &mut calls,
                        &mut controller,
                        &email_auth,
                        &mut active_qr,
                        &qr_gen,
                        &mut active_token,
                        &mut accounts,
                        &mut workspace,
                        &mut layout,
                        &mut settings,
                        &mut presence_retry_due,
                        &event_tx,
                        &account_jobs,
                    ).await;
                }
                if preferences {
                    calls.settings(&controller, &settings, &layout);
                    if local.sync(&controller, &settings).await {
                        share(&mut controller, &mut local, &settings, &mut presence_retry_due, &event_tx).await;
                    }
                    if status {
                        local.tell(shown_status(&controller, &settings));
                    }
                }
            }
            maybe_updates = async {
                controller
                    .next_event(
                        &mut workspace,
                        &mut layout,
                        &settings,
                        Utc::now(),
                        Instant::now(),
                    )
                    .await
            }, if has_session => {
                match maybe_updates {
                    Some(mut updates) => {
                        // Batch any already-queued events in the same wakeup.
                        updates.extend(controller.drain_events(
                            &mut workspace,
                            &mut layout,
                            &settings,
                            Utc::now(),
                            Instant::now(),
                        ));
                        if let Some(self_id) = updates.iter().find_map(|u| match u {
                            SessionUpdate::Ready { self_id } => Some(self_id.clone()),
                            _ => None,
                        }) {
                            adopt_account(&self_id, &mut workspace, &mut layout, &settings);
                            if let (Some(mgr), Some(token)) =
                            (accounts.as_mut(), active_token.as_ref())
                        {
                            let (name, handle, avatar) =
                                match controller.reducer.directory.users.get(&self_id) {
                                    Some(user) => (
                                        if user.name.is_empty() {
                                            workspace.user.to_string()
                                        } else {
                                            user.name.to_string()
                                        },
                                        user.handle.to_string(),
                                        user.avatar.to_string(),
                                    ),
                                    None => {
                                        (workspace.user.to_string(), String::new(), String::new())
                                    }
                                };
                            mgr.upsert(AccountSlot::new(
                                self_id,
                                name,
                                handle,
                                avatar,
                                Some(token.clone()),
                            ));
                            if persist_accounts(mgr, &account_jobs, SIGN_IN_LOST).await.is_err() {
                                let _ = event_tx.send(BridgeEvent::Notice {
                                    text: "Couldn’t save this account. Sign in again next time.".into(),
                                    is_error: true,
                                });
                            }
                        }
                        }
                        let send = local
                            .updates(&updates, &mut controller, &mut workspace, &settings)
                            .await;
                        let batch = calls::Batch::of(&updates);
                        forward_updates(
                            &controller,
                            updates,
                            &workspace,
                            &accounts,
                            &event_tx,
                        );
                        // After the update, so `Ready` reaches the UI ahead of the engine.
                        calls.follow(batch, &controller, &workspace, &settings, &layout);
                        if send {
                            share(&mut controller, &mut local, &settings, &mut presence_retry_due, &event_tx).await;
                        }
                    }
                    None => {
                        let state = controller.state();
                        if let ControllerState::Rejected(rejection) = state {
                            let _ = event_tx.send(BridgeEvent::Rejected {
                                rejection,
                                reason: rejection.reason(),
                            });
                        } else if let Some(reason) = controller.take_end_reason() {
                            let _ = event_tx.send(BridgeEvent::Notice {
                                text: reason.to_string(),
                                is_error: true,
                            });
                        }
                        emit_state(&event_tx, state);
                    }
                }
            }
            Some(event) = local_rx.recv() => {
                if local
                    .event(event, &mut controller, &mut workspace, &settings)
                    .await
                {
                    share(&mut controller, &mut local, &settings, &mut presence_retry_due, &event_tx).await;
                }
            }
            Some(job) = account_done.recv() => {
                let Some(mgr) = accounts.as_mut() else { continue };
                match job {
                    AccountJob::Loaded(result) => {
                        let error = match result {
                            Ok(rows) => {
                                mgr.merge_loaded(rows);
                                None
                            }
                            Err(error) => Some(error.to_string()),
                        };
                        accounts_unread = error.is_some();
                        let _ = event_tx.send(BridgeEvent::AccountsLoaded {
                            slots: mgr.slots.clone(),
                            error,
                        });
                    }
                    AccountJob::Saved(Ok(dropped), _) => {
                        mgr.saved(&dropped);
                        if std::mem::take(&mut accounts_unread) {
                            load_accounts_later(mgr, &account_jobs);
                        }
                    }
                    AccountJob::Saved(Err(error), lost) => {
                        let _ = event_tx.send(BridgeEvent::Notice {
                            text: format!("{error} {lost}"),
                            is_error: true,
                        });
                    }
                }
            }
            Some((batch, result)) = read_rx.recv() => {
                if let Some(rejection) =
                    controller.reads.finish(batch, result, Instant::now())
                {
                    reject(&mut controller, &event_tx, rejection).await;
                }
            }
            () = async {
                if let Some(due) = next_timer {
                    tokio::time::sleep_until(tokio::time::Instant::from_std(due)).await;
                }
            }, if next_timer.is_some() => {
                let now = Instant::now();
                if controller.roster.pending_due().is_some_and(|due| now >= due)
                    && let Some(session) = controller.session().cloned()
                {
                    let res = controller
                        .roster
                        .flush_due(&session, &mut controller.reducer.members, now)
                        .await;
                    if let Err(aaacord_net::error::Error::SessionRejected(rejection)) = res {
                        presence_retry_due = None;
                        controller.disconnect().await;
                        let _ = event_tx.send(BridgeEvent::Rejected {
                            rejection,
                            reason: rejection.reason(),
                        });
                    }
                }
                if let Some(session) = controller.session().cloned()
                    && let Some(batch) = controller.reads.take_due(now)
                {
                    // Not awaited: messages keep arriving meanwhile.
                    let done = read_tx.clone();
                    tokio::spawn(async move {
                        let result = session.mark_read(&batch.reads).await;
                        let _ = done.send((batch, result));
                    });
                }
                if let Some((due, status)) = presence_retry_due
                    && now >= due
                {
                    // Only what is shared changed, not the status.
                    let quiet = controller.presence.sent() == Some(status);
                    presence_retry_due = None;
                    apply_presence(
                        &mut controller,
                        status,
                        local.payloads(),
                        quiet,
                        &mut presence_retry_due,
                        &event_tx,
                    )
                    .await;
                }
                sweep_typing(&mut controller, &workspace, &event_tx);
            }
        }
        // Any of the above may have ended or rejected the session.
        if controller.session().is_none() {
            active_token = None;
            local.sync(&controller, &settings).await;
        }
        calls.reconcile(&mut controller).await;
    }
}

/// The typing lines of `channels` as they are now.
fn typing_lines(
    controller: &SessionController,
    channels: Vec<Id>,
) -> Vec<(Id, Option<TypingLine>)> {
    let typing = &controller.reducer.typing;
    let now = Instant::now();
    channels
        .into_iter()
        .map(|channel| {
            let line = typing.line(&channel, now).map(|text| TypingLine {
                text,
                lasts: typing
                    .until(&channel)
                    .map_or(Duration::ZERO, |until| until.saturating_duration_since(now)),
            });
            (channel, line)
        })
        .collect()
}

fn send_typing(
    controller: &SessionController,
    channels: Vec<Id>,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
) {
    if channels.is_empty() {
        return;
    }
    let _ = event_tx.send(BridgeEvent::Typing(typing_lines(controller, channels)));
}

/// Ends what has expired or is in a closed tab, in whichever rooms that is.
fn sweep_typing(
    controller: &mut SessionController,
    workspace: &Workspace,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
) {
    let changed = controller.reducer.typing.sweep(Instant::now(), |id| {
        workspace.tabs().iter().any(|tab| &**tab == id)
    });
    send_typing(controller, changed, event_tx);
}

/// After a first sign-in the workspace has no account id, and the layout in use is not this
/// account's. Take both, so read marks, sign-out and drafts belong to the right account.
fn adopt_account(
    self_id: &Id,
    workspace: &mut Workspace,
    layout: &mut Layout,
    settings: &Settings,
) {
    if workspace.id() == self_id {
        return;
    }
    workspace.set_id(self_id.clone());
    *layout = settings
        .profiles
        .get(&**self_id)
        .cloned()
        .unwrap_or_default();
    let rooms: Vec<Id> = workspace.rooms().map(|r| r.channel.id.clone()).collect();
    for id in rooms {
        workspace.restore_unread(&id, layout, settings.remember_read);
    }
}

/// The status others see, which being away may have changed.
fn shown_status(controller: &SessionController, settings: &Settings) -> UserStatus {
    controller.presence.desired().unwrap_or(settings.presence)
}

/// Sends what this account does now, with the status it has.
async fn share(
    controller: &mut SessionController,
    local: &mut Local,
    settings: &Settings,
    presence_retry_due: &mut Option<(Instant, UserStatus)>,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
) {
    let status = shown_status(controller, settings);
    local.tell(status);
    apply_presence(
        controller,
        status,
        local.payloads(),
        true,
        presence_retry_due,
        event_tx,
    )
    .await;
}

/// `quiet` says nothing about a status the user did not just choose.
async fn apply_presence(
    controller: &mut SessionController,
    status: UserStatus,
    activities: &[serde_json::Value],
    quiet: bool,
    presence_retry_due: &mut Option<(Instant, UserStatus)>,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
) {
    let Some(session) = controller.session().cloned() else {
        *presence_retry_due = None;
        return;
    };
    match controller
        .presence
        .apply(&session, status, activities, Instant::now())
        .await
    {
        Ok(PresenceAction::Send(s)) => {
            *presence_retry_due = None;
            if !quiet {
                let _ = event_tx.send(BridgeEvent::PresenceStatus {
                    status: s,
                    deferred: false,
                });
            }
        }
        Ok(PresenceAction::Defer { status: s, after }) => {
            *presence_retry_due = Some((Instant::now() + after, s));
            if !quiet {
                let _ = event_tx.send(BridgeEvent::PresenceStatus {
                    status: s,
                    deferred: true,
                });
            }
        }
        Ok(PresenceAction::Unchanged) => {
            *presence_retry_due = None;
        }
        Err(aaacord_net::error::Error::SessionRejected(rejection)) => {
            *presence_retry_due = None;
            controller.disconnect().await;
            let _ = event_tx.send(BridgeEvent::Rejected {
                rejection,
                reason: rejection.reason(),
            });
        }
        // Sent again once there is a connection.
        Err(_) if quiet => *presence_retry_due = None,
        Err(err) => {
            *presence_retry_due = None;
            let _ = event_tx.send(BridgeEvent::Notice {
                text: err.to_string(),
                is_error: true,
            });
        }
    }
}

fn forward_updates(
    controller: &SessionController,
    updates: Vec<SessionUpdate>,
    workspace: &Workspace,
    accounts: &Option<AccountsManager>,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
) {
    if updates.is_empty() {
        return;
    }

    let mut ready_self = None;
    let mut touched_groups = std::collections::HashSet::<Id>::new();
    let mut removed_groups = Vec::new();
    let mut touched_rooms = std::collections::HashSet::<Id>::new();
    let mut removed_rooms = Vec::new();
    let mut friends_dirty = false;
    let mut notifications_dirty = false;
    let mut member_list_dirty = false;
    let mut presence_dirty = false;
    let mut typing_channels = Vec::new();

    for update in &updates {
        match update {
            SessionUpdate::Ready { self_id } => {
                ready_self = Some(self_id.clone());
                friends_dirty = true;
                presence_dirty = true;
            }
            SessionUpdate::ServerAdded(g)
            | SessionUpdate::ServerInfo(g)
            | SessionUpdate::Emojis(g)
            | SessionUpdate::MembersUpdated(g) => {
                touched_groups.insert(g.clone());
            }
            SessionUpdate::ServerRemoved { guild, unavailable } => {
                if *unavailable {
                    touched_groups.insert(guild.clone());
                } else {
                    removed_groups.push(guild.clone());
                }
            }
            SessionUpdate::ChannelsUpdated { guild, removed } => {
                touched_groups.insert(guild.clone());
                if let Some(group) = workspace.group(guild) {
                    touched_rooms.extend(group.rooms.iter().cloned());
                }
                removed_rooms.extend(removed.iter().cloned());
            }
            SessionUpdate::MemberRemoved { guild, .. } => {
                touched_groups.insert(guild.clone());
                member_list_dirty = true;
            }
            SessionUpdate::MemberListUpdated { .. } => {
                member_list_dirty = true;
                presence_dirty = true;
            }
            SessionUpdate::VoiceUpdated(guild) => {
                let g = guild
                    .clone()
                    .unwrap_or_else(|| aaacord_state::workspace::DM_GROUP_ID.into());
                touched_groups.insert(g.clone());
                if let Some(group) = workspace.group(&g) {
                    touched_rooms.extend(group.rooms.iter().cloned());
                }
            }
            SessionUpdate::PresenceUpdated(_) => {
                presence_dirty = true;
                friends_dirty = true;
            }
            SessionUpdate::DirectRoomsUpdated => {
                let dm_id: Id = aaacord_state::workspace::DM_GROUP_ID.into();
                touched_groups.insert(dm_id.clone());
                if let Some(group) = workspace.group(&dm_id) {
                    touched_rooms.extend(group.rooms.iter().cloned());
                }
            }
            SessionUpdate::DirectRemoved(id) => {
                removed_rooms.push(id.clone());
            }
            SessionUpdate::FriendsUpdated => {
                friends_dirty = true;
            }
            SessionUpdate::NotificationsUpdated | SessionUpdate::ReadStatesUpdated => {
                notifications_dirty = true;
            }
            SessionUpdate::MessageAdded { channel, .. }
            | SessionUpdate::MessageUpdated { channel, .. }
            | SessionUpdate::MessageDeleted { channel, .. } => {
                touched_rooms.insert(channel.clone());
            }
            SessionUpdate::MessageAck { channel, .. } => {
                touched_rooms.insert(channel.clone());
                notifications_dirty = true;
            }
            SessionUpdate::TypingUpdated { channel } => {
                typing_channels.push(channel.clone());
            }
            _ => {}
        }
    }

    if let Some(self_id) = ready_self {
        let groups: Vec<Group> = workspace.groups().to_vec();
        let rooms: Vec<RoomDelta> = workspace.rooms().map(snapshot_room).collect();
        let slots = accounts
            .as_ref()
            .map(|m| m.slots.clone())
            .unwrap_or_default();
        let rels = controller.reducer.directory.friends.all().to_vec();
        let friends = models::friend_entries(&rels, &controller.reducer.directory.presence);
        let mut presences = std::collections::HashMap::new();
        for id in rels.iter().map(|rel| &rel.user.id).chain([&self_id]) {
            if let Some(p) = controller.reducer.directory.presence.get(id) {
                presences.insert(id.clone(), p.clone());
            }
        }
        let own = controller.reducer.directory.own_user();
        let custom_status = updates.iter().rev().find_map(|update| match update {
            SessionUpdate::CustomStatus(status) => Some(status.clone()),
            _ => None,
        });
        let _ = event_tx.send(BridgeEvent::Ready {
            self_id: self_id.clone(),
            self_user_name: workspace.user.to_string(),
            self_user: (!own.name.is_empty()).then(|| own.clone()),
            custom_status,
            groups,
            rooms,
            relationships: rels,
            friends,
            presences,
            users: controller.reducer.directory.users.clone(),
            accounts: slots,
        });
        return;
    }

    let groups: Vec<Group> = touched_groups
        .into_iter()
        .filter_map(|id| workspace.group(&id).cloned())
        .collect();
    let rooms: Vec<RoomDelta> = touched_rooms
        .into_iter()
        .filter_map(|id| workspace.room(&id).map(snapshot_room))
        .collect();

    let member_rows = if member_list_dirty
        && let Some(guild_id) = controller.reducer.members.subscribed_guild().cloned()
        && let Some(roster) = controller.reducer.members.roster()
        && let Some(guild) = controller.reducer.directory.guild(&guild_id)
    {
        Some((
            guild_id,
            models::live_member_rows(
                roster,
                guild,
                &controller.reducer.directory.users,
                &controller.reducer.directory.presence,
                true,
            ),
        ))
    } else {
        None
    };

    let typing = typing_lines(controller, typing_channels);

    let presence_updates: Vec<(Id, aaacord_directory::presence::Presence)> = if presence_dirty {
        updates
            .iter()
            .filter_map(|u| match u {
                SessionUpdate::PresenceUpdated(id) => controller
                    .reducer
                    .directory
                    .presence
                    .get(id)
                    .map(|p| (id.clone(), p.clone())),
                _ => None,
            })
            .collect()
    } else {
        Vec::new()
    };
    let friends = friends_dirty.then(|| {
        models::friend_entries(
            controller.reducer.directory.friends.all(),
            &controller.reducer.directory.presence,
        )
    });

    let _ = event_tx.send(BridgeEvent::Updates {
        state: controller.state(),
        updates,
        groups,
        removed_groups,
        rooms,
        removed_rooms,
        relationships: friends_dirty.then(|| controller.reducer.directory.friends.all().to_vec()),
        friends,
        notifications: notifications_dirty.then(|| controller.reducer.notifications().to_vec()),
        activity: notifications_dirty.then(|| controller.reducer.activity().to_vec()),
        typing,
        member_rows,
        presence_updates,
    });
}

#[allow(clippy::too_many_arguments)]
async fn handle_command(
    cmd: BridgeCmd,
    local: &mut Local,
    guard: &Arc<TransportGuard>,
    identity: &Arc<Identity>,
    calls: &mut calls::ActorCalls,
    controller: &mut SessionController,
    email_auth: &EmailAuthController,
    active_qr: &mut Option<ActiveQr>,
    qr_gen: &Arc<AtomicU64>,
    active_token: &mut Option<Secret>,
    accounts: &mut Option<AccountsManager>,
    workspace: &mut Workspace,
    layout: &mut Layout,
    settings: &mut Settings,
    presence_retry_due: &mut Option<(Instant, UserStatus)>,
    event_tx: &mpsc::UnboundedSender<BridgeEvent>,
    account_jobs: &AccountJobs,
) {
    match cmd {
        BridgeCmd::Connect {
            token,
            account_name,
            expected_id,
        } => {
            // Unnamed until `READY` for a first sign-in. Never the demo or the last account.
            let id = expected_id.clone().unwrap_or_default();
            *workspace = Workspace::new(id, account_name.as_str());
            *active_token = Some(token.clone());
            match controller
                .connect(token, account_name, expected_id.as_deref(), settings)
                .await
            {
                Ok(()) => {
                    // Before any other await: the voice hook has to be in place.
                    calls.start(controller, identity, settings, layout);
                    emit_state(event_tx, controller.state());
                }
                Err(ConnectError::Offline(_)) => {
                    *active_token = None;
                    let _ = event_tx.send(BridgeEvent::OfflineRefused {
                        operation: "connect",
                    });
                }
                Err(err) => {
                    *active_token = None;
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: err.to_string(),
                        is_error: true,
                    });
                    emit_state(event_tx, controller.state());
                }
            }
        }
        BridgeCmd::SwitchAccount {
            token,
            account_name,
            expected_id,
        } => {
            *presence_retry_due = None;
            if let Some(mgr) = accounts.as_mut()
                && let Some(slot) = mgr.find_mut(&workspace.id().clone())
            {
                slot.keep_drafts(workspace);
            }
            let next_id = expected_id.clone().unwrap_or_default();
            *workspace = Workspace::new(next_id, account_name.as_str());
            if let Some(mgr) = accounts.as_mut()
                && let Some(slot) = expected_id.as_deref().and_then(|id| mgr.find_mut(id))
            {
                slot.restore_drafts(workspace);
            }
            *active_token = Some(token.clone());
            match controller
                .switch_account(token, account_name, expected_id.as_deref(), settings)
                .await
            {
                Ok(()) => {
                    // Before any other await: the voice hook has to be in place.
                    calls.start(controller, identity, settings, layout);
                    emit_state(event_tx, controller.state());
                }
                Err(ConnectError::Offline(_)) => {
                    *active_token = None;
                    let _ = event_tx.send(BridgeEvent::OfflineRefused {
                        operation: "switch_account",
                    });
                }
                Err(err) => {
                    *active_token = None;
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: err.to_string(),
                        is_error: true,
                    });
                    emit_state(event_tx, controller.state());
                }
            }
        }
        BridgeCmd::Disconnect => {
            *presence_retry_due = None;
            *active_token = None;
            let err = controller.disconnect().await;
            if let Some(mgr) = accounts.as_mut() {
                let state = controller.state();
                let rejection = match state {
                    ControllerState::Rejected(r) => Some(r),
                    _ => None,
                };
                if should_clear_session_key(rejection, err) {
                    let id = workspace.id().clone();
                    mgr.clear_key(&id, "Session expired");
                    let _ = persist_accounts(mgr, account_jobs, CHANGE_LOST).await;
                    let _ = event_tx.send(BridgeEvent::AccountsChanged {
                        slots: mgr.slots.clone(),
                        notice: Some("Session ended.".into()),
                    });
                }
            }
            emit_state(event_tx, controller.state());
        }
        BridgeCmd::SyncSettings(next) => {
            *settings = *next;
            if !settings.show_typing {
                let gone = controller.reducer.typing.clear();
                send_typing(controller, gone, event_tx);
            }
            if !settings.report_read.0 {
                controller.reads.clear();
            }
        }
        BridgeCmd::SyncLayout(next) => *layout = *next,
        BridgeCmd::SyncCurrent(room_id) => {
            if let Some(id) = room_id {
                workspace.open(&id, layout);
            }
        }
        BridgeCmd::SyncTabs(tabs) => {
            let stale: Vec<Id> = workspace
                .tabs()
                .iter()
                .filter(|id| !tabs.contains(id))
                .cloned()
                .collect();
            for id in stale {
                workspace.close(&id, layout);
            }
            for id in tabs {
                if !workspace.tabs().contains(&id) {
                    workspace.open(&id, layout);
                }
            }
            sweep_typing(controller, workspace, event_tx);
        }
        BridgeCmd::MarkRead {
            channel_id,
            explicit,
            persist,
        } => {
            let news = aaacord_session::read_channel(
                workspace,
                layout,
                &mut controller.reducer.directory,
                &channel_id,
                explicit,
                persist,
            );
            if let Some(message) = news
                && settings.report_read.0
                && controller.session().is_some()
            {
                controller.reads.queue(channel_id, message, Instant::now());
            }
            // Mentions in a channel that has been read are done with.
            let listed = controller.reducer.notification_count();
            controller.reducer.prune_read_notifications();
            if controller.reducer.notification_count() != listed {
                let list = controller.reducer.notifications().to_vec();
                let _ = event_tx.send(BridgeEvent::MentionsRefreshed(list));
            }
        }
        BridgeCmd::SendDraft { room_id, draft } => {
            let saved_draft = draft.clone();
            let outcome = controller
                .send_draft(workspace, &room_id, draft, Utc::now, None)
                .await;
            if let SendOutcome::SessionRejected {
                rejection, message, ..
            } = outcome
            {
                let _ = event_tx.send(BridgeEvent::Rejected {
                    rejection,
                    reason: message,
                });
            }
            let keep_draft = !matches!(outcome, SendOutcome::Sent(_));
            let restored_draft = workspace.room(&room_id).map(|r| Box::new(snapshot_room(r)));
            let _ = event_tx.send(BridgeEvent::SendResult {
                room_id,
                outcome,
                draft: keep_draft.then_some(Box::new(saved_draft)),
                restored_draft,
            });
            emit_state(event_tx, controller.state());
        }
        BridgeCmd::ConfirmFirstSend => {
            controller.sends.confirm_first_send();
        }
        BridgeCmd::EditMessage {
            room_id,
            message_id,
            text,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            match controller
                .sends
                .edit_message(&session, &room_id, &message_id, &text)
                .await
            {
                aaacord_session::MutationOutcome::Ok(post) => {
                    if let Some(room) = workspace.room_mut(&room_id) {
                        room.update(post);
                        let _ = event_tx.send(BridgeEvent::HistoryLoaded {
                            room: Box::new(snapshot_room(room)),
                            older: false,
                            loaded: 1,
                            end_reached: room.history_end,
                        });
                    }
                }
                aaacord_session::MutationOutcome::SessionRejected { rejection, message } => {
                    controller.disconnect().await;
                    let _ = event_tx.send(BridgeEvent::Rejected {
                        rejection,
                        reason: message,
                    });
                }
                aaacord_session::MutationOutcome::Declined { message, .. }
                | aaacord_session::MutationOutcome::Uncertain { reason: message } => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: message,
                        is_error: true,
                    });
                }
                aaacord_session::MutationOutcome::Invalid { message } => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: message.into(),
                        is_error: true,
                    });
                }
                aaacord_session::MutationOutcome::RateLimited { retry_after, .. } => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: format!(
                            "Too many requests. Retry in {}s.",
                            retry_after.as_secs().max(1)
                        ),
                        is_error: true,
                    });
                }
                aaacord_session::MutationOutcome::Offline => {
                    let _ = event_tx.send(BridgeEvent::OfflineRefused { operation: "edit" });
                }
            }
        }
        BridgeCmd::DeleteMessage {
            room_id,
            message_id,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            match controller
                .sends
                .delete_message(&session, &room_id, &message_id)
                .await
            {
                aaacord_session::MutationOutcome::Ok(()) => {
                    if let Some(room) = workspace.room_mut(&room_id) {
                        room.remove(&message_id);
                        let _ = event_tx.send(BridgeEvent::HistoryLoaded {
                            room: Box::new(snapshot_room(room)),
                            older: false,
                            loaded: 0,
                            end_reached: room.history_end,
                        });
                    }
                }
                aaacord_session::MutationOutcome::SessionRejected { rejection, message } => {
                    controller.disconnect().await;
                    let _ = event_tx.send(BridgeEvent::Rejected {
                        rejection,
                        reason: message,
                    });
                }
                other => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: format!("Delete failed: {other:?}"),
                        is_error: true,
                    });
                }
            }
        }
        BridgeCmd::SetReaction {
            room_id,
            message_id,
            reaction,
            add,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let aaacord_session::MutationOutcome::SessionRejected { rejection, message } =
                controller
                    .sends
                    .set_reaction(&session, &room_id, &message_id, &reaction, add)
                    .await
            {
                controller.disconnect().await;
                let _ = event_tx.send(BridgeEvent::Rejected {
                    rejection,
                    reason: message,
                });
            }
        }
        BridgeCmd::SetPin {
            room_id,
            message_id,
            pin,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Err(aaacord_net::error::Error::SessionRejected(rejection)) =
                actions::set_pin(&session, &room_id, &message_id, pin).await
            {
                controller.disconnect().await;
                let _ = event_tx.send(BridgeEvent::Rejected {
                    rejection,
                    reason: rejection.reason(),
                });
            }
        }
        BridgeCmd::LoadHistory { room_id, older } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let Some(room) = workspace.room_mut(&room_id) else {
                return;
            };
            match actions::load_history(&session, room, older).await {
                Ok(res) => {
                    let _ = event_tx.send(BridgeEvent::HistoryLoaded {
                        room: Box::new(snapshot_room(room)),
                        older,
                        loaded: res.loaded,
                        end_reached: res.end_reached,
                    });
                }
                Err(aaacord_net::error::Error::SessionRejected(rejection)) => {
                    controller.disconnect().await;
                    let _ = event_tx.send(BridgeEvent::Rejected {
                        rejection,
                        reason: rejection.reason(),
                    });
                }
                Err(err) => {
                    let _ = event_tx.send(BridgeEvent::HistoryLoaded {
                        room: Box::new(snapshot_room(room)),
                        older,
                        loaded: 0,
                        end_reached: room.history_end,
                    });
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: format!("Couldn’t load messages   ·   {err}"),
                        is_error: true,
                    });
                }
            }
        }
        BridgeCmd::LoadAround {
            room_id,
            message_id,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let Some(room) = workspace.room_mut(&room_id) else {
                return;
            };
            let error = match actions::load_around(&session, room, &message_id).await {
                Ok(_) => None,
                Err(aaacord_net::error::Error::SessionRejected(rejection)) => {
                    controller.disconnect().await;
                    let _ = event_tx.send(BridgeEvent::Rejected {
                        rejection,
                        reason: rejection.reason(),
                    });
                    return;
                }
                Err(aaacord_net::error::Error::Invalid(text)) => Some(text),
                Err(_) => Some("Couldn’t load the message. Check your channel permissions."),
            };
            let _ = event_tx.send(BridgeEvent::AroundLoaded {
                room: Box::new(snapshot_room(room)),
                message_id,
                error,
            });
        }
        BridgeCmd::SetPresence(status) => {
            settings.presence = status;
            apply_presence(
                controller,
                status,
                local.payloads(),
                false,
                presence_retry_due,
                event_tx,
            )
            .await;
        }
        BridgeCmd::SetEffectivePresence(status) => {
            apply_presence(
                controller,
                status,
                local.payloads(),
                false,
                presence_retry_due,
                event_tx,
            )
            .await;
        }
        // Taken by [`Local::command`].
        BridgeCmd::InviteToActivity { .. }
        | BridgeCmd::AskToJoin { .. }
        | BridgeCmd::JoinActivity { .. }
        | BridgeCmd::ListenAlong { .. }
        | BridgeCmd::StopListening
        | BridgeCmd::OpenActivityButton { .. } => {}
        BridgeCmd::ReportTyping { room_id, focused } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let Some(room) = workspace.room(&room_id) else {
                return;
            };
            let confirmed = !controller.sends.needs_first_confirmation();
            if let Err(rejection) = controller
                .typing
                .send_if_allowed(&session, settings, confirmed, room, focused, Instant::now())
                .await
            {
                controller.disconnect().await;
                let _ = event_tx.send(BridgeEvent::Rejected {
                    rejection,
                    reason: rejection.reason(),
                });
            }
        }
        BridgeCmd::RosterShow {
            guild_id,
            room_id,
            is_thread,
            list_id,
            first_row,
            last_row,
        } => {
            let resolved_list_id = list_id.or_else(|| {
                controller
                    .reducer
                    .directory
                    .guild(&guild_id)
                    .and_then(|d| d.member_list_id(&room_id))
            });
            let instance = controller
                .reducer
                .directory
                .guild(&guild_id)
                .map_or(0, |d| d.instance());
            controller.roster.show(
                &mut controller.reducer.members,
                &guild_id,
                &room_id,
                is_thread,
                resolved_list_id.as_deref(),
                instance,
                first_row,
                last_row,
                Instant::now(),
            );
            // Push cached roster rows immediately if available.
            if let Some(roster) = controller.reducer.members.roster()
                && let Some(guild) = controller.reducer.directory.guild(&guild_id)
            {
                let rows = models::live_member_rows(
                    roster,
                    guild,
                    &controller.reducer.directory.users,
                    &controller.reducer.directory.presence,
                    settings.nicknames,
                );
                let _ = event_tx.send(BridgeEvent::Updates {
                    state: controller.state(),
                    updates: Vec::new(),
                    groups: Vec::new(),
                    removed_groups: Vec::new(),
                    rooms: Vec::new(),
                    removed_rooms: Vec::new(),
                    relationships: None,
                    friends: None,
                    notifications: None,
                    activity: None,
                    typing: Vec::new(),
                    member_rows: Some((guild_id, rows)),
                    presence_updates: Vec::new(),
                });
            }
        }
        BridgeCmd::RosterHide => {
            controller
                .roster
                .hide(&mut controller.reducer.members, Instant::now());
        }
        BridgeCmd::EmailLogin { login, password } => {
            match email_auth.login(&login, &password).await {
                Ok(AuthResult::SignedIn(secret)) => {
                    let _ = event_tx.send(BridgeEvent::EmailAuthResult {
                        signed_in: Some(secret),
                        mfa: None,
                        error: None,
                        captcha: false,
                    });
                }
                Ok(AuthResult::Mfa {
                    ticket,
                    login_instance_id,
                    methods,
                }) => {
                    let _ = event_tx.send(BridgeEvent::EmailAuthResult {
                        signed_in: None,
                        mfa: Some((ticket, login_instance_id, methods)),
                        error: None,
                        captcha: false,
                    });
                }
                Err(EmailFlowError::Offline(_)) => {
                    let _ = event_tx.send(BridgeEvent::OfflineRefused {
                        operation: "email_login",
                    });
                }
                Err(EmailFlowError::Auth(err)) => {
                    let _ = event_tx.send(BridgeEvent::EmailAuthResult {
                        signed_in: None,
                        mfa: None,
                        error: Some(err.message),
                        captcha: err.captcha,
                    });
                }
            }
        }
        BridgeCmd::VerifyMfa {
            method,
            ticket,
            login_instance_id,
            code,
        } => match email_auth
            .verify_mfa(method, &ticket, &login_instance_id, &code)
            .await
        {
            Ok(AuthResult::SignedIn(secret)) => {
                let _ = event_tx.send(BridgeEvent::EmailAuthResult {
                    signed_in: Some(secret),
                    mfa: None,
                    error: None,
                    captcha: false,
                });
            }
            Ok(AuthResult::Mfa {
                ticket,
                login_instance_id,
                methods,
            }) => {
                let _ = event_tx.send(BridgeEvent::EmailAuthResult {
                    signed_in: None,
                    mfa: Some((ticket, login_instance_id, methods)),
                    error: None,
                    captcha: false,
                });
            }
            Err(EmailFlowError::Offline(_)) => {
                let _ = event_tx.send(BridgeEvent::OfflineRefused {
                    operation: "verify_mfa",
                });
            }
            Err(EmailFlowError::Auth(err)) => {
                let _ = event_tx.send(BridgeEvent::EmailAuthResult {
                    signed_in: None,
                    mfa: None,
                    error: Some(err.message),
                    captcha: err.captcha,
                });
            }
        },
        BridgeCmd::SendSms { ticket } => match email_auth.send_sms(&ticket).await {
            Ok(phone) => {
                let _ = event_tx.send(BridgeEvent::SmsSent {
                    phone: Some(phone),
                    error: None,
                });
            }
            Err(err) => {
                let _ = event_tx.send(BridgeEvent::SmsSent {
                    phone: None,
                    error: Some(err.to_string()),
                });
            }
        },
        BridgeCmd::StartQr { runner } => {
            if guard.is_offline() {
                let _ = guard.resolve();
                let _ = event_tx.send(BridgeEvent::OfflineRefused {
                    operation: "start_qr",
                });
                return;
            }
            if let Some((old_tx, old_handle)) = active_qr.take() {
                qr_gen.fetch_add(1, Ordering::SeqCst);
                let _ = old_tx.send(true);
                old_handle.abort();
            }
            let my_gen = qr_gen.fetch_add(1, Ordering::SeqCst) + 1;
            let (cancel_tx, cancel_rx) = watch::channel(false);
            let cancel_for_task = cancel_rx.clone();
            let tx = event_tx.clone();
            let gen_ref = qr_gen.clone();
            let handle = tokio::spawn(async move {
                let wrapped = DynQrRunner(runner);
                let update_tx = tx.clone();
                let update_gen = gen_ref.clone();
                let on_update = move |update: RemoteAuthUpdate| {
                    if update_gen.load(Ordering::SeqCst) == my_gen {
                        let _ = update_tx.send(BridgeEvent::QrUpdate(update));
                    }
                };
                let res = tokio::select! {
                    biased;
                    _ = async {
                        let mut rx = cancel_for_task;
                        while rx.changed().await.is_ok() {
                            if *rx.borrow() {
                                break;
                            }
                        }
                    } => {
                        if gen_ref.load(Ordering::SeqCst) == my_gen {
                            let _ = tx.send(BridgeEvent::QrFinished {
                                token: None,
                                stage: RemoteAuthStage::Canceled,
                                error: Some("Canceled.".into()),
                            });
                        }
                        return;
                    }
                    res = wrapped.run(&on_update, cancel_rx) => res,
                };
                if gen_ref.load(Ordering::SeqCst) == my_gen {
                    match res {
                        Ok(token) => {
                            let _ = tx.send(BridgeEvent::QrFinished {
                                token: Some(token),
                                stage: RemoteAuthStage::Approved,
                                error: None,
                            });
                        }
                        Err(err) => {
                            let _ = tx.send(BridgeEvent::QrFinished {
                                token: None,
                                stage: err.stage,
                                error: Some(err.to_string()),
                            });
                        }
                    }
                }
            });
            *active_qr = Some((cancel_tx, handle));
        }
        BridgeCmd::CancelQr => {
            qr_gen.fetch_add(1, Ordering::SeqCst);
            if let Some((tx, _handle)) = active_qr.take() {
                let _ = tx.send(true);
            }
        }
        BridgeCmd::LoadAccounts => {
            if let Some(mgr) = accounts.as_mut() {
                if cfg!(target_os = "linux") {
                    load_accounts_later(mgr, account_jobs);
                    return;
                }
                let _ = mgr.load().await;
                let _ = event_tx.send(BridgeEvent::AccountsChanged {
                    slots: mgr.slots.clone(),
                    notice: None,
                });
            }
        }
        BridgeCmd::RemoveAccount(id) => {
            if let Some(mgr) = accounts.as_mut() {
                mgr.remove(&id);
                let _ = persist_accounts(mgr, account_jobs, CHANGE_LOST).await;
                let _ = event_tx.send(BridgeEvent::AccountsChanged {
                    slots: mgr.slots.clone(),
                    notice: Some("Account removed.".into()),
                });
            }
        }
        BridgeCmd::SignOutAccount(id) => {
            if workspace.id() == &id {
                let _ = controller.disconnect().await;
            }
            if let Some(mgr) = accounts.as_mut() {
                mgr.clear_key(&id, "Signed out");
                let _ = persist_accounts(mgr, account_jobs, CHANGE_LOST).await;
                let _ = event_tx.send(BridgeEvent::AccountsChanged {
                    slots: mgr.slots.clone(),
                    notice: Some("Signed out.".into()),
                });
            }
            emit_state(event_tx, controller.state());
        }
        BridgeCmd::SaveAccount {
            id,
            name,
            handle,
            avatar,
            token,
        } => {
            if let Some(mgr) = accounts.as_mut() {
                mgr.upsert(AccountSlot::new(id, name, handle, avatar, Some(token)));
                let _ = persist_accounts(mgr, account_jobs, SIGN_IN_LOST).await;
                let _ = event_tx.send(BridgeEvent::AccountsChanged {
                    slots: mgr.slots.clone(),
                    notice: None,
                });
            }
        }
        BridgeCmd::LoadFriends => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Ok(list) =
                actions::load_friends(&session, &controller.reducer.directory.users).await
            {
                let _ = event_tx.send(BridgeEvent::FriendsRefreshed(list));
            }
        }
        BridgeCmd::AddFriend { username } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            match actions::add_friend(&session, &username, None, None).await {
                Ok(()) => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: format!("Friend request sent to {username}."),
                        is_error: false,
                    });
                }
                Err(err) => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: err.to_string(),
                        is_error: true,
                    });
                }
            }
        }
        BridgeCmd::AcceptFriend { user_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Err(err) = actions::accept_friend(&session, &user_id).await {
                let _ = event_tx.send(BridgeEvent::Notice {
                    text: err.to_string(),
                    is_error: true,
                });
            }
        }
        BridgeCmd::IgnoreFriend { user_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Err(err) = actions::ignore_friend_request(&session, &user_id).await {
                let _ = event_tx.send(BridgeEvent::Notice {
                    text: err.to_string(),
                    is_error: true,
                });
            }
        }
        BridgeCmd::RemoveFriend { user_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Err(err) = actions::remove_friend(&session, &user_id).await {
                let _ = event_tx.send(BridgeEvent::Notice {
                    text: err.to_string(),
                    is_error: true,
                });
            }
        }
        BridgeCmd::CreateDm { user_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Ok(value) = actions::create_dm(&session, &user_id).await
                && let Some(id) = value.get("id").and_then(|v| v.as_str())
            {
                let _ = event_tx.send(BridgeEvent::DmCreated(id.into()));
            }
        }
        BridgeCmd::LoadProfile { user_id, guild_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let answer = actions::load_profile(&session, &user_id, guild_id.as_deref()).await;
            let profile = match answer {
                Ok(value) => Some(models::parse_profile(&value)),
                // Refused for some accounts, which still have a name and picture.
                Err(_) => actions::load_user(&session, &user_id)
                    .await
                    .ok()
                    .map(|user| models::LoadedProfile {
                        user,
                        ..Default::default()
                    }),
            };
            if let Some(profile) = profile.filter(|profile| profile.user.id == user_id) {
                let _ = event_tx.send(BridgeEvent::ProfileLoaded(Box::new(profile)));
            }
        }
        BridgeCmd::LoadMentions => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Ok(rows) = actions::load_mentions(&session).await {
                let reducer = &mut controller.reducer;
                let items: Vec<NotificationItem> = rows
                    .into_iter()
                    .filter_map(|m| {
                        let room = workspace.room(&m.channel_id);
                        // Direct messages are listed by conversation.
                        if room.is_some_and(|r| r.channel.kind.is_dm()) {
                            return None;
                        }
                        // Discord does not learn what was read here, so go by our own record.
                        let read = layout.read_through.get(&m.channel_id);
                        if read.is_some_and(|read| compare_ids(&m.post.id, read).is_le()) {
                            return None;
                        }
                        let guild = Some(m.guild_id)
                            .filter(|guild| !guild.is_empty())
                            .or_else(|| room.and_then(|r| r.channel.guild_id.clone()))
                            .unwrap_or_else(|| "".into());
                        // Discord lists only what mentions the user. What names neither them
                        // nor everyone is about a role, known here or not.
                        let ping = reducer.ping(Some(&guild), &m.post).unwrap_or(Ping::Role);
                        Some(NotificationItem::from_post(
                            m.channel_id,
                            guild,
                            &m.post,
                            ping,
                        ))
                    })
                    .collect();
                reducer.merge_notifications(items);
                let list = reducer.notifications().to_vec();
                let _ = event_tx.send(BridgeEvent::MentionsRefreshed(list));
            }
        }
        BridgeCmd::SearchGuild {
            guild_id,
            query,
            offset,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Ok(rows) = actions::search_messages(&session, &guild_id, &query, offset).await {
                let hits = rows.into_iter().map(|h| (h.channel_id, h.post)).collect();
                let _ = event_tx.send(BridgeEvent::SearchResults { guild_id, hits });
            }
        }
        BridgeCmd::LoadPins { channel_id, before } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let appended = before.is_some();
            match actions::load_pins(&session, &channel_id, before.as_deref()).await {
                Ok(page) => {
                    let posts = page
                        .items
                        .iter()
                        .filter_map(|item| {
                            let raw = item.get("message").unwrap_or(item);
                            let mut post = aaacord_content::parse::parse_post(raw).ok()?;
                            post.pinned = true;
                            Some(std::sync::Arc::new(post))
                        })
                        .collect();
                    let _ = event_tx.send(BridgeEvent::PinsLoaded {
                        channel_id,
                        appended,
                        posts,
                        next_before: page.before.map(Id::from),
                        error: None,
                    });
                }
                Err(aaacord_net::error::Error::SessionRejected(rejection)) => {
                    controller.disconnect().await;
                    let _ = event_tx.send(BridgeEvent::Rejected {
                        rejection,
                        reason: rejection.reason(),
                    });
                }
                Err(err) => {
                    let _ = event_tx.send(BridgeEvent::PinsLoaded {
                        channel_id,
                        appended,
                        posts: Vec::new(),
                        next_before: None,
                        error: Some(err.to_string()),
                    });
                }
            }
        }
        BridgeCmd::LoadActiveThreads { guild_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            if let Ok(threads) = actions::load_active_threads(&session, &guild_id).await {
                let _ = event_tx.send(BridgeEvent::ThreadsLoaded { guild_id, threads });
            }
        }
        BridgeCmd::CreateThread {
            channel_id,
            guild_id,
            title,
            auto_archive,
            kind,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            match actions::create_thread(
                &session,
                &channel_id,
                &guild_id,
                &title,
                auto_archive,
                kind,
            )
            .await
            {
                Ok(Some(thread)) => {
                    let _ = event_tx.send(BridgeEvent::ThreadsLoaded {
                        guild_id,
                        threads: vec![thread],
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: err.to_string(),
                        is_error: true,
                    });
                }
            }
        }
        BridgeCmd::CreateForumPost {
            channel_id,
            guild_id,
            title,
            message,
            auto_archive,
            tags,
        } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let tag_refs: Vec<&str> = tags.iter().map(String::as_str).collect();
            match actions::create_forum_post(
                &session,
                &channel_id,
                &guild_id,
                &title,
                &message,
                auto_archive,
                &tag_refs,
            )
            .await
            {
                Ok(Some(thread)) => {
                    let _ = event_tx.send(BridgeEvent::ThreadsLoaded {
                        guild_id,
                        threads: vec![thread],
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    let _ = event_tx.send(BridgeEvent::Notice {
                        text: err.to_string(),
                        is_error: true,
                    });
                }
            }
        }
        BridgeCmd::JoinThread { thread_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let _ = actions::join_thread(&session, &thread_id).await;
        }
        BridgeCmd::LeaveThread { thread_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let _ = actions::leave_thread(&session, &thread_id).await;
        }
        BridgeCmd::LoadCommands { guild_id } => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let commands = match actions::load_command_index(&session, guild_id.as_deref()).await {
                Ok(index) => Some(models::parse_commands(&index).into()),
                Err(aaacord_net::error::Error::SessionRejected(rejection)) => {
                    reject(controller, event_tx, rejection).await;
                    return;
                }
                Err(_) => None,
            };
            let _ = event_tx.send(BridgeEvent::CommandsLoaded { guild_id, commands });
        }
        BridgeCmd::RunCommand {
            room,
            guild_id,
            command,
            nonce,
        } => {
            let result = match controller.session().cloned() {
                Some(session) => {
                    let (path, values) = models::command_parts(&command);
                    actions::run_command(
                        &session,
                        Target {
                            channel: &room,
                            guild: guild_id.as_deref(),
                        },
                        &models::command_ref(&command.command),
                        &path,
                        &values,
                        &nonce,
                    )
                    .await
                }
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            if let Err(err) = result {
                let _ = event_tx.send(BridgeEvent::CommandFailed {
                    nonce,
                    error: err.to_string(),
                });
                if let aaacord_net::error::Error::SessionRejected(rejection) = err {
                    reject(controller, event_tx, rejection).await;
                }
            }
        }
        BridgeCmd::Autocomplete {
            room,
            guild_id,
            command,
            query,
            nonce,
        } => {
            let (Some(session), Some(option)) =
                (controller.session().cloned(), command.next_option())
            else {
                return;
            };
            let (path, values) = models::command_parts(&command);
            let focused = CommandValue {
                name: &option.name,
                kind: option.kind as i32,
                value: query.into(),
            };
            let result = actions::autocomplete_command(
                &session,
                Target {
                    channel: &room,
                    guild: guild_id.as_deref(),
                },
                &models::command_ref(&command.command),
                &path,
                &values,
                &focused,
                &nonce,
            )
            .await;
            if let Err(aaacord_net::error::Error::SessionRejected(rejection)) = result {
                reject(controller, event_tx, rejection).await;
            }
        }
        BridgeCmd::SubmitModal {
            modal,
            values,
            nonce,
        } => {
            let result = match controller.session().cloned() {
                Some(session) => {
                    let submit = ModalSubmit {
                        id: &modal.id,
                        application_id: &modal.application_id,
                        channel_id: &modal.channel_id,
                        guild_id: modal.guild_id.as_deref(),
                        custom_id: &modal.custom_id,
                        components: models::modal_answer(&modal, &values),
                    };
                    actions::submit_modal(&session, &submit, &nonce).await
                }
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            let error = result.as_ref().err().map(|err| match err {
                aaacord_net::error::Error::RateLimited { .. } => err.to_string(),
                _ => "Couldn’t submit form.".to_owned(),
            });
            let _ = event_tx.send(BridgeEvent::ModalSent { nonce, error });
            if let Err(aaacord_net::error::Error::SessionRejected(rejection)) = result {
                reject(controller, event_tx, rejection).await;
            }
        }
        BridgeCmd::LoadGifs { query } => {
            let Some(session) = controller.session().cloned() else {
                let _ = event_tx.send(BridgeEvent::GifsLoaded {
                    query,
                    result: Err("Sign in to use Discord GIFs.".into()),
                });
                return;
            };
            let answer = match &query {
                Some(query) => actions::search_gifs(&session, query, GIF_PAGE).await,
                None => actions::trending_gifs(&session, GIF_PAGE).await,
            };
            let result = match answer {
                Ok(value) => Ok(models::parse_gifs(&value)),
                Err(aaacord_net::error::Error::SessionRejected(rejection)) => {
                    controller.disconnect().await;
                    let _ = event_tx.send(BridgeEvent::Rejected {
                        rejection,
                        reason: rejection.reason(),
                    });
                    return;
                }
                Err(aaacord_net::error::Error::RateLimited { .. }) => {
                    Err("Too many GIF requests. Try again shortly.".to_owned())
                }
                Err(_) => Err("Couldn’t load Discord GIFs.".to_owned()),
            };
            let _ = event_tx.send(BridgeEvent::GifsLoaded { query, result });
        }
        BridgeCmd::LoadFavoriteGifs => {
            let Some(session) = controller.session().cloned() else {
                return;
            };
            let result = actions::load_favorite_gifs(&session).await;
            let _ = event_tx.send(BridgeEvent::FavoriteGifsLoaded(
                result
                    .map(|gifs| gifs.into_iter().map(models::synced_gif).collect())
                    .ok(),
            ));
        }
        BridgeCmd::PreviewInvite { input } => {
            let result = match controller.session().cloned() {
                Some(session) => actions::preview_invite(&session, &input).await,
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            let result = settle(controller, event_tx, result).await;
            let _ =
                event_tx.send(BridgeEvent::InvitePreview(result.map_err(|err| {
                    refusal(&err, "join a server", |err| err.invite_message())
                })));
        }
        BridgeCmd::AcceptInvite { input } => {
            let result = match controller.session().cloned() {
                Some(session) => actions::accept_invite(&session, &input).await,
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            let result = settle(controller, event_tx, result).await;
            let _ = event_tx.send(BridgeEvent::ServerJoined(match result {
                // A new one is announced over the gateway, which is read after this.
                Ok(info) => Ok(JoinedServer {
                    outcome: if workspace.group(&info.guild_id).is_some() {
                        JoinOutcome::Already
                    } else {
                        JoinOutcome::Joined
                    },
                    name: info.guild_name,
                }),
                Err(err) => Err(refusal(&err, "join a server", |err| err.invite_message())),
            }));
        }
        BridgeCmd::CreateServer { name } => {
            let result = match controller.session().cloned() {
                Some(session) => actions::create_server(&session, &name).await,
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            let result = settle(controller, event_tx, result).await;
            let _ = event_tx.send(BridgeEvent::ServerJoined(match result {
                Ok(_) => Ok(JoinedServer {
                    name,
                    outcome: JoinOutcome::Created,
                }),
                Err(err) => Err(refusal(&err, "create a server", |err| {
                    err.create_guild_message()
                })),
            }));
        }
        BridgeCmd::LeaveServer { guild_id } => {
            let result = match controller.session().cloned() {
                Some(session) => actions::leave_server(&session, &guild_id).await,
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            if let Err(err) = settle(controller, event_tx, result).await {
                let _ = event_tx.send(BridgeEvent::Notice {
                    text: refusal(&err, "leave a server", |err| err.server_action_message()),
                    is_error: true,
                });
            }
        }
        BridgeCmd::CreateInvite { channel_id } => {
            let result = match controller.session().cloned() {
                Some(session) => actions::create_invite(&session, &channel_id).await,
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            let result = settle(controller, event_tx, result).await;
            let _ = event_tx.send(BridgeEvent::InviteCreated {
                channel_id,
                result: result.map_err(|err| {
                    refusal(&err, "create an invite", |err| err.server_action_message())
                }),
            });
        }
        BridgeCmd::ForgetAlerts { list, message } => {
            controller.reducer.forget_alerts(list, message.as_ref());
        }
        BridgeCmd::RevokeInvite { code } => {
            let result = match controller.session().cloned() {
                Some(session) => actions::revoke_invite(&session, &code).await,
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            let result = settle(controller, event_tx, result).await;
            let _ = event_tx.send(BridgeEvent::InviteRevoked {
                code,
                result: result.map_err(|err| {
                    refusal(&err, "revoke an invite", |err| err.server_action_message())
                }),
            });
        }
        BridgeCmd::SetNickname { guild_id, nick } => {
            let result = match controller.session().cloned() {
                Some(session) => actions::set_nickname(&session, &guild_id, nick.as_deref()).await,
                None => Err(aaacord_net::error::Error::NotConnected),
            };
            let result = settle(controller, event_tx, result).await;
            let result = match result {
                Ok(member) => {
                    // The gateway repeats this later. Taken now, so the name shown is the one
                    // Discord answered with.
                    let update = models::own_member_update(
                        &member,
                        &guild_id,
                        workspace.id(),
                        nick.as_deref(),
                    );
                    let ctx = aaacord_session::DispatchContext::new(
                        settings,
                        chrono::Utc::now(),
                        Instant::now(),
                    );
                    let updates = controller.reducer.apply(
                        "GUILD_MEMBER_UPDATE",
                        &update,
                        workspace,
                        layout,
                        ctx,
                    );
                    forward_updates(controller, updates, workspace, accounts, event_tx);
                    Ok(())
                }
                Err(err) => Err(refusal(&err, "change your nickname", |err| {
                    err.server_action_message()
                })),
            };
            let _ = event_tx.send(BridgeEvent::NicknameSet {
                guild_id,
                nick,
                result,
            });
        }
        BridgeCmd::CallFocus(focused) => calls.focus(controller, focused),
        BridgeCmd::Shutdown => {}
    }
}
