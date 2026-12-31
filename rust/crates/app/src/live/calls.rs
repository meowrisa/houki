//! The bridge's side of the call engine: one engine per live account, what is forwarded to
//! it, and what comes back to the UI.
//!
//! The [`SessionController`] owns the engine, hands it every gateway event and shuts it
//! down before the session ends. The UI's sink reaches it directly, so a command is bound to
//! one account's engine and does nothing once that engine has stopped.

use super::BridgeEvent;
use aaacord_net::identity::Identity;
use aaacord_net::rest::Session;
use aaacord_session::calls::contract::{CallCmd, CallUpdate};
use aaacord_session::calls::{CallDeps, CallEngine, CallHandle, CallSettings};
use aaacord_session::{
    ControllerState, SessionController, SessionUpdate, TransportGuard, TransportMode,
};
use aaacord_state::{Layout, Settings, Workspace};
use aaacord_types::{Access, Id};
use std::collections::{HashMap, VecDeque};
use std::mem::{Discriminant, discriminant};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, Weak};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

/// Builds what one account's call engine reaches the outside world through. Building must
/// open nothing.
pub type CallDepsFactory =
    Arc<dyn Fn(Arc<TransportGuard>, Arc<Identity>, Arc<Session>) -> CallDeps + Send + Sync>;

/// Real devices and sockets, and only for a live guard: injected transports are for tests,
/// which bring their own factory or get no engine.
pub(super) fn default_deps(guard: &TransportGuard) -> Option<CallDepsFactory> {
    if !matches!(guard.mode(), TransportMode::Live) {
        return None;
    }
    production()
}

#[cfg(any(windows, target_os = "linux"))]
fn production() -> Option<CallDepsFactory> {
    Some(Arc::new(|guard, identity, session| {
        let signal = Arc::new(aaacord_session::calls::SessionSignal(session));
        CallDeps::production(guard, identity, signal)
    }))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn production() -> Option<CallDepsFactory> {
    None
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The engine the idle guard asks, set by the actor.
pub(super) type ActiveEngine = Arc<Mutex<Weak<CallHandle>>>;

pub(super) fn has_active_timer(engine: &ActiveEngine) -> bool {
    lock(engine)
        .upgrade()
        .is_some_and(|handle| handle.has_active_timer())
}

/// Engine updates the UI has not taken yet. Pictures and levels keep only the newest one;
/// everything else is kept, in order.
#[derive(Default)]
pub struct CallFeed {
    epoch: u64,
    queue: Mutex<Queue>,
}

#[derive(Default)]
struct Queue {
    updates: VecDeque<CallUpdate>,
    /// A wake for these is already in the bridge channel.
    waking: bool,
}

/// Which updates make an older one of the same kind, and for pictures of the same stream,
/// worthless.
fn replaceable(update: &CallUpdate) -> Option<(Discriminant<CallUpdate>, Option<&Id>)> {
    let owner = match update {
        CallUpdate::Levels(_) | CallUpdate::SharedPicture(_) => None,
        CallUpdate::WatchedPicture { owner, .. } => Some(owner),
        _ => return None,
    };
    Some((discriminant(update), owner))
}

impl CallFeed {
    /// The engine these came from, as in [`CallLink::epoch`].
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Returns true if the UI has to be woken.
    fn push(&self, update: CallUpdate) -> bool {
        let mut queue = lock(&self.queue);
        let kind = replaceable(&update);
        if kind.is_some() {
            queue.updates.retain(|old| replaceable(old) != kind);
        }
        // At the back, so it stays behind any snapshot sent before it.
        queue.updates.push_back(update);
        !std::mem::replace(&mut queue.waking, true)
    }

    /// Everything waiting, oldest first.
    pub fn take(&self) -> VecDeque<CallUpdate> {
        let mut queue = lock(&self.queue);
        queue.waking = false;
        std::mem::take(&mut queue.updates)
    }
}

impl std::fmt::Debug for CallFeed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallFeed")
            .field("epoch", &self.epoch)
            .field("waiting", &lock(&self.queue).updates.len())
            .finish()
    }
}

