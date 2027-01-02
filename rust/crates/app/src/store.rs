//! The application model every view reads: settings, the open workspace, live session
//! state, and change events.
//!
//! Change state through [`Store::edit`] or [`Store::configure`], naming what changed, so
//! views redraw only for events that concern them. Never hold copies of rooms or settings
//! in a view beyond what one frame needs.

use crate::calls::CallCenter;
use crate::live::{
    ActivitySend, BridgeCmd, BridgeEvent, CallDepsFactory, CallFeed, CallLink, JoinedServer,
    LiveBridge, RoomDelta, TypingLine,
};
use crate::message_log_store::{self, LoggedMessageChange};
use crate::tools::{AppCommand, CommandChoice, CommandModal, ModalFieldValue, StagedCommand};
use aaacord_content::emoji::{self, EmojiEntry};
use aaacord_directory::{UserCache, presence::Presence};
use aaacord_net::api::{EmojiFrecencyEntry, FrecencySettings, InviteInfo, new_interaction_nonce};
use aaacord_net::email_auth::AuthMethods;
use aaacord_net::remote_auth::{RemoteAuthStage, RemoteAuthUpdate};
use aaacord_net::secret::Secret;
use aaacord_session::calls::contract::{CallSnapshot, CallUpdate};
use aaacord_session::{
    AccountSlot, ActivityHit, AlertList, ControllerState, InteractionUpdate, NotificationItem,
    SendOutcome, SessionUpdate, TransportGuard, TransportGuardError,
};
use aaacord_state::settings::MessageLogRetention;
use aaacord_state::sidebar::promote_dms;
use aaacord_state::{Layout, Room, Settings, Workspace, sample, workspace::QueuedSend};
use aaacord_types::{Channel, Id, Post, Reaction, Relationship, User, UserStatus, compare_ids};
use gpui::{Context, Entity, EventEmitter, Task};
use std::{
    collections::{BTreeMap, HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

const SAVE_DELAY: Duration = Duration::from_millis(500);
/// How long quitting waits for the call and the session to close.
const EXIT_LIMIT: Duration = Duration::from_secs(8);
/// The session ends a typing line itself, unless it is busy for this much longer.
const TYPING_GRACE: Duration = Duration::from_millis(500);

/// What the session reads from the layout at once: volumes, muted rooms and splits.
fn call_layout(layout: &Layout) -> impl PartialEq + use<> {
    (
        layout.volumes.clone(),
        layout.muted.clone(),
        // The session keeps split rooms loaded, so it has to know them too.
        layout.split_room_id.clone(),
        layout.split_room_id2.clone(),
    )
}

/// Servers start closed until the reader has opened them once, as in the C# client. An
/// account in many servers would otherwise get every channel of all of them at once.
fn fold_new_servers(groups: impl IntoIterator<Item = Id>, layout: &mut Layout) {
    for id in groups {
        if &*id != aaacord_state::workspace::DM_GROUP_ID && !layout.servers.contains(&id) {
            layout.folded.insert(id);
        }
    }
}

/// Populates offline demo presences and shared activity so rich presence cards can be seen
/// without a live account.
fn seed_demo_presence(live: &mut LiveState) {
    use aaacord_directory::presence::{Activity, Platform, Status};
    use aaacord_types::activity::{OwnActivity, flag, kind};
    let now_ms = chrono::Utc::now().timestamp_millis();
    live.presences.insert(
        "mika".into(),
        Presence {
            status: Status::Online,
            custom: "".into(),
            activities: vec![Activity {
                kind: kind::PLAYING,
                name: "Pixel Workshop".into(),
                details: "Co-op Level Editor".into(),
                state: "In a match".into(),
                start: Some(now_ms - 18 * 60 * 1000),
                application_id: "100000000000000001".into(),
                party_id: "party-pixel-workshop".into(),
                party_size: Some((2, 4)),
                flags: flag::JOIN,
                buttons: vec!["Watch stream".into(), "Project page".into()],
                ..Activity::default()
            }],
            platforms: vec![Platform::Desktop],
        },
    );
    live.presences.insert(
        "nico".into(),
        Presence {
            status: Status::Idle,
            custom: "".into(),
            activities: vec![Activity {
                kind: kind::LISTENING,
                name: "Spotify".into(),
                details: "Rain on the Roof".into(),
                state: "Lo-Fi Radio".into(),
                start: Some(now_ms - 90 * 1000),
                end: Some(now_ms + 150 * 1000),
                party_id: "spotify:nico-session".into(),
                sync_id: "4cOdK2wGLETKBW3PvgPWqT".into(),
                flags: flag::SYNC,
                ..Activity::default()
            }],
            platforms: vec![Platform::Desktop],
        },
    );
    live.own_activities = vec![OwnActivity {
        name: "Pixel Workshop".into(),
        kind: kind::PLAYING,
        details: "Designing the east platform".into(),
        ..OwnActivity::default()
    }];
}

/// Puts direct messages in the order of their latest message where the saved order says
/// nothing, and brings those with unread messages to the top.
fn sort_new_dms(workspace: &Workspace, layout: &mut Layout) {
    let Some(group) = workspace.group(aaacord_state::workspace::DM_GROUP_ID) else {
        return;
    };
    let latest = |id: &Id| {
        let room = workspace.room(id);
        room.and_then(|r| r.channel.last_id.clone())
            .unwrap_or_else(|| "0".into())
    };
    let newest_first = |ids: &mut Vec<Id>| ids.sort_by(|a, b| compare_ids(&latest(b), &latest(a)));
    let mut unlisted = group.rooms.clone();
    unlisted.retain(|id| !layout.dm_order.contains(id));
    newest_first(&mut unlisted);
    layout.dm_order.extend(unlisted);
    let mut unread = group.rooms.clone();
    unread.retain(|id| {
        !layout.muted.contains(id) && workspace.room(id).is_some_and(|room| room.unread > 0)
    });
    newest_first(&mut unread);
    promote_dms(workspace, layout, &unread);
}

/// What happened to one room's messages. Ids refer to `Room::messages`.
#[derive(Clone, Debug, PartialEq)]
pub enum MessageChange {
    /// Loaded, replaced or reordered: rebuild the list.
    Reset,
    Added(Id),
    /// Older history now precedes the message that used to be first.
    Prepended,
    Updated(Id),
    Removed(Id),
}

#[derive(Clone, Debug, PartialEq)]
pub enum StoreEvent {
    /// A different room is in front, or the set or order of tabs changed.
    Tabs,
    /// Sidebar content: groups, rooms, unread counts, folding, voice participants.
    Sidebar,
    Messages {
        room: Id,
        change: MessageChange,
    },
    /// Draft, reply, edit, uploads, sticker or sending state of a room.
    Composer(Id),
    /// Members, roles or presence of a group.
    Members(Id),
    /// Anything in `Settings` other than the layout of the current account.
    Settings,
    /// Bring a loaded message into view and mark it.
    Reveal {
        room: Id,
        message: Id,
    },
    /// Friends, notifications, activity, or presence changed.
    Social,
    /// A message arrived that may be worth an alert.
    Alert {
        room: Id,
        post: Arc<Post>,
        ping: Option<aaacord_state::alerts::Ping>,
    },
    /// Account slots, controller state, or active user changed.
    Accounts,
    /// Linux: the saved accounts arrived after startup, or could not be read.
    AccountsLoaded,
    /// Incoming typing indicator line changed for a room.
    Typing(Id),
    /// Live notice or rejection status changed.
    LiveStatus,
    /// First-send confirmation prompt is waiting for the user.
    FirstSendRequired,
    /// Email/MFA/SMS or QR sign-in state changed.
    AuthUpdated,
    /// Remote guild search hits arrived.
    SearchReady,
    /// Profile lookup returned.
    ProfileReady(Id),
    /// GIF search/trending catalog updated.
    GifsReady,
    /// Slash commands were loaded, for a server or for direct messages.
    CommandsReady,
    /// An app offered values for the option being typed.
    CommandChoices,
    /// An app asks for a form to be filled in; see [`LiveState::modal`].
    CommandModal(Id),
    /// Whether the form with this nonce went out, or why not.
    ModalSent {
        nonce: String,
        error: Option<String>,
    },
    /// Active threads loaded for a guild.
    ThreadsReady(Id),
    /// Pinned messages cache updated for a room.
    Pins(Id),
    /// Session edit/delete message log updated.
    MessageLog,
    /// A server dialog has an answer; see [`LiveState::server_answers`].
    ServerAnswer,
    /// An external HTTP(S) address the user should confirm before opening.
    OpenUrl(String),
}

/// What came of something asked for in a server dialog.
#[derive(Clone, Debug)]
pub enum ServerAnswer {
    Preview(Result<InviteInfo, String>),
    Joined(Result<JoinedServer, String>),
    Invite {
        channel_id: Id,
        result: Result<String, String>,
    },
    Revoked {
        code: String,
        result: Result<(), String>,
    },
    Nickname {
        guild_id: Id,
        nick: Option<String>,
        result: Result<(), String>,
    },
}

/// Pending first-send confirmation state (never retried without explicit user consent).
#[derive(Clone, Debug)]
pub struct PendingFirstSend {
    pub room: Id,
    pub prompt: String,
    pub draft: Option<QueuedSend>,
    pub activity: Option<ActivitySend>,
}

/// Latest auth / QR state delivered from the background Tokio session actor.
#[derive(Clone, Debug, Default)]
pub struct AuthSnapshot {
    pub signed_in_token: Option<Secret>,
    pub mfa: Option<(Secret, String, AuthMethods)>,
    pub email_error: Option<String>,
    pub email_captcha: bool,
    pub sms_phone: Option<String>,
    pub sms_error: Option<String>,
    pub qr_update: Option<RemoteAuthUpdate>,
    pub qr_finished: Option<(Option<Secret>, RemoteAuthStage, Option<String>)>,
}

pub type CachedProfile = crate::live::models::LoadedProfile;

/// Cached server pins for one channel.
#[derive(Clone, Debug, Default)]
pub struct PinnedCache {
    pub posts: Vec<Arc<Post>>,
    pub before: Option<Id>,
    pub loading: bool,
    pub error: Option<String>,
}

/// The search (`None` is trending) and what was found, or why nothing was.
pub type GifAnswer = (Option<String>, Result<Vec<crate::tools::GifItem>, String>);

/// How long a command index is used before it is asked for again.
const COMMANDS_FRESH: Duration = Duration::from_secs(600);
/// How long a failed one is left alone.
const COMMANDS_RETRY: Duration = Duration::from_secs(10);

/// Slash commands and what is waiting for an answer to one.
#[derive(Default)]
pub struct CommandState {
    /// By server; `None` holds those for direct messages.
    index: HashMap<Option<Id>, (Instant, Arc<[AppCommand]>)>,
    failed: HashMap<Option<Id>, Instant>,
    loading: HashSet<Option<Id>>,
    /// The room and index of commands that were sent, by nonce.
    pending: HashMap<String, (Id, Option<Id>)>,
    pending_modals: HashSet<String>,
    /// The latest values from an app, with the nonce they were asked for under.
    pub choices: Option<(String, Vec<CommandChoice>)>,
    /// A form that no room has shown yet.
    pub modal: Option<CommandModal>,
}

#[derive(Default)]
pub struct SyncedEmojiFrecency {
    pub reaction_frecency: Vec<EmojiFrecencyEntry>,
    pub emoji_frecency: Vec<EmojiFrecencyEntry>,
    pub favorite_emojis: Vec<String>,
}

fn emoji_identity(entry: &EmojiEntry) -> String {
    match &entry.custom {
        Some(custom) => custom.id.to_string(),
        None => entry.token.replace('\u{fe0f}', ""),
    }
}

/// Non-workspace live state kept on the UI thread for zero-lock rendering.
#[derive(Default)]
pub struct LiveState {
    pub accounts: Vec<AccountSlot>,
    pub accounts_notice: Option<String>,
    pub relationships: Vec<Relationship>,
    pub friends: Vec<crate::social::FriendEntry>,
    pub notifications: Vec<NotificationItem>,
    pub activity: Vec<ActivityHit>,
    pub presences: HashMap<Id, Presence>,
    pub users: UserCache,
    /// The line of each room, and the timer that ends it if the session does not: the
    /// session answers nothing while it waits for a request.
    typing_lines: HashMap<Id, (String, Task<()>)>,
    pub member_rows: HashMap<Id, Vec<crate::members::Row>>,
    pub pending_first_send: Option<PendingFirstSend>,
    pub last_notice: Option<(String, bool)>,
    pub rejected_reason: Option<&'static str>,
    pub custom_emoji: String,
    pub custom_text: String,
    pub self_user: Option<User>,
    pub auth: AuthSnapshot,
    pub search_hits: Vec<(Id, Post)>,
    /// Answers for the server dialogs that the shell has not taken yet.
    pub server_answers: Vec<ServerAnswer>,
    pub profiles: HashMap<Id, CachedProfile>,
    /// Favorites from Discord's own client.
    pub synced_gifs: Vec<crate::tools::GifItem>,
    /// The settings holding them and the emoji ranks are here or on the way.
    pub favorites_asked: bool,
    /// Requests made for them for this account.
    pub frecency_tries: u8,
    pub emoji_frecency: SyncedEmojiFrecency,
    /// When this session reacted with each emoji.
    pub local_reactions: BTreeMap<String, Vec<u64>>,
    pub mentions_asked: bool,
    /// What is trending.
    pub gifs: Vec<crate::tools::GifItem>,
    /// The latest answer of the GIF service and the search it belongs to.
    pub gif_answer: Option<GifAnswer>,
    pub commands: CommandState,
    pub threads: HashMap<Id, Vec<Channel>>,
    pub pins: HashMap<Id, PinnedCache>,
    pub message_log: Vec<String>,
    /// Structured entries behind `message_log`, newest first, for persistence and hydration.
    pub message_log_entries: Vec<LoggedMessageChange>,
    /// What this account shares now.
    pub own_activities: Vec<aaacord_types::activity::OwnActivity>,
    /// Whose music is being followed.
    pub listening: Option<Id>,
    /// A message to show as soon as its part of the history has loaded.
    pub jump: Option<(Id, Id)>,
}

pub struct Store {
    settings: Settings,
    workspace: Workspace,
    /// `None` in screenshots, benchmarks and tests: nothing is read or written.
    path: Option<PathBuf>,
    saving: Option<Task<()>>,
    bridge: LiveBridge,
    live: LiveState,
    calls: Option<Entity<CallCenter>>,
    /// The live account's call engine, while it runs.
    call_link: Option<(Id, CallLink)>,
    /// Its last state, for a [`CallCenter`] attached afterwards.
    call_snapshot: Option<Arc<CallSnapshot>>,
    call_focus: bool,
    /// The rooms on screen whose messages have been asked for.
    shown: Vec<Id>,
    #[cfg(not(test))]
    wakeup: Option<Task<()>>,
}

impl EventEmitter<StoreEvent> for Store {}

fn sounds_dir(path: &Option<PathBuf>) -> Option<PathBuf> {
    Some(path.as_ref()?.parent()?.join("sounds"))
}

/// Adds earlier versions from the persisted message log to posts that arrived without them
/// (for example after a restart), oldest first.
fn hydrate_message_history(
    settings: &Settings,
    entries: &[LoggedMessageChange],
    account_id: &str,
    room_id: &Id,
    messages: &mut [Arc<Post>],
) {
    if !settings.message_log || !settings.message_log_retention.persists() || entries.is_empty() {
        return;
    }
    let room = &**room_id;
    for post in messages {
        if post.deleted {
            continue;
        }
        let message_id = post.id.to_string();
        let mut additions: Vec<aaacord_types::Text> = Vec::new();
        for logged in entries.iter().rev() {
            if logged.account_id != account_id
                || logged.room_id.as_deref() != Some(room)
                || logged.message_id.as_deref() != Some(message_id.as_str())
            {
                continue;
            }
            let Some(previous) = logged.previous_text.as_deref() else {
                continue;
            };
            if previous.is_empty()
                || &*post.text == previous
                || post.history.iter().any(|text| &**text == previous)
                || additions.iter().any(|text| &**text == previous)
            {
                continue;
            }
            additions.push(Arc::from(previous));
        }
        if !additions.is_empty() {
            Arc::make_mut(post).history.extend(additions);
        }
    }
}

impl Store {
    /// The picture of an account as far as it is known: the one it chose for `guild`, or
    /// its own. See [`crate::face`].
    pub fn face(&self, guild: Option<&str>, user: &str) -> Option<gpui::SharedString> {
        use crate::face;
        if self.is_offline() {
            return None;
        }
        guild
            .and_then(|id| face::member(guild, self.workspace.group(id)?.member(user)?))
            .or_else(|| face::account(user, &self.live.users.get(user)?.avatar))
            .or_else(|| {
                let me = self.live.self_user.as_ref().filter(|me| &*me.id == user)?;
                face::account(user, &me.avatar)
            })
            .or_else(|| {
                let known = self
                    .live
                    .relationships
                    .iter()
                    .find(|r| &*r.user.id == user)?;
                face::account(user, &known.user.avatar)
            })
    }

    /// The offline demo. Always uses [`TransportGuard::offline()`] and never touches
    /// `Transports::real()` or any accounts file.
    pub fn demo(mut settings: Settings, path: Option<PathBuf>) -> Self {
        settings.sounds_dir = sounds_dir(&path);
        let restore = settings.restore;
        let layout = settings.profile_mut(aaacord_types::DEMO_ID);
        let mut workspace = sample::create(layout, chrono::Utc::now());
        workspace.restore(restore, layout);
        let mut live = LiveState::default();
        seed_demo_presence(&mut live);
        let mut store = Self {
            settings,
            workspace,
            path,
            saving: None,
            bridge: LiveBridge::offline(),
            live,
            calls: None,
            call_link: None,
            call_snapshot: None,
            call_focus: false,
            shown: Vec::new(),
            #[cfg(not(test))]
            wakeup: None,
        };
        let account_id = store.workspace.id().to_string();
        store.load_persisted_message_log(&account_id);
        store
    }

    /// Creates an interactive store seeded with the local demo workspace while wired to
    /// `guard` and an explicit accounts file so sign-in and switching work live.
    /// Zero network calls happen until the user connects or `connect_on_startup` is enabled.
    pub fn live_interactive(
        mut settings: Settings,
        path: Option<PathBuf>,
        guard: Arc<TransportGuard>,
        accounts_path: Option<PathBuf>,
    ) -> Self {
        settings.sounds_dir = sounds_dir(&path);
        let restore = settings.restore;
        let layout = settings.profile_mut(aaacord_types::DEMO_ID);
        let mut workspace = sample::create(layout, chrono::Utc::now());
        workspace.restore(restore, layout);
        let settings_clone = settings.clone();
        let bridge = LiveBridge::with_guard(
            guard,
            accounts_path,
            settings_clone,
            aaacord_types::DEMO_ID.into(),
        );
        let mut live = LiveState::default();
        seed_demo_presence(&mut live);
        let mut store = Self {
            settings,
            workspace,
            path,
            saving: None,
            bridge,
            live,
            calls: None,
            call_link: None,
            call_snapshot: None,
            call_focus: false,
            shown: Vec::new(),
            #[cfg(not(test))]
            wakeup: None,
        };
        let account_id = store.workspace.id().to_string();
        store.load_persisted_message_log(&account_id);
        store
    }

    /// Resets the workspace back to the local demo after signing out or continuing offline.
    pub fn reset_to_demo(&mut self, cx: &mut Context<Self>) {
        let restore = self.settings.restore;
        let layout = self.settings.profile_mut(aaacord_types::DEMO_ID);
        let mut workspace = sample::create(layout, chrono::Utc::now());
        workspace.restore(restore, layout);
        self.workspace = workspace;
        self.live.self_user = None;
        self.live.presences.clear();
        self.live.own_activities.clear();
        self.live.listening = None;
        seed_demo_presence(&mut self.live);
        cx.emit(StoreEvent::Sidebar);
        cx.emit(StoreEvent::Tabs);
        cx.emit(StoreEvent::Accounts);
        cx.emit(StoreEvent::Social);
        cx.emit(StoreEvent::LiveStatus);
    }

    /// Clears transient one-shot email/MFA/QR auth results before a new auth flow begins.
    pub fn clear_auth_state(&mut self) {
        self.live.auth = AuthSnapshot::default();
    }

    /// Creates a store wired to a caller-supplied [`TransportGuard`] (injected fake
    /// transports for tests, or [`TransportGuard::live()`] for interactive sign-in).
    ///
    /// Pass `accounts_path: None` in `--shot`, `--bench`, demo mode, and all tests.
    pub fn live_with_guard(
        settings: Settings,
        path: Option<PathBuf>,
        guard: Arc<TransportGuard>,
        accounts_path: Option<PathBuf>,
    ) -> Self {
        Self::build_live(settings, path, |settings, self_id| {
            LiveBridge::with_guard(guard, accounts_path, settings, self_id)
        })
    }

    /// [`Self::live_with_guard`] with the call engine's devices and sockets supplied.
    pub fn live_with_calls(
        settings: Settings,
        path: Option<PathBuf>,
        guard: Arc<TransportGuard>,
        accounts_path: Option<PathBuf>,
        call_deps: CallDepsFactory,
    ) -> Self {
        Self::build_live(settings, path, |settings, self_id| {
            LiveBridge::with_call_deps(guard, accounts_path, settings, self_id, Some(call_deps))
        })
    }

    fn build_live(
        mut settings: Settings,
        path: Option<PathBuf>,
        bridge: impl FnOnce(Settings, Id) -> LiveBridge,
    ) -> Self {
        settings.sounds_dir = sounds_dir(&path);
        let self_id: Id = settings
            .active_profile_id
            .clone()
            .filter(|s| !s.is_empty())
            .unwrap_or_default()
            .into();
        let workspace = Workspace::new(self_id.clone(), "");
        let settings_clone = settings.clone();
        // Ensure layout profile exists for this workspace id.
        let _ = settings.profile_mut(&self_id);
        let bridge = bridge(settings_clone, self_id);
        let mut store = Self {
            settings,
            workspace,
            path,
            saving: None,
            bridge,
            live: LiveState::default(),
            calls: None,
            call_link: None,
            call_snapshot: None,
            call_focus: false,
            shown: Vec::new(),
            #[cfg(not(test))]
            wakeup: None,
        };
        let account_id = store.workspace.id().to_string();
        store.load_persisted_message_log(&account_id);
        store
    }

    /// Starts the async wakeup task that sleeps until the background Tokio session actor
    /// sends an event. Zero idle polling or timers.
    #[cfg(not(test))]
    pub fn start_wakeup(&mut self, cx: &mut Context<Self>) {
        if self.wakeup.is_some() {
            return;
        }
        let Some(mut rx) = self.bridge.take_event_rx() else {
            return;
        };
        self.wakeup = Some(cx.spawn(async move |this, cx| {
            while let Some(event) = rx.recv().await {
                if this
                    .update(cx, |store, cx| store.apply_bridge_event(event, cx))
                    .is_err()
                {
                    break;
                }
            }
        }));
    }

    /// Under `gpui::TestAppContext`, `TestScheduler` panics if a foreign OS thread wakes a
    /// foreground executor waker. Tests drain via [`Self::drain_bridge_events`]; production
    /// builds use pure async `rx.recv().await` above.
    #[cfg(test)]
    pub fn start_wakeup(&mut self, _cx: &mut Context<Self>) {}

    /// Drains any pending events from the background Tokio session actor.
    #[cfg(test)]
    pub fn drain_bridge_events(&mut self, cx: &mut Context<Self>) -> usize {
        let mut count = 0;
        while let Some(event) = self.bridge.try_recv() {
            self.apply_bridge_event(event, cx);
            count += 1;
        }
        count
    }

    /// Feeds one bridge event directly in tests without starting a Tokio worker.
    #[cfg(test)]
    pub fn apply_bridge_event_for_test(&mut self, event: BridgeEvent, cx: &mut Context<Self>) {
        self.apply_bridge_event(event, cx);
    }

    pub fn guard(&self) -> &Arc<TransportGuard> {
        self.bridge.guard()
    }

    pub fn bridge(&self) -> &LiveBridge {
        &self.bridge
    }

    pub fn bridge_mut(&mut self) -> &mut LiveBridge {
        &mut self.bridge
    }

    /// The shell creates the one [`CallCenter`] and hands it over once, before
    /// [`Self::start_wakeup`]. In the demo it stays without a sink.
    pub fn attach_calls(&mut self, calls: Entity<CallCenter>, cx: &mut Context<Self>) {
        self.calls = Some(calls);
        // Leave the call and close the devices before the process ends.
        cx.on_app_quit(|store, _| {
            store.bridge.shutdown(EXIT_LIMIT);
            async {}
        })
        .detach();
        if self.call_link.is_some() {
            self.connect_calls(cx);
        }
    }

    pub fn calls(&self) -> Option<&Entity<CallCenter>> {
        self.calls.as_ref()
    }

    /// Whether our window is focused. Push to talk and ring sounds depend on it.
    pub fn set_call_focus(&mut self, focused: bool) {
        if self.call_focus != focused {
            self.call_focus = focused;
            // The actor tells engines started later; the current one is told directly.
            let _ = self.bridge.send(BridgeCmd::CallFocus(focused));
            if let Some((_, link)) = &self.call_link {
                link.focus(focused);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn call_epoch(&self) -> Option<u64> {
        self.call_link.as_ref().map(|(_, link)| link.epoch())
    }

    #[cfg(not(test))]
    fn call_epoch(&self) -> Option<u64> {
        self.call_link.as_ref().map(|(_, link)| link.epoch())
    }

    fn link_calls(&mut self, self_id: Id, link: CallLink, cx: &mut Context<Self>) {
        // A new `READY` on the same engine must not forget the call in progress.
        if self.call_epoch() != Some(link.epoch()) {
            self.call_link = Some((self_id, link));
            self.call_snapshot = None;
            self.connect_calls(cx);
        }
    }

    fn unlink_calls(&mut self, cx: &mut Context<Self>) {
        if self.call_link.take().is_some() {
            self.call_snapshot = None;
            self.connect_calls(cx);
        }
    }

    /// Points the [`CallCenter`] at the current engine, or at none.
    fn connect_calls(&mut self, cx: &mut Context<Self>) {
        let Some(center) = self.calls.clone() else {
            return;
        };
        let (self_id, sink) = match &self.call_link {
            Some((id, link)) => (id.clone(), Some(link.sink())),
            None => ("".into(), None),
        };
        let snapshot = self.call_snapshot.clone();
        center.update(cx, |center, cx| {
            center.connect(self_id, sink, cx);
            if let Some(snapshot) = snapshot {
                center.apply(CallUpdate::Snapshot(snapshot), cx);
            }
        });
    }

    #[cfg(test)]
    pub(crate) fn apply_call_updates_for_test(&mut self, feed: &CallFeed, cx: &mut Context<Self>) {
        self.apply_call_updates(feed, cx);
    }

    fn apply_call_updates(&mut self, feed: &CallFeed, cx: &mut Context<Self>) {
        if self.call_epoch() != Some(feed.epoch()) {
            // Drain so `waking` cannot stay latched if an update arrives before `CallsReady`.
            let _ = feed.take();
            return;
        }
        for update in feed.take() {
            let notice = match &update {
                CallUpdate::Snapshot(snapshot) => {
                    self.call_snapshot = Some(snapshot.clone());
                    None
                }
                CallUpdate::Notice(text) => Some((text.to_string(), false)),
                CallUpdate::Failed(text) => Some((text.to_string(), true)),
                _ => None,
            };
            if let Some(notice) = notice {
                self.live.last_notice = Some(notice);
                cx.emit(StoreEvent::LiveStatus);
            }
            if let Some(center) = &self.calls {
                center.update(cx, |center, cx| center.apply(update, cx));
            }
        }
    }

    pub fn live(&self) -> &LiveState {
        &self.live
    }

    pub fn live_mut(&mut self) -> &mut LiveState {
        &mut self.live
    }

    pub fn is_offline(&self) -> bool {
        self.bridge.is_offline()
    }

    #[cfg(test)]
    pub fn has_pending_save(&self) -> bool {
        self.saving.is_some()
    }

    pub fn controller_state(&self) -> ControllerState {
        self.bridge.state()
    }

    pub fn settings(&self) -> &Settings {
        &self.settings
    }

    pub fn workspace(&self) -> &Workspace {
        &self.workspace
    }

    /// The current account's layout.
    pub fn layout(&self) -> &Layout {
        static EMPTY: LazyLock<Layout> = LazyLock::new(Layout::default);
        self.settings
            .profiles
            .get(&**self.workspace.id())
            .unwrap_or(&EMPTY)
    }

    pub fn room(&self, id: &str) -> Option<&Room> {
        self.workspace.tab(id)
    }

    pub fn typing_line(&self, room_id: &str) -> Option<&str> {
        self.live
            .typing_lines
            .get(room_id)
            .map(|(text, _)| text.as_str())
    }

    fn show_typing(&mut self, rooms: Vec<(Id, Option<TypingLine>)>, cx: &mut Context<Self>) {
        for (room, line) in rooms {
            match line {
                Some(TypingLine { text, lasts }) => {
                    let ended = room.clone();
                    let timer = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(lasts + TYPING_GRACE).await;
                        let _ = this.update(cx, |store, cx| {
                            store.show_typing(vec![(ended, None)], cx);
                        });
                    });
                    self.live.typing_lines.insert(room.clone(), (text, timer));
                }
                None => {
                    self.live.typing_lines.remove(&room);
                }
            }
            cx.emit(StoreEvent::Typing(room));
        }
    }

    /// What the first tab of the Notifications page lists: unread conversations and mentions
    /// of the user. `@everyone` and role mentions do not count.
    pub fn notification_count(&self) -> usize {
        if self.workspace.is_demo() {
            return self
                .workspace
                .rooms()
                .filter(|r| !r.is_page() && r.unread > 0)
                .count();
        }
        let layout = self.layout();
        let favorites_only = self.settings.notifications_favorites_only.0;
        let mentions = self.live.notifications.iter().filter(|n| {
            AlertList::of(n.ping) == AlertList::Personal
                && (!favorites_only || layout.favorite_servers.contains(&n.guild_id))
        });
        crate::live::models::unread_dms(&self.workspace, layout).count() + mentions.count()
    }

    /// Direct mentions and replies waiting in each room.
    pub fn pings(&self) -> HashMap<Id, u32> {
        let mut pings = HashMap::new();
        for item in &self.live.notifications {
            if AlertList::of(item.ping) == AlertList::Personal {
                *pings.entry(item.channel_id.clone()).or_default() += 1;
            }
        }
        pings
    }

    /// Whether reading a room would change anything: it has new messages or listed mentions.
    pub fn is_unread(&self, room: &Id) -> bool {
        self.workspace.room(room).is_some_and(|r| r.unread > 0)
            || self
                .live
                .notifications
                .iter()
                .any(|n| n.channel_id == *room)
    }

    /// Asks once per sign-in for the mentions that came in while nobody was connected.
    pub fn load_mentions_once(&mut self, cx: &mut Context<Self>) {
        if self.live.mentions_asked
            || self.workspace.is_demo()
            || self.bridge.state() != ControllerState::Live
        {
            return;
        }
        self.live.mentions_asked = true;
        let _ = self.live_send_cmd(BridgeCmd::LoadMentions, cx);
    }

    /// Synchronizes open tabs and current selection to the background session actor.
    pub fn sync_tabs(&mut self) {
        if self.bridge.is_offline() || self.workspace.is_demo() {
            return;
        }
        let tabs = self.workspace.tabs().to_vec();
        let current = self.workspace.current_id().cloned();
        let _ = self.bridge.send(BridgeCmd::SyncTabs(tabs));
        let _ = self.bridge.send(BridgeCmd::SyncCurrent(current));
    }

    /// Changes the workspace and its layout, then reports `events` in order.
    pub fn edit<R>(
        &mut self,
        events: impl IntoIterator<Item = StoreEvent>,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Workspace, &mut Layout) -> R,
    ) -> R {
        let id = self.workspace.id().clone();
        let heard = (!self.bridge.is_offline()).then(|| call_layout(self.layout()));
        let result = change(&mut self.workspace, self.settings.profile_mut(&id));
        let mut sync_current = false;
        let mut sync_sidebar = false;
        for event in events {
            if matches!(event, StoreEvent::Tabs) {
                sync_current = true;
            }
            if matches!(event, StoreEvent::Sidebar) {
                sync_sidebar = true;
            }
            cx.emit(event);
        }
        if !self.bridge.is_offline() {
            if sync_current {
                self.sync_tabs();
            }
            if sync_sidebar || heard.is_some_and(|heard| heard != call_layout(self.layout())) {
                let layout = Box::new(self.layout().clone());
                let _ = self.bridge.send(BridgeCmd::SyncLayout(layout));
            }
        }
        self.save_soon(cx);
        result
    }

    fn rebuild_message_log(&mut self) {
        self.live.message_log = self
            .live
            .message_log_entries
            .iter()
            .map(|entry| entry.display.clone())
            .collect();
    }

    fn load_persisted_message_log(&mut self, account_id: &str) {
        if !self.settings.message_log || !self.settings.message_log_retention.persists() {
            self.live.message_log_entries.clear();
            self.live.message_log.clear();
            return;
        }
        let entries = match self.path.as_deref() {
            Some(path) => {
                let log_path = message_log_store::log_path_beside(path);
                message_log_store::load_for_account(
                    &log_path,
                    account_id,
                    self.settings.message_log_retention,
                    chrono::Utc::now().timestamp(),
                )
            }
            None => Vec::new(),
        };
        self.live.message_log_entries = entries;
        self.rebuild_message_log();
    }

    /// Changes settings, normalizes them and reports [`StoreEvent::Settings`].
    pub fn configure(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        let was_logging = self.settings.message_log;
        let was_retention = self.settings.message_log_retention;
        change(&mut self.settings);
        self.settings.sounds_dir = sounds_dir(&self.path);
        self.settings.normalize();
        let logging = self.settings.message_log;
        let retention = self.settings.message_log_retention;
        if !logging {
            if was_logging
                || !self.live.message_log_entries.is_empty()
                || !self.live.message_log.is_empty()
            {
                self.live.message_log_entries.clear();
                self.live.message_log.clear();
                if let Some(path) = self.path.as_deref() {
                    let _ =
                        message_log_store::delete_file(&message_log_store::log_path_beside(path));
                }
                cx.emit(StoreEvent::MessageLog);
            }
        } else if retention != was_retention {
            let now = chrono::Utc::now().timestamp();
            if retention == MessageLogRetention::OnClose {
                if let Some(path) = self.path.as_deref() {
                    let _ =
                        message_log_store::delete_file(&message_log_store::log_path_beside(path));
                }
                message_log_store::prune(&mut self.live.message_log_entries, retention, now);
                self.rebuild_message_log();
            } else {
                message_log_store::prune(&mut self.live.message_log_entries, retention, now);
                self.rebuild_message_log();
                if let Some(path) = self.path.as_deref() {
                    let account_id = self.workspace.id().to_string();
                    let log_path = message_log_store::log_path_beside(path);
                    let _ = message_log_store::save_for_account(
                        &log_path,
                        &account_id,
                        &self.live.message_log_entries,
                        retention,
                        now,
                    );
                }
            }
            cx.emit(StoreEvent::MessageLog);
        }
        if !self.bridge.is_offline() {
            let _ = self
                .bridge
                .send(BridgeCmd::SyncSettings(Box::new(self.settings.clone())));
        }
        cx.emit(StoreEvent::Settings);
        self.save_soon(cx);
    }

    pub fn message_log(&self) -> &[String] {
        &self.live.message_log
    }

    /// Records an edit (`after: Some`) or deletion (`after: None`) if the message logger
    /// add-on and its filters permit it.
    pub fn record_message_change(
        &mut self,
        room_label: &str,
        before: &Post,
        after: Option<&str>,
        is_bot: bool,
        cx: &mut Context<Self>,
    ) {
        self.record_message_change_in_room(None, room_label, before, after, is_bot, cx);
    }

    /// [`Self::record_message_change`] with the room's id, so history can be restored later.
    pub fn record_message_change_in_room(
        &mut self,
        room_id: Option<&Id>,
        room_label: &str,
        before: &Post,
        after: Option<&str>,
        is_bot: bool,
        cx: &mut Context<Self>,
    ) {
        let deletion = after.is_none();
        let s = &self.settings;
        if before.deleted
            || before.text.is_empty()
            || after == Some(&*before.text)
            || !s.message_log
            || !(if deletion { s.log_deletes } else { s.log_edits })
            || (!s.log_own_messages && before.user_id == *self.workspace.id())
            || (!s.log_bots && (is_bot || before.bot))
        {
            return;
        }
        let retention = self.settings.message_log_retention;
        let now = chrono::Utc::now().timestamp();
        message_log_store::prune(&mut self.live.message_log_entries, retention, now);
        let kind = if deletion { "Deleted" } else { "Edited" };
        let stamp = chrono::Local::now().format("%X");
        let old = crate::messages::spoilers::conceal(&before.text);
        let mut display = format!(
            "{stamp}    {kind}   ·   {room_label}   ·   {}\n{old}",
            before.author
        );
        if let Some(next) = after {
            display.push_str("\n→ ");
            display.push_str(&crate::messages::spoilers::conceal(next));
        }
        let account_id = self.workspace.id().to_string();
        self.live.message_log_entries.insert(
            0,
            LoggedMessageChange {
                account_id: account_id.clone(),
                recorded_at: now,
                room_id: room_id.map(|id| id.to_string()),
                message_id: Some(before.id.to_string()),
                previous_text: after.is_some().then(|| before.text.to_string()),
                display,
            },
        );
        message_log_store::prune(&mut self.live.message_log_entries, retention, now);
        self.rebuild_message_log();
        if retention.persists()
            && let Some(path) = self.path.as_deref()
        {
            let log_path = message_log_store::log_path_beside(path);
            let _ = message_log_store::save_for_account(
                &log_path,
                &account_id,
                &self.live.message_log_entries,
                retention,
                now,
            );
        }
        cx.emit(StoreEvent::MessageLog);
    }

    pub fn clear_message_log(&mut self, cx: &mut Context<Self>) {
        self.live.message_log_entries.clear();
        self.live.message_log.clear();
        if let Some(path) = self.path.as_deref() {
            let account_id = self.workspace.id().to_string();
            let log_path = message_log_store::log_path_beside(path);
            let _ = message_log_store::clear_account(&log_path, &account_id);
        }
        cx.emit(StoreEvent::MessageLog);
    }

    // --- Live bridge actions (all guarded by TransportGuard) ---

    pub fn live_connect(
        &mut self,
        token: Secret,
        account_name: impl Into<String>,
        expected_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), TransportGuardError> {
        self.start_wakeup(cx);
        self.live.rejected_reason = None;
        self.live.last_notice = None;
        self.bridge.connect(token, account_name, expected_id)
    }

    pub fn live_switch_account(
        &mut self,
        token: Secret,
        account_name: impl Into<String>,
        expected_id: Option<String>,
        cx: &mut Context<Self>,
    ) -> Result<(), TransportGuardError> {
        self.start_wakeup(cx);
        self.live.rejected_reason = None;
        self.live.last_notice = None;
        let result = self.bridge.send(BridgeCmd::SwitchAccount {
            token,
            account_name: account_name.into(),
            expected_id,
        });
        if result.is_ok() {
            self.unlink_calls(cx);
        }
        result
    }

    pub fn live_disconnect(&mut self, cx: &mut Context<Self>) {
        let _ = self.bridge.send(BridgeCmd::Disconnect);
        self.bridge.set_state(ControllerState::Offline);
        self.unlink_calls(cx);
        let typed: Vec<_> = self.live.typing_lines.keys().cloned().collect();
        self.show_typing(typed.into_iter().map(|room| (room, None)).collect(), cx);
        self.live.member_rows.clear();
        self.live.pins.clear();
        self.live.own_activities.clear();
        self.live.listening = None;
        self.live.message_log_entries.clear();
        self.live.message_log.clear();
        if !self.settings.message_log_retention.persists()
            && let Some(path) = self.path.as_deref()
        {
            let _ = message_log_store::delete_file(&message_log_store::log_path_beside(path));
        }
        cx.emit(StoreEvent::MessageLog);
        cx.emit(StoreEvent::Accounts);
        cx.emit(StoreEvent::LiveStatus);
    }

    pub fn live_send_draft(&mut self, room_id: &Id, draft: QueuedSend, cx: &mut Context<Self>) {
        self.start_wakeup(cx);
        if let Err(TransportGuardError::OfflineRefused) =
            self.bridge.send_draft(room_id.clone(), draft)
        {
            self.live.last_notice = Some(("Unavailable in the demo.".to_owned(), true));
            cx.emit(StoreEvent::LiveStatus);
        }
    }

    pub fn live_confirm_first_send(&mut self, cx: &mut Context<Self>) {
        self.bridge.mark_first_send_confirmed();
        let _ = self.bridge.send(BridgeCmd::ConfirmFirstSend);
        if let Some(pending) = self.live.pending_first_send.take() {
            if let Some(send) = pending.activity {
                let _ = self.bridge.send(send.into());
            } else if let Some(draft) = pending.draft {
                let _ = self.bridge.send_draft(pending.room, draft);
            }
        }
        cx.emit(StoreEvent::FirstSendRequired);
    }

    pub fn live_cancel_first_send(&mut self, cx: &mut Context<Self>) {
        if let Some(pending) = self.live.pending_first_send.take()
            && let Some(draft) = pending.draft
        {
            let room_id = pending.room;
            self.edit([StoreEvent::Composer(room_id.clone())], cx, |space, _| {
                if let Some(room) = space.room_mut(&room_id) {
                    room.restore_draft(draft);
                }
            });
        }
        cx.emit(StoreEvent::FirstSendRequired);
    }

    /// Invites a room to what this account does. False if it waits for an answer or an account.
    pub fn live_invite_to_activity(
        &mut self,
        room_id: Id,
        app_id: Option<Id>,
        cx: &mut Context<Self>,
    ) -> bool {
        self.live_send_activity(ActivitySend::Invite { room_id, app_id }, cx)
    }

    /// Sends an invite or a request to join, once the first send of the session was allowed.
    pub fn live_send_activity(&mut self, send: ActivitySend, cx: &mut Context<Self>) -> bool {
        if self.workspace.is_demo() || self.bridge.is_offline() {
            self.tell("Activity invites are unavailable in the demo.", true, cx);
            return false;
        }
        if !self.bridge.first_send_confirmed() {
            let account = self.workspace.user.to_string();
            let place = match &send {
                ActivitySend::Invite { room_id, .. } => self
                    .workspace
                    .room(room_id)
                    .map(|room| room.label().to_string()),
                ActivitySend::Ask { .. } => None,
            };
            let place = place.as_deref().unwrap_or("a direct message");
            let prompt = aaacord_state::pacing::first_send_prompt(&account, place);
            self.confirm_activity(prompt, send, cx);
            return false;
        }
        self.start_wakeup(cx);
        let _ = self.bridge.send(send.into());
        true
    }

    fn confirm_activity(&mut self, prompt: String, send: ActivitySend, cx: &mut Context<Self>) {
        self.live.pending_first_send = Some(PendingFirstSend {
            room: "".into(),
            prompt,
            draft: None,
            activity: Some(send),
        });
        cx.emit(StoreEvent::FirstSendRequired);
    }

    pub fn live_edit_message(
        &mut self,
        room_id: &Id,
        message_id: &Id,
        text: String,
        cx: &mut Context<Self>,
    ) {
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::EditMessage {
            room_id: room_id.clone(),
            message_id: message_id.clone(),
            text,
        });
    }

    pub fn live_delete_message(&mut self, room_id: &Id, message_id: &Id, cx: &mut Context<Self>) {
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::DeleteMessage {
            room_id: room_id.clone(),
            message_id: message_id.clone(),
        });
    }

    pub fn live_set_reaction(
        &mut self,
        room_id: &Id,
        message_id: &Id,
        reaction: Reaction,
        add: bool,
        cx: &mut Context<Self>,
    ) {
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::SetReaction {
            room_id: room_id.clone(),
            message_id: message_id.clone(),
            reaction,
            add,
        });
    }

    pub fn live_set_pin(
        &mut self,
        room_id: &Id,
        message_id: &Id,
        pin: bool,
        cx: &mut Context<Self>,
    ) {
        if !pin && let Some(cache) = self.live.pins.get_mut(room_id) {
            cache.posts.retain(|post| &post.id != message_id);
            cx.emit(StoreEvent::Pins(room_id.clone()));
        }
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::SetPin {
            room_id: room_id.clone(),
            message_id: message_id.clone(),
            pin,
        });
    }

    pub fn live_load_pins(&mut self, room_id: &Id, before: Option<Id>, cx: &mut Context<Self>) {
        if self.bridge.is_offline() || self.workspace.is_demo() {
            return;
        }
        let cache = self.live.pins.entry(room_id.clone()).or_default();
        cache.loading = true;
        cache.error = None;
        cx.emit(StoreEvent::Pins(room_id.clone()));
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::LoadPins {
            channel_id: room_id.clone(),
            before,
        });
    }

    /// Tells the store which rooms are on screen. One that just appeared loads its newest
    /// messages. A failure is not retried until the
    /// room is shown again.
    pub fn show_rooms(&mut self, rooms: Vec<Id>, cx: &mut Context<Self>) {
        if self.workspace.is_demo() || self.controller_state() != ControllerState::Live {
            return;
        }
        let before = std::mem::replace(&mut self.shown, rooms);
        for id in self.shown.clone() {
            if before.contains(&id) {
                continue;
            }
            let Some(room) = self.workspace.room(&id) else {
                continue;
            };
            if matches!(
                room.channel.kind,
                aaacord_types::RoomKind::Forum | aaacord_types::RoomKind::MediaForum
            ) {
                if let Some(guild_id) = room.channel.guild_id.clone() {
                    let _ = self.live_send_cmd(BridgeCmd::LoadActiveThreads { guild_id }, cx);
                }
            } else if !room.loaded && room.channel.access.history {
                self.live_load_history(&id, false, cx);
            }
        }
    }

    /// The newest message of `room` is in front of the reader. Returns whether that made an
    /// unread room read.
    pub fn seen(&mut self, room: &Id, cx: &mut Context<Self>) -> bool {
        if self.is_unread(room) {
            return self.mark_read(std::slice::from_ref(room), false, cx);
        }
        // Read here as it arrived, which the session cannot tell from being looked at.
        if self.settings.report_read.0 && !self.bridge.is_offline() && !self.workspace.is_demo() {
            let _ = self.bridge.send(BridgeCmd::MarkRead {
                channel_id: room.clone(),
                explicit: false,
                persist: self.settings.remember_read,
            });
        }
        false
    }

    /// Marks rooms read here and in the session, which would otherwise count them again.
    pub fn mark_read(&mut self, rooms: &[Id], explicit: bool, cx: &mut Context<Self>) -> bool {
        let live = !self.bridge.is_offline() && !self.workspace.is_demo();
        let persist = self.settings.remember_read;
        let read = self.edit([], cx, |space, layout| {
            let mut any = false;
            for id in rooms {
                any |= space.mark_read(id, layout, explicit, persist).is_some();
            }
            any
        });
        if live {
            for id in rooms {
                let _ = self.bridge.send(BridgeCmd::MarkRead {
                    channel_id: id.clone(),
                    explicit,
                    persist,
                });
            }
        }
        read
    }

    /// Forgets the last message from the session.
    pub fn clear_live_notice(&mut self) {
        self.live.last_notice = None;
    }

    pub fn live_load_history(&mut self, room_id: &Id, older: bool, cx: &mut Context<Self>) {
        if self.bridge.is_offline() || self.workspace.is_demo() {
            return;
        }
        let Some(room) = self.workspace.room_mut(room_id) else {
            return;
        };
        if room.loading || (older && (!room.loaded || room.history_end)) {
            return;
        }
        room.loading = true;
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::LoadHistory {
            room_id: room_id.clone(),
            older,
        });
    }

    /// Asks for the account's favorites and emoji ranks, unless they are here or on
    /// the way, or `tries` requests were already made.
    pub fn live_sync_frecency(&mut self, tries: u8, cx: &mut Context<Self>) {
        if self.bridge.is_offline()
            || self.workspace.is_demo()
            || self.live.favorites_asked
            || self.live.frecency_tries >= tries
        {
            return;
        }
        self.live.favorites_asked = true;
        self.live.frecency_tries = self.live.frecency_tries.saturating_add(1);
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::LoadFrecencySettings);
    }

    fn apply_frecency(&mut self, frecency: FrecencySettings, cx: &mut Context<Self>) {
        if let Some(gifs) = frecency.favorite_gifs {
            let gifs: Vec<_> = gifs
                .into_iter()
                .map(crate::live::models::synced_gif)
                .collect();
            self.live.synced_gifs = gifs;
            cx.emit(StoreEvent::GifsReady);
        }
        let synced = &mut self.live.emoji_frecency;
        if let Some(keys) = frecency.favorite_emojis {
            synced.favorite_emojis = keys;
        }
        if let Some(entries) = frecency.emoji_frecency {
            synced.emoji_frecency = entries;
        }
        if let Some(entries) = frecency.emoji_reaction_frecency {
            synced.reaction_frecency = entries;
        }
    }

    pub fn record_reaction_use(
        &mut self,
        token: &str,
        also_record_emoji_usage: bool,
        cx: &mut Context<Self>,
    ) {
        self.live
            .local_reactions
            .entry(token.to_owned())
            .or_default()
            .push(chrono::Utc::now().timestamp_millis() as u64);
        if also_record_emoji_usage {
            self.configure(cx, |s| {
                crate::composer::record_usage(&mut s.emoji_usage, token)
            });
        }
    }

    pub(crate) fn guild_emoji(
        &self,
        group: Option<&Id>,
        id: &str,
    ) -> Option<&aaacord_types::CustomEmoji> {
        let preferred = group.and_then(|id| self.workspace.group(id));
        preferred
            .into_iter()
            .chain(self.workspace.groups())
            .flat_map(|g| &g.emojis)
            .find(|emoji| emoji.id.as_ref() == id)
    }

    fn synced_emoji(&self, group: Option<&Id>, key: &str) -> Option<EmojiEntry> {
        // Names first: Discord calls 💯 and 🔢 "100" and "1234", which look like ids.
        let token = emoji::resolve_discord_emoji_key(key)
            .or_else(|| self.guild_emoji(group, key).map(emoji::custom_token))?;
        Some(emoji::entry_for(&token))
    }

    fn local_emoji(&self, group: Option<&Id>, token: &str) -> Option<EmojiEntry> {
        if let Some(custom) = emoji::parse_custom(token) {
            // Outside the demo the account can only use what its servers have.
            let known = self
                .guild_emoji(group, &custom.id)
                .or_else(|| self.workspace.is_demo().then_some(&custom))?;
            return Some(emoji::entry_for(&emoji::custom_token(known)));
        }
        (emoji::read_emoji(token, 0) == Some(token.len())).then(|| emoji::entry_for(token))
    }

    /// Favorites, then the reactions used most, then whatever else fills the menu.
    pub fn quick_react_emojis(&self, group: Option<&Id>, limit: usize) -> Vec<EmojiEntry> {
        use std::cmp::Reverse;
        const DEFAULTS: [&str; 10] = ["💯", "👍", "👎", "❤️", "☝️", "👀", "😩", "😆", "✅", "❌"];
        // Discord never offers these as quick reactions.
        const HIDDEN: [&str; 5] = ["🙂", "😦", "😄", "😛", "😉"];
        let now = chrono::Utc::now().timestamp_millis() as u64;
        let synced = &self.live.emoji_frecency;

        let bare = |token: &str| token.replace('\u{fe0f}', "");
        // Server emoji go by their id, so that the servers are only searched for those
        // which make the cut.
        let mut reactions: Vec<_> = synced
            .reaction_frecency
            .iter()
            .map(|item| {
                let identity = emoji::resolve_discord_emoji_key(&item.key)
                    .map_or_else(|| item.key.clone(), |token| bare(&token));
                (identity, Some(item.key.as_str()), None, item.clone())
            })
            .collect();
        for (token, uses) in &self.live.local_reactions {
            let identity = emoji::parse_custom(token)
                .map_or_else(|| bare(token), |custom| custom.id.to_string());
            let at = reactions
                .iter()
                .position(|(known, ..)| *known == identity)
                .unwrap_or_else(|| {
                    reactions.push((identity, None, None, EmojiFrecencyEntry::default()));
                    reactions.len() - 1
                });
            let (_, _, local, item) = &mut reactions[at];
            local.get_or_insert(token.as_str());
            item.total_uses = item.total_uses.saturating_add(uses.len() as u32);
            item.recent_uses.extend(uses);
        }
        let max_total = reactions
            .iter()
            .map(|(.., item)| item.total_uses)
            .max()
            .unwrap_or_default();
        let mut reactions: Vec<_> = reactions
            .into_iter()
            .filter_map(|(_, key, local, item)| {
                Some((item.reaction_frecency(now, max_total)?, key, local))
            })
            .collect();
        reactions.sort_by_key(|&(frecency, ..)| Reverse(frecency));

        let mut general: Vec<_> = synced
            .emoji_frecency
            .iter()
            .filter_map(|item| Some((item.general_frecency(now)?, &item.key)))
            .collect();
        general.sort_by_key(|&(frecency, _)| Reverse(frecency));
        let mut usage: Vec<_> = self
            .settings
            .emoji_usage
            .iter()
            .filter(|&(_, count)| *count > 0)
            .collect();
        usage.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));

        let mut seen: HashSet<String> = HIDDEN.map(str::to_owned).into();
        synced
            .favorite_emojis
            .iter()
            .filter_map(|key| self.synced_emoji(group, key))
            .chain(
                self.settings
                    .emoji_favorites
                    .iter()
                    .filter_map(|token| self.local_emoji(group, token)),
            )
            .chain(reactions.into_iter().filter_map(|(_, key, local)| {
                key.and_then(|key| self.synced_emoji(group, key))
                    .or_else(|| local.and_then(|token| self.local_emoji(group, token)))
            }))
            .chain(
                general
                    .into_iter()
                    .filter_map(|(_, key)| self.synced_emoji(group, key)),
            )
            .chain(
                usage
                    .into_iter()
                    .filter_map(|(token, _)| self.local_emoji(group, token)),
            )
            .chain(DEFAULTS.into_iter().map(emoji::entry_for))
            .filter(|entry| seen.insert(emoji_identity(entry)))
            .take(limit)
            .collect()
    }

    /// Asks for trending GIFs, or for those a search finds.
    pub fn live_load_gifs(&mut self, query: Option<String>, cx: &mut Context<Self>) {
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::LoadGifs { query });
    }

    /// The server whose commands apply in a room; `None` is direct messages.
    fn command_scope(&self, room: &str) -> Option<Option<Id>> {
        let room = self.workspace.room(room)?;
        if room.channel.kind.is_dm() {
            return Some(None);
        }
        let guild = room.channel.guild_id.as_ref().unwrap_or(&room.group_id);
        Some(Some(guild.clone()))
    }

    /// The slash commands for a room. Asks for them if they are missing or old, and emits
    /// [`StoreEvent::CommandsReady`] once they are here.
    pub fn commands(&mut self, room: &str, cx: &mut Context<Self>) -> Option<Arc<[AppCommand]>> {
        let scope = self.command_scope(room)?;
        let state = &mut self.live.commands;
        if let Some((at, commands)) = state.index.get(&scope)
            && at.elapsed() < COMMANDS_FRESH
        {
            return Some(commands.clone());
        }
        if self.workspace.is_demo()
            || self.bridge.is_offline()
            || state.loading.contains(&scope)
            || (state.failed.get(&scope)).is_some_and(|at| at.elapsed() < COMMANDS_RETRY)
        {
            return None;
        }
        state.loading.insert(scope.clone());
        self.start_wakeup(cx);
        let sent = self.bridge.send(BridgeCmd::LoadCommands {
            guild_id: scope.clone(),
        });
        if sent.is_err() {
            self.live.commands.loading.remove(&scope);
        }
        None
    }

    #[cfg(test)]
    pub(crate) fn put_commands(&mut self, room: &str, commands: Vec<AppCommand>) {
        let scope = self.command_scope(room).expect("a room");
        let entry = (Instant::now(), commands.into());
        self.live.commands.index.insert(scope, entry);
    }

    pub fn run_command(&mut self, room: &Id, command: StagedCommand, cx: &mut Context<Self>) {
        let Some(guild_id) = self.command_scope(room) else {
            return;
        };
        if self.workspace.is_demo() || self.bridge.is_offline() {
            self.tell("Commands are unavailable in the demo.", true, cx);
            return;
        }
        let nonce = new_interaction_nonce();
        let title = command.title();
        self.start_wakeup(cx);
        let sent = self.bridge.send(BridgeCmd::RunCommand {
            room: room.clone(),
            guild_id: guild_id.clone(),
            command: Box::new(command),
            nonce: nonce.clone(),
        });
        if sent.is_err() {
            self.tell("Live updates disconnected.", true, cx);
            return;
        }
        let pending = &mut self.live.commands.pending;
        pending.insert(nonce, (room.clone(), guild_id));
        self.tell(format!("Running {title}…"), false, cx);
    }

    /// Asks the app what fits `query` for the next option. The answer carries the nonce.
    pub fn autocomplete_command(
        &mut self,
        room: &Id,
        command: StagedCommand,
        query: String,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let guild_id = self.command_scope(room)?;
        if self.workspace.is_demo() || self.bridge.is_offline() {
            return None;
        }
        let nonce = new_interaction_nonce();
        self.start_wakeup(cx);
        self.bridge
            .send(BridgeCmd::Autocomplete {
                room: room.clone(),
                guild_id,
                command: Box::new(command),
                query,
                nonce: nonce.clone(),
            })
            .ok()?;
        Some(nonce)
    }

    /// Sends a filled-in form. [`StoreEvent::ModalSent`] with the nonce says how it went.
    pub fn submit_modal(
        &mut self,
        modal: CommandModal,
        values: Vec<ModalFieldValue>,
        cx: &mut Context<Self>,
    ) -> Option<String> {
        let nonce = new_interaction_nonce();
        self.start_wakeup(cx);
        self.bridge
            .send(BridgeCmd::SubmitModal {
                modal: Box::new(modal),
                values,
                nonce: nonce.clone(),
            })
            .ok()?;
        self.live.commands.pending_modals.insert(nonce.clone());
        Some(nonce)
    }

    fn interaction(&mut self, update: InteractionUpdate, cx: &mut Context<Self>) {
        let state = &mut self.live.commands;
        match update {
            InteractionUpdate::Create { .. } => {}
            InteractionUpdate::Success { nonce, .. } => {
                if state.pending_modals.remove(&*nonce) {
                    self.tell("Form submitted.", false, cx);
                } else if state.pending.remove(&*nonce).is_some() {
                    self.tell("Command sent.", false, cx);
                }
            }
            InteractionUpdate::Failure { nonce, reason_code } => {
                let what = if state.pending_modals.remove(&*nonce) {
                    "form"
                } else if let Some((_, scope)) = state.pending.remove(&*nonce) {
                    // It may have changed since the commands were loaded.
                    state.index.remove(&scope);
                    "command"
                } else {
                    return;
                };
                let code = reason_code.map(|code| format!(" (code {code})"));
                let text = format!("Discord declined the {what}.{}", code.unwrap_or_default());
                self.tell(text, true, cx);
            }
            InteractionUpdate::ModalCreate { nonce, modal } => {
                let asked = state.pending.get(&*nonce).map(|(room, _)| room.clone());
                let mut form = crate::live::models::command_modal(&modal);
                let Some(room) = asked
                    .or_else(|| (!modal.channel_id.is_empty()).then(|| modal.channel_id.clone()))
                else {
                    return;
                };
                if form.channel_id.is_empty() {
                    form.channel_id = room.to_string();
                }
                state.modal = Some(form);
                cx.emit(StoreEvent::CommandModal(room));
            }
            InteractionUpdate::AutocompleteResponse { nonce, choices } => {
                let choices = crate::live::models::command_choices(choices);
                state.choices = Some((nonce.to_string(), choices));
                cx.emit(StoreEvent::CommandChoices);
            }
        }
    }

    /// Drops one alert, or a whole list of them, here and in the session, which would send
    /// the old ones again with the next new one.
    pub fn forget_alerts(
        &mut self,
        list: AlertList,
        message: Option<(Id, Id)>,
        cx: &mut Context<Self>,
    ) {
        let kept = |channel: &Id, id: &Id| {
            message
                .as_ref()
                .is_some_and(|(room, message)| channel != room || id != message)
        };
        match list {
            AlertList::Personal | AlertList::Broad => self
                .live
                .notifications
                .retain(|n| AlertList::of(n.ping) != list || kept(&n.channel_id, &n.message_id)),
            AlertList::Activity => self
                .live
                .activity
                .retain(|hit| kept(&hit.channel_id, &hit.message_id)),
        }
        let _ = self.live_send_cmd(BridgeCmd::ForgetAlerts { list, message }, cx);
        cx.emit(StoreEvent::Social);
    }

    fn server_answer(&mut self, answer: ServerAnswer, cx: &mut Context<Self>) {
        self.live.server_answers.push(answer);
        cx.emit(StoreEvent::ServerAnswer);
    }

    fn tell(&mut self, text: impl Into<String>, is_error: bool, cx: &mut Context<Self>) {
        self.live.last_notice = Some((text.into(), is_error));
        cx.emit(StoreEvent::LiveStatus);
    }

    /// Shows a message, wherever it is: brings it into view if it is loaded, otherwise
    /// loads the history around it first.
    pub fn reveal(&mut self, room_id: &Id, message: &Id, cx: &mut Context<Self>) {
        self.live.jump = None;
        let live = !self.workspace.is_demo() && self.controller_state() == ControllerState::Live;
        let Some(room) = self.workspace.room(room_id) else {
            self.tell("This account can’t access that channel.", true, cx);
            return;
        };
        if room.message(message).is_none() {
            if self.workspace.is_demo() {
                self.tell("That message is missing from this demo.", true, cx);
                return;
            }
            if !live {
                self.tell("Connect to load that message.", true, cx);
                return;
            }
            let busy = room.loading;
            self.live.jump = Some((room_id.clone(), message.clone()));
            self.tell("Loading surrounding messages…", false, cx);
            if !busy {
                self.load_around(room_id, message, cx);
            }
        }
        // Opens the room even while the message is on its way.
        cx.emit(StoreEvent::Reveal {
            room: room_id.clone(),
            message: message.clone(),
        });
    }

    fn load_around(&mut self, room_id: &Id, message: &Id, cx: &mut Context<Self>) {
        if let Some(room) = self.workspace.room_mut(room_id) {
            // Also keeps opening the room from loading its newest messages instead.
            room.loading = true;
        }
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::LoadAround {
            room_id: room_id.clone(),
            message_id: message.clone(),
        });
    }

    /// Carries on with a jump that waited for other history of its room.
    fn continue_jump(&mut self, room_id: &Id, cx: &mut Context<Self>) {
        let Some((room, message)) = self.live.jump.clone().filter(|(room, _)| room == room_id)
        else {
            return;
        };
        match self.workspace.room(&room) {
            Some(found) if found.message(&message).is_some() => {
                self.live.jump = None;
                self.live.last_notice = None;
                cx.emit(StoreEvent::LiveStatus);
                cx.emit(StoreEvent::Reveal { room, message });
            }
            Some(_) => self.load_around(&room, &message, cx),
            None => self.live.jump = None,
        }
    }

    pub fn live_set_presence(&mut self, status: UserStatus, cx: &mut Context<Self>) {
        self.configure(cx, |s| s.presence = status);
        if !self.bridge.is_offline() {
            self.start_wakeup(cx);
            let _ = self.bridge.send(BridgeCmd::SetPresence(status));
        }
    }

    /// Sends an effective status (e.g. auto-away `Idle`) without overwriting `settings.presence`.
    pub fn live_set_effective_presence(&mut self, status: UserStatus, cx: &mut Context<Self>) {
        if !self.bridge.is_offline() {
            self.start_wakeup(cx);
            let _ = self.bridge.send(BridgeCmd::SetEffectivePresence(status));
        }
    }

    pub fn live_set_custom_status(&mut self, emoji: String, text: String, cx: &mut Context<Self>) {
        self.live.custom_emoji = emoji;
        self.live.custom_text = text;
        cx.emit(StoreEvent::Social);
    }

    pub fn live_report_typing(&mut self, room_id: &Id, focused: bool, cx: &mut Context<Self>) {
        if self.bridge.is_offline() || self.workspace.is_demo() || !self.settings.report_typing {
            return;
        }
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::ReportTyping {
            room_id: room_id.clone(),
            focused,
        });
    }

    pub fn live_roster_show(
        &mut self,
        guild_id: Id,
        room_id: Id,
        is_thread: bool,
        first_row: usize,
        last_row: usize,
        cx: &mut Context<Self>,
    ) {
        if self.bridge.is_offline() || self.workspace.is_demo() {
            return;
        }
        self.start_wakeup(cx);
        let _ = self.bridge.send(BridgeCmd::RosterShow {
            guild_id,
            room_id,
            is_thread,
            list_id: None,
            first_row,
            last_row,
        });
    }

    pub fn live_send_cmd(
        &mut self,
        cmd: BridgeCmd,
        cx: &mut Context<Self>,
    ) -> Result<(), TransportGuardError> {
        self.start_wakeup(cx);
        self.bridge.send(cmd)
    }

    fn apply_room_delta(
        &mut self,
        mut delta: RoomDelta,
        cx: &mut Context<Self>,
    ) -> Option<MessageChange> {
        let room_id = delta.id.clone();
        let account_id = self.workspace.id().to_string();
        hydrate_message_history(
            &self.settings,
            &self.live.message_log_entries,
            &account_id,
            &room_id,
            &mut delta.messages,
        );
        let existed = self.workspace.room(&room_id).is_some();
        if !existed {
            self.workspace
                .add_channel(&delta.group_id, delta.channel.clone());
        }
        let (changed, log_changes, change_kind) = {
            let room = self.workspace.room_mut(&room_id)?;
            let prev_len = room.messages.len();
            let prev_first = room.messages.first().map(|p| p.id.clone());
            let prev_last = room.messages.last().map(|p| p.id.clone());
            room.channel = delta.channel;
            room.group_name = delta.group_name;
            room.unread = delta.unread;
            room.loaded = delta.loaded;
            room.loading = delta.loading;
            room.at_latest = delta.at_latest;
            room.history_end = delta.history_end;
            room.listeners = delta.listeners;
            room.has_call = delta.has_call;
            let next_len = delta.messages.len();
            let next_first = delta.messages.first().map(|p| p.id.clone());
            let next_last = delta.messages.last().map(|p| p.id.clone());
            let changed = room.messages != delta.messages;
            if changed {
                let log_changes = if self.settings.message_log && prev_len > 0 {
                    let label = room.label().to_string();
                    let mut found = Vec::new();
                    for old in &room.messages {
                        if old.deleted {
                            continue;
                        }
                        if let Some(new) = delta.messages.iter().find(|p| p.id == old.id) {
                            if new.deleted {
                                found.push((label.clone(), old.clone(), None));
                            } else if new.text != old.text {
                                found.push((
                                    label.clone(),
                                    old.clone(),
                                    Some(new.text.to_string()),
                                ));
                            }
                        } else if next_len == prev_len.saturating_sub(1)
                            || (prev_first == next_first && prev_last == next_last)
                        {
                            found.push((label.clone(), old.clone(), None));
                        }
                    }
                    found
                } else {
                    Vec::new()
                };
                room.messages = delta.messages;
                let kind = if next_len == prev_len + 1 && prev_first == next_first {
                    next_last
                        .map(MessageChange::Added)
                        .unwrap_or(MessageChange::Reset)
                } else if next_len > prev_len && prev_first != next_first && prev_last == next_last
                {
                    MessageChange::Prepended
                } else {
                    MessageChange::Reset
                };
                (true, log_changes, Some(kind))
            } else {
                (false, Vec::new(), None)
            }
        };
        if changed {
            for (label, old, after) in log_changes {
                self.record_message_change_in_room(
                    Some(&room_id),
                    &label,
                    &old,
                    after.as_deref(),
                    old.bot,
                    cx,
                );
            }
            return change_kind;
        }
        None
    }

    fn apply_bridge_event(&mut self, event: BridgeEvent, cx: &mut Context<Self>) {
        match event {
            BridgeEvent::Typing(rooms) => self.show_typing(rooms, cx),
            BridgeEvent::StateChanged(state) => {
                self.bridge.set_state(state);
                cx.emit(StoreEvent::Accounts);
                cx.emit(StoreEvent::LiveStatus);
            }
            BridgeEvent::Ready {
                self_id,
                self_user_name,
                self_user,
                custom_status,
                groups,
                rooms,
                relationships,
                friends,
                presences,
                users,
                accounts,
            } => {
                self.bridge.set_state(ControllerState::Live);
                let account_id = self_id.to_string();
                self.load_persisted_message_log(&account_id);
                self.settings.active_profile_id = Some(account_id.clone());
                self.settings.last_account_id = account_id.clone();
                self.live.self_user = self_user;
                let custom = custom_status.unwrap_or_default();
                self.live.custom_emoji = custom.emoji;
                self.live.custom_text = custom.text;
                let mut workspace = Workspace::new(self_id.clone(), self_user_name);
                for group in groups {
                    workspace.put_group(group);
                }
                for mut delta in rooms {
                    hydrate_message_history(
                        &self.settings,
                        &self.live.message_log_entries,
                        &account_id,
                        &delta.id,
                        &mut delta.messages,
                    );
                    workspace.add_channel(&delta.group_id, delta.channel);
                    if let Some(room) = workspace.room_mut(&delta.id) {
                        room.group_name = delta.group_name;
                        room.unread = delta.unread;
                        room.loaded = delta.loaded;
                        room.loading = delta.loading;
                        room.at_latest = delta.at_latest;
                        room.history_end = delta.history_end;
                        room.messages = delta.messages;
                        room.listeners = delta.listeners;
                        room.has_call = delta.has_call;
                    }
                }
                let known = (self.workspace.id() == &self_id).then_some(&self.workspace);
                let new: Vec<Id> = workspace
                    .groups()
                    .iter()
                    .filter(|g| known.is_none_or(|old| old.group(&g.id).is_none()))
                    .map(|g| g.id.clone())
                    .collect();
                if known.is_none() {
                    self.live.profiles.clear();
                    self.live.synced_gifs.clear();
                    self.live.emoji_frecency = SyncedEmojiFrecency::default();
                    self.live.local_reactions.clear();
                    self.live.favorites_asked = false;
                    self.live.frecency_tries = 0;
                    self.live.commands = CommandState::default();
                }
                fold_new_servers(new, self.settings.profile_mut(&self_id));
                // Restore saved tabs or open the first channel so the UI has something visible.
                let restore = self.settings.restore;
                let layout = self.settings.profile_mut(&self_id);
                sort_new_dms(&workspace, layout);
                workspace.restore(restore, layout);
                if workspace.current_id().is_none() {
                    let first_id = workspace
                        .rooms()
                        .find(|r| !r.is_page())
                        .map(|r| r.channel.id.clone());
                    if let Some(first_id) = first_id {
                        workspace.open(&first_id, layout);
                    }
                }
                self.workspace = workspace;
                self.sync_tabs();
                if !self.bridge.is_offline() {
                    let layout = Box::new(self.layout().clone());
                    let _ = self.bridge.send(BridgeCmd::SyncLayout(layout));
                }
                self.live.mentions_asked = false;
                self.live.relationships = relationships;
                self.live.friends = friends;
                self.live.presences = presences;
                self.live.users = users;
                if !accounts.is_empty() {
                    self.live.accounts = accounts;
                }
                self.live.rejected_reason = None;
                self.live.last_notice = None;
                self.shown.clear();
                self.live.pins.clear();
                cx.emit(StoreEvent::MessageLog);
                cx.emit(StoreEvent::Sidebar);
                cx.emit(StoreEvent::Tabs);
                cx.emit(StoreEvent::Social);
                cx.emit(StoreEvent::Accounts);
                cx.emit(StoreEvent::LiveStatus);
                self.save_soon(cx);
            }
            BridgeEvent::Updates {
                state,
                updates,
                groups,
                removed_groups,
                rooms,
                removed_rooms,
                relationships,
                friends,
                notifications,
                activity,
                typing,
                member_rows,
                presence_updates,
            } => {
                self.bridge.set_state(state);
                let mut sidebar_changed = false;
                let mut tabs_changed = false;
                let mut social_changed = false;
                let mut members_changed = Vec::new();
                let mut msg_events = Vec::new();

                for id in removed_groups {
                    self.workspace.remove_group(&id);
                    sidebar_changed = true;
                    tabs_changed = true;
                }
                for group in groups {
                    let id = group.id.clone();
                    if self.workspace.group(&id).is_none() {
                        let account = self.workspace.id().clone();
                        fold_new_servers([id.clone()], self.settings.profile_mut(&account));
                    }
                    self.workspace.put_group(group);
                    sidebar_changed = true;
                    members_changed.push(id);
                }
                for id in removed_rooms {
                    self.workspace.remove_room(&id);
                    sidebar_changed = true;
                    tabs_changed = true;
                }
                for delta in rooms {
                    let id = delta.id.clone();
                    if let Some(change) = self.apply_room_delta(delta, cx) {
                        msg_events.push(StoreEvent::Messages { room: id, change });
                    }
                    sidebar_changed = true;
                }
                let mut fresh_dms: Vec<Id> = Vec::new();
                for update in updates {
                    match update {
                        SessionUpdate::FrecencySettings(settings) => {
                            self.apply_frecency(settings, cx)
                        }
                        SessionUpdate::DirectPromoted(ids) => {
                            fresh_dms.splice(0..0, ids);
                        }
                        SessionUpdate::MembersUpdated(g)
                        | SessionUpdate::MemberRemoved { guild: g, .. } => {
                            members_changed.push(g);
                        }
                        SessionUpdate::ChannelsUpdated { .. }
                        | SessionUpdate::DirectRoomsUpdated
                        | SessionUpdate::ReadStatesUpdated => {
                            sidebar_changed = true;
                        }
                        SessionUpdate::CustomStatus(status) => {
                            self.live.custom_emoji = status.emoji;
                            self.live.custom_text = status.text;
                            social_changed = true;
                        }
                        SessionUpdate::Interaction(update) => self.interaction(update, cx),
                        SessionUpdate::FriendsUpdated => social_changed = true,
                        SessionUpdate::NotificationsUpdated => social_changed = true,
                        SessionUpdate::Alert {
                            channel,
                            post,
                            ping,
                        } => msg_events.push(StoreEvent::Alert {
                            room: channel,
                            post,
                            ping,
                        }),
                        _ => {}
                    }
                }
                if !fresh_dms.is_empty() {
                    let account = self.workspace.id().clone();
                    let layout = self.settings.profile_mut(&account);
                    if promote_dms(&self.workspace, layout, &fresh_dms) {
                        sidebar_changed = true;
                        self.save_soon(cx);
                    }
                }
                if let Some(list) = relationships {
                    self.live.relationships = list;
                    social_changed = true;
                }
                if let Some(list) = friends {
                    self.live.friends = list;
                    social_changed = true;
                }
                if let Some(list) = notifications {
                    self.live.notifications = list;
                    social_changed = true;
                }
                if let Some(list) = activity {
                    self.live.activity = list;
                    social_changed = true;
                }
                if !presence_updates.is_empty() {
                    for (id, p) in presence_updates {
                        self.live.presences.insert(id, p);
                    }
                    social_changed = true;
                }
                self.show_typing(typing, cx);
                if let Some((guild_id, rows)) = member_rows {
                    self.live.member_rows.insert(guild_id.clone(), rows);
                    members_changed.push(guild_id);
                }

                if sidebar_changed {
                    cx.emit(StoreEvent::Sidebar);
                }
                if tabs_changed {
                    cx.emit(StoreEvent::Tabs);
                }
                for ev in msg_events {
                    cx.emit(ev);
                }
                for g in members_changed {
                    cx.emit(StoreEvent::Members(g));
                }
                if social_changed {
                    cx.emit(StoreEvent::Social);
                }
            }
            BridgeEvent::HistoryLoaded {
                room,
                older,
                loaded: _,
                end_reached: _,
            } => {
                let id = room.id.clone();
                let read = room.loaded;
                let change = self.apply_room_delta(*room, cx).unwrap_or(if older {
                    MessageChange::Prepended
                } else {
                    MessageChange::Reset
                });
                cx.emit(StoreEvent::Messages {
                    room: id.clone(),
                    change,
                });
                self.continue_jump(&id, cx);
                // Only now, so that the request never holds up the first messages.
                if read {
                    self.live_sync_frecency(1, cx);
                }
            }
            BridgeEvent::AroundLoaded {
                room,
                message_id,
                error,
            } => {
                let id = room.id.clone();
                self.apply_room_delta(*room, cx);
                let wanted = self.live.jump.as_ref() == Some(&(id.clone(), message_id));
                if let Some(error) = error {
                    if wanted {
                        self.live.jump = None;
                        self.tell(error, true, cx);
                    }
                    // Nothing was loaded for a room opened by the jump.
                    if self.shown.contains(&id)
                        && self.workspace.room(&id).is_some_and(|room| !room.loaded)
                    {
                        self.live_load_history(&id, false, cx);
                    }
                } else {
                    cx.emit(StoreEvent::Messages {
                        room: id.clone(),
                        change: MessageChange::Reset,
                    });
                }
                self.continue_jump(&id, cx);
            }
            BridgeEvent::SendResult {
                room_id,
                outcome,
                draft,
                restored_draft,
            } => {
                let draft = draft.map(|b| *b);
                if let Some(delta) = restored_draft {
                    let change = self.apply_room_delta(*delta, cx);
                    if let Some(change) = change {
                        cx.emit(StoreEvent::Messages {
                            room: room_id.clone(),
                            change,
                        });
                    }
                }
                match outcome {
                    SendOutcome::Sent(_) => {
                        // Sent while reading an older part: show it at the end.
                        if self.workspace.room(&room_id).is_some_and(|r| !r.at_latest) {
                            self.live_load_history(&room_id, false, cx);
                        }
                        cx.emit(StoreEvent::Composer(room_id));
                    }
                    SendOutcome::NeedsFirstConfirmation { prompt } => {
                        let pending_draft = draft.unwrap_or_else(|| QueuedSend {
                            text: String::new(),
                            reply: None,
                            uploads: Vec::new(),
                            sticker: None,
                            silent: false,
                            nonce: None,
                        });
                        if let Some(room) = self.workspace.room_mut(&room_id) {
                            room.restore_draft(pending_draft.clone());
                        }
                        self.live.pending_first_send = Some(PendingFirstSend {
                            room: room_id.clone(),
                            prompt,
                            draft: Some(pending_draft),
                            activity: None,
                        });
                        cx.emit(StoreEvent::Composer(room_id));
                        cx.emit(StoreEvent::FirstSendRequired);
                    }
                    SendOutcome::WaitBeforeRetry { reason } => {
                        if let Some(d) = draft
                            && let Some(room) = self.workspace.room_mut(&room_id)
                        {
                            room.restore_draft(d);
                        }
                        self.live.last_notice = Some((reason.to_owned(), true));
                        cx.emit(StoreEvent::Composer(room_id));
                        cx.emit(StoreEvent::LiveStatus);
                    }
                    SendOutcome::Declined { message, .. } => {
                        if let Some(d) = draft
                            && let Some(room) = self.workspace.room_mut(&room_id)
                        {
                            room.restore_draft(d);
                        }
                        self.live.last_notice = Some((message, true));
                        cx.emit(StoreEvent::Composer(room_id));
                        cx.emit(StoreEvent::LiveStatus);
                    }
                    SendOutcome::Uncertain { reason, nonce, .. } => {
                        if let Some(d) = draft
                            && let Some(room) = self.workspace.room_mut(&room_id)
                        {
                            room.restore_draft(d);
                        }
                        if let Some(room) = self.workspace.room_mut(&room_id) {
                            room.send_nonce = Some(nonce);
                        }
                        self.live.last_notice = Some((reason, true));
                        cx.emit(StoreEvent::Composer(room_id));
                        cx.emit(StoreEvent::LiveStatus);
                    }
                    SendOutcome::SessionRejected {
                        rejection, message, ..
                    } => {
                        if let Some(d) = draft
                            && let Some(room) = self.workspace.room_mut(&room_id)
                        {
                            room.restore_draft(d);
                        }
                        self.bridge.set_state(ControllerState::Rejected(rejection));
                        self.live.rejected_reason = Some(message);
                        self.unlink_calls(cx);
                        self.live.last_notice = Some((message.to_owned(), true));
                        cx.emit(StoreEvent::Accounts);
                        cx.emit(StoreEvent::LiveStatus);
                    }
                    SendOutcome::RateLimited { retry_after, .. } => {
                        if let Some(d) = draft
                            && let Some(room) = self.workspace.room_mut(&room_id)
                        {
                            room.restore_draft(d);
                        }
                        self.live.last_notice = Some((
                            format!(
                                "Too many requests. Retry in {}s.",
                                retry_after.as_secs().max(1)
                            ),
                            true,
                        ));
                        cx.emit(StoreEvent::Composer(room_id));
                        cx.emit(StoreEvent::LiveStatus);
                    }
                    SendOutcome::Invalid { message, .. } => {
                        if let Some(d) = draft
                            && let Some(room) = self.workspace.room_mut(&room_id)
                        {
                            room.restore_draft(d);
                        }
                        self.live.last_notice = Some((message.to_owned(), true));
                        cx.emit(StoreEvent::Composer(room_id));
                        cx.emit(StoreEvent::LiveStatus);
                    }
                    SendOutcome::Canceled { .. } => {
                        if let Some(d) = draft
                            && let Some(room) = self.workspace.room_mut(&room_id)
                        {
                            room.restore_draft(d);
                        }
                        cx.emit(StoreEvent::Composer(room_id));
                    }
                    SendOutcome::Offline => {
                        self.live.last_notice = Some(("You’re offline.".to_owned(), true));
                        cx.emit(StoreEvent::LiveStatus);
                    }
                }
            }
            BridgeEvent::Notice { text, is_error } => {
                self.live.last_notice = Some((text, is_error));
                cx.emit(StoreEvent::LiveStatus);
            }
            BridgeEvent::Rejected { rejection, reason } => {
                self.bridge.set_state(ControllerState::Rejected(rejection));
                self.live.rejected_reason = Some(reason);
                self.unlink_calls(cx);
                self.live.last_notice = Some((reason.to_owned(), true));
                cx.emit(StoreEvent::Accounts);
                cx.emit(StoreEvent::LiveStatus);
            }
            BridgeEvent::OfflineRefused { operation } => {
                self.live.last_notice = Some((format!("Unavailable offline ({operation})."), true));
                cx.emit(StoreEvent::LiveStatus);
            }
            BridgeEvent::EmailAuthResult {
                signed_in,
                mfa,
                error,
                captcha,
            } => {
                self.live.auth.signed_in_token = signed_in;
                self.live.auth.mfa = mfa;
                self.live.auth.email_error = error;
                self.live.auth.email_captcha = captcha;
                cx.emit(StoreEvent::AuthUpdated);
            }
            BridgeEvent::SmsSent { phone, error } => {
                self.live.auth.sms_phone = phone;
                self.live.auth.sms_error = error;
                cx.emit(StoreEvent::AuthUpdated);
            }
            BridgeEvent::QrUpdate(update) => {
                self.live.auth.qr_update = Some(update);
                cx.emit(StoreEvent::AuthUpdated);
            }
            BridgeEvent::QrFinished {
                token,
                stage,
                error,
            } => {
                self.live.auth.qr_finished = Some((token, stage, error));
                cx.emit(StoreEvent::AuthUpdated);
            }
            BridgeEvent::AccountsChanged { slots, notice } => {
                self.live.accounts = slots;
                self.live.accounts_notice = notice;
                cx.emit(StoreEvent::Accounts);
            }
            BridgeEvent::AccountsLoaded { slots, error } => {
                self.live.accounts = slots;
                self.live.accounts_notice = error.clone();
                if let Some(error) = error {
                    self.live.last_notice = Some((error, true));
                    cx.emit(StoreEvent::LiveStatus);
                }
                cx.emit(StoreEvent::AccountsLoaded);
            }
            BridgeEvent::SearchResults { guild_id: _, hits } => {
                self.live.search_hits = hits;
                cx.emit(StoreEvent::SearchReady);
            }
            BridgeEvent::InvitePreview(result) => {
                self.server_answer(ServerAnswer::Preview(result), cx);
            }
            BridgeEvent::InviteCreated { channel_id, result } => {
                self.server_answer(ServerAnswer::Invite { channel_id, result }, cx);
            }
            BridgeEvent::InviteRevoked { code, result } => {
                self.server_answer(ServerAnswer::Revoked { code, result }, cx);
            }
            BridgeEvent::ServerJoined(result) => {
                self.server_answer(ServerAnswer::Joined(result), cx);
            }
            BridgeEvent::NicknameSet {
                guild_id,
                nick,
                result,
            } => {
                if result.is_ok() {
                    // The member of the server has the new name; this copy would outlive it.
                    let me = self.workspace.id().clone();
                    if let Some(profile) = self.live.profiles.get_mut(&me) {
                        profile.guild_nick = Default::default();
                    }
                }
                self.server_answer(
                    ServerAnswer::Nickname {
                        guild_id,
                        nick,
                        result,
                    },
                    cx,
                );
            }
            BridgeEvent::ProfileLoaded(profile) => {
                let user_id = profile.user.id.clone();
                if user_id == *self.workspace.id() {
                    self.live.self_user = Some(profile.user.clone());
                    cx.emit(StoreEvent::Accounts);
                }
                self.live.profiles.insert(user_id.clone(), *profile);
                cx.emit(StoreEvent::ProfileReady(user_id));
            }
            BridgeEvent::FriendsRefreshed(list) => {
                self.live.relationships = list;
                cx.emit(StoreEvent::Social);
            }
            BridgeEvent::MentionsRefreshed(list) => {
                self.live.notifications = list;
                cx.emit(StoreEvent::Social);
            }
            BridgeEvent::CommandsLoaded { guild_id, commands } => {
                let state = &mut self.live.commands;
                state.loading.remove(&guild_id);
                match commands {
                    Some(commands) => {
                        state.failed.remove(&guild_id);
                        state.index.insert(guild_id, (Instant::now(), commands));
                        cx.emit(StoreEvent::CommandsReady);
                    }
                    None => {
                        state.failed.insert(guild_id, Instant::now());
                        self.tell("Couldn’t load commands.", true, cx);
                    }
                }
            }
            BridgeEvent::CommandFailed { nonce, error } => {
                if self.live.commands.pending.remove(&nonce).is_some() {
                    self.tell(error, true, cx);
                }
            }
            BridgeEvent::ModalSent { nonce, error } => {
                if error.is_some() {
                    self.live.commands.pending_modals.remove(&nonce);
                }
                cx.emit(StoreEvent::ModalSent { nonce, error });
            }
            BridgeEvent::FrecencyLoaded(settings) => {
                self.live.favorites_asked = settings.is_some();
                if let Some(frecency) = settings {
                    self.apply_frecency(frecency, cx);
                    // Not on later updates, which would bring back what was removed here.
                    let mut settings = self.settings.clone();
                    let gifs = &self.live.synced_gifs;
                    if crate::live::models::merge_gif_favorites(&mut settings, gifs) {
                        self.configure(cx, |s| s.gifs = settings.gifs);
                    }
                }
            }
            BridgeEvent::GifsLoaded { query, result } => {
                if let (None, Ok(items)) = (&query, &result) {
                    self.live.gifs = items.clone();
                }
                self.live.gif_answer = Some((query, result));
                cx.emit(StoreEvent::GifsReady);
            }
            BridgeEvent::ThreadsLoaded { guild_id, threads } => {
                self.live.threads.insert(guild_id.clone(), threads);
                cx.emit(StoreEvent::ThreadsReady(guild_id));
            }
            BridgeEvent::PinsLoaded {
                channel_id,
                appended,
                posts,
                next_before,
                error,
            } => {
                let cache = self.live.pins.entry(channel_id.clone()).or_default();
                cache.loading = false;
                if let Some(err) = error {
                    cache.error = Some(err);
                } else {
                    cache.error = None;
                    if appended {
                        for post in posts {
                            if !cache.posts.iter().any(|existing| existing.id == post.id) {
                                cache.posts.push(post);
                            }
                        }
                    } else {
                        cache.posts = posts;
                    }
                    cache.before = next_before;
                }
                cx.emit(StoreEvent::Pins(channel_id));
            }
            BridgeEvent::PresenceStatus { status, deferred } => {
                let text = if deferred {
                    format!("Status queued ({status:?}, 15s cooldown).")
                } else {
                    format!("Status set to {status:?}.")
                };
                self.live.last_notice = Some((text, false));
                cx.emit(StoreEvent::LiveStatus);
                cx.emit(StoreEvent::Social);
            }
            BridgeEvent::OwnActivities(activities) => {
                self.live.own_activities = activities;
                cx.emit(StoreEvent::Social);
            }
            BridgeEvent::Listening(user) => {
                self.live.listening = user;
                cx.emit(StoreEvent::Social);
            }
            BridgeEvent::ConfirmActivity { prompt, send } => {
                self.confirm_activity(prompt, send, cx)
            }
            BridgeEvent::LaunchGame(id) => {
                if let Some(address) = crate::live::launch_address(&id) {
                    cx.open_url(&address);
                }
            }
            BridgeEvent::OpenUrl(url) => {
                if let Some(valid) = aaacord_content::links::web_link(&url) {
                    cx.emit(StoreEvent::OpenUrl(valid.into()));
                }
            }
            BridgeEvent::DmCreated(id) => {
                self.edit(
                    [StoreEvent::Tabs, StoreEvent::Sidebar],
                    cx,
                    |space, layout| {
                        space.open(&id, layout);
                    },
                );
            }
            BridgeEvent::CallsReady { self_id, link } => self.link_calls(self_id, link, cx),
            BridgeEvent::CallsStopped { epoch } => {
                if self.call_epoch() == Some(epoch) {
                    self.unlink_calls(cx);
                }
            }
            BridgeEvent::CallUpdates(feed) => self.apply_call_updates(&feed, cx),
        }
    }

    fn snapshot(&mut self) -> Option<(Settings, PathBuf)> {
        let path = self.path.clone()?;
        let id = self.workspace.id().clone();
        let restore = self.settings.restore;
        self.workspace
            .remember(restore, self.settings.profile_mut(&id));
        Some((self.settings.clone(), path))
    }

    /// Writes settings off the UI thread once changes pause.
    fn save_soon(&mut self, cx: &mut Context<Self>) {
        if self.path.is_none() {
            return;
        }
        self.saving = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(SAVE_DELAY).await;
            let Ok(Some((mut settings, path))) = this.update(cx, |this, _| this.snapshot()) else {
                return;
            };
            cx.background_executor()
                .spawn(async move {
                    // A failed save is retried by the next change and at exit.
                    let _ = settings.save(&path);
                })
                .await;
        }));
    }

    /// Writes settings before the process ends.
    pub fn save_now(&mut self) -> std::io::Result<()> {
        self.saving = None;
        if let Some(path) = self.path.clone() {
            let log_path = message_log_store::log_path_beside(&path);
            let retention = self.settings.message_log_retention;
            if self.settings.message_log && retention.persists() {
                let now = chrono::Utc::now().timestamp();
                message_log_store::prune(&mut self.live.message_log_entries, retention, now);
                self.rebuild_message_log();
                let account_id = self.workspace.id().to_string();
                let _ = message_log_store::save_for_account(
                    &log_path,
                    &account_id,
                    &self.live.message_log_entries,
                    retention,
                    now,
                );
            } else {
                let _ = message_log_store::delete_file(&log_path);
            }
        }
        match self.snapshot() {
            Some((mut settings, path)) => settings.save(&path),
            None => Ok(()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, TestAppContext};
    use std::{cell::RefCell, rc::Rc};

    #[gpui::test]
    fn edits_report_events_and_never_need_a_file(cx: &mut TestAppContext) {
        let store = cx.new(|_| Store::demo(Settings::default(), None));
        let seen = Rc::new(RefCell::new(Vec::new()));
        let log = seen.clone();
        cx.update(|cx| {
            cx.subscribe(&store, move |_, event: &StoreEvent, _| {
                log.borrow_mut().push(event.clone())
            })
            .detach();
        });
        store.update(cx, |store, cx| {
            assert!(store.workspace().current_id().is_some());
            assert!(store.edit([StoreEvent::Tabs], cx, |space, layout| {
                space.open("studio/general", layout)
            }));
            store.configure(cx, |settings| settings.light = true);
        });
        cx.run_until_parked();
        assert_eq!(*seen.borrow(), [StoreEvent::Tabs, StoreEvent::Settings]);
        store.update(cx, |store, _| {
            assert_eq!(
                store.workspace().current_id().map(|id| &**id),
                Some("studio/general")
            );
            assert!(store.save_now().is_ok());
        });
    }
}