/// The UI's way to one account's engine.
#[derive(Clone)]
pub struct CallLink {
    epoch: u64,
    handle: Weak<CallHandle>,
}

impl CallLink {
    /// Different for every engine this bridge has started.
    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    /// Ahead of the actor, so it stays in order with the commands of the sink.
    pub fn focus(&self, focused: bool) {
        if let Some(handle) = self.handle.upgrade() {
            handle.focus(focused);
        }
    }

    /// For [`crate::calls::CallCenter::connect`].
    pub fn sink(&self) -> Box<dyn FnMut(CallCmd)> {
        let handle = self.handle.clone();
        Box::new(move |command| {
            if let Some(handle) = handle.upgrade() {
                handle.command(command);
            }
        })
    }
}

impl std::fmt::Debug for CallLink {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CallLink")
            .field("epoch", &self.epoch)
            .finish_non_exhaustive()
    }
}

struct Running {
    link: CallLink,
    /// Ends once the engine has stopped and all it said has been queued.
    forwarder: JoinHandle<()>,
    /// What the engine was last told.
    settings: CallSettings,
}

/// What a batch of reducer updates means for calls.
pub(super) struct Batch {
    ready: Option<Id>,
    /// Channels or DMs may have changed or gone.
    places: bool,
    /// The reducer may have dropped muted rooms from the layout.
    layout: bool,
}

impl Batch {
    pub fn of(updates: &[SessionUpdate]) -> Self {
        let mut batch = Self {
            ready: None,
            places: false,
            layout: false,
        };
        for update in updates {
            match update {
                SessionUpdate::Ready { self_id } => {
                    batch.ready = Some(self_id.clone());
                    batch.places = true;
                }
                SessionUpdate::ServerRemoved { .. } => {
                    batch.places = true;
                    batch.layout = true;
                }
                SessionUpdate::ServerAdded(_)
                | SessionUpdate::ChannelsUpdated { .. }
                | SessionUpdate::MemberRemoved { .. }
                | SessionUpdate::DirectRoomsUpdated
                | SessionUpdate::DirectRemoved(_) => batch.places = true,
                _ => {}
            }
        }
        batch
    }
}

/// What the actor keeps for calls.
pub(super) struct ActorCalls {
    factory: Option<CallDepsFactory>,
    active: ActiveEngine,
    events: mpsc::UnboundedSender<BridgeEvent>,
    epoch: u64,
    running: Option<Running>,
    /// An engine replaced by a newer one, not yet reported as stopped.
    stopped: Option<Running>,
    focused: bool,
    /// Voice channels and DMs with what we may do in them.
    access: HashMap<Id, Access>,
}

impl ActorCalls {
    pub fn new(
        factory: Option<CallDepsFactory>,
        active: ActiveEngine,
        events: mpsc::UnboundedSender<BridgeEvent>,
    ) -> Self {
        Self {
            factory,
            active,
            events,
            epoch: 0,
            running: None,
            stopped: None,
            focused: false,
            access: HashMap::new(),
        }
    }

    /// Starts the engine of a session that has just connected. Awaits nothing: the voice
    /// hook has to be installed before the gateway task first runs.
    pub fn start(
        &mut self,
        controller: &mut SessionController,
        identity: &Arc<Identity>,
        settings: &Settings,
        layout: &Layout,
    ) {
        let Some(factory) = &self.factory else {
            return;
        };
        let Some(session) = controller.session().cloned() else {
            return;
        };
        let deps = factory(controller.guard().clone(), identity.clone(), session);
        let preferences = CallSettings::new(settings, layout);
        let (engine, handle, mut updates) = CallEngine::new(deps, preferences.clone());
        let handle = Arc::new(handle);
        handle.focus(self.focused);
        controller.set_calls(handle.clone(), tokio::spawn(engine.run()));

        self.epoch += 1;
        let feed = Arc::new(CallFeed {
            epoch: self.epoch,
            queue: Mutex::default(),
        });
        let events = self.events.clone();
        let forwarder = tokio::spawn(async move {
            while let Some(update) = updates.recv().await {
                if feed.push(update) && events.send(BridgeEvent::CallUpdates(feed.clone())).is_err()
                {
                    break;
                }
            }
        });
        *lock(&self.active) = Arc::downgrade(&handle);
        self.access.clear();
        let previous = self.running.replace(Running {
            link: CallLink {
                epoch: self.epoch,
                handle: Arc::downgrade(&handle),
            },
            forwarder,
            settings: preferences,
        });
        self.stopped = previous;
    }

    /// Ends the engine of a rejected session, and reports any engine that has stopped.
    /// Run after everything that can end a session.
    pub async fn reconcile(&mut self, controller: &mut SessionController) {
        if matches!(controller.state(), ControllerState::Rejected(_))
            || controller
                .session()
                .is_some_and(|s| s.rejection().is_some())
        {
            controller.end_calls().await;
        }
        if controller.calls().is_none() && self.running.is_some() {
            *lock(&self.active) = Weak::new();
            self.access.clear();
            let ended = self.running.take();
            self.report_stopped(ended).await;
        }
        let replaced = self.stopped.take();
        self.report_stopped(replaced).await;
    }

    async fn report_stopped(&self, engine: Option<Running>) {
        if let Some(engine) = engine {
            // What the engine said last goes ahead of the news that it is gone.
            let _ = engine.forwarder.await;
            let _ = self.events.send(BridgeEvent::CallsStopped {
                epoch: engine.link.epoch,
            });
        }
    }

    /// Passes on what a batch of gateway events changed. Run after the UI was told.
    pub fn follow(
        &mut self,
        batch: Batch,
        controller: &SessionController,
        workspace: &Workspace,
        settings: &Settings,
        layout: &Layout,
    ) {
        if let Some(self_id) = batch.ready
            && let Some(running) = &self.running
        {
            // The UI ignores an engine it already has.
            let _ = self.events.send(BridgeEvent::CallsReady {
                self_id,
                link: running.link.clone(),
            });
        }
        if batch.layout {
            self.settings(controller, settings, layout);
        }
        if batch.places {
            self.access(controller, workspace);
        }
    }

    pub fn focus(&mut self, controller: &SessionController, focused: bool) {
        if self.focused != focused {
            self.focused = focused;
            if let Some(handle) = controller.calls() {
                handle.focus(focused);
            }
        }
    }

    /// Sends the preferences a call reads, if they differ from what the engine has.
    pub fn settings(
        &mut self,
        controller: &SessionController,
        settings: &Settings,
        layout: &Layout,
    ) {
        let (Some(running), Some(handle)) = (&mut self.running, controller.calls()) else {
            return;
        };
        let next = CallSettings::new(settings, layout);
        if running.settings != next {
            running.settings = next.clone();
            handle.settings(next);
        }
    }

    /// Reports the voice channels and DMs whose permissions changed or that are gone.
    fn access(&mut self, controller: &SessionController, workspace: &Workspace) {
        let Some(handle) = controller.calls() else {
            return;
        };
        let next: HashMap<Id, Access> = workspace
            .rooms()
            .filter(|room| room.channel.kind.is_voice() || room.channel.kind.is_dm())
            .map(|room| (room.channel.id.clone(), room.channel.access))
            .collect();
        for (id, old) in &self.access {
            let new = next.get(id);
            if new != Some(old) {
                handle.access(id.clone(), new.copied());
            }
        }
        // New channels with streaming denied must be reported so `streams.denied` is accurate.
        for (id, new) in &next {
            if !new.stream && !self.access.contains_key(id) {
                handle.access(id.clone(), Some(*new));
            }
        }
        self.access = next;
    }
}

#[cfg(test)]
mod tests;
