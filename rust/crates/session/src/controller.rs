//! Tokio-backed session controller coordinating transport guard, gateway task lifecycle,
//! clean non-overlapping account switching, reducer, send pipeline, and activity guards.

use crate::activity::{PresenceGuard, ReadReports, RosterScheduler, TypingGuard};
use crate::calls::CallHandle;
use crate::reducer::{DispatchContext, SessionReducer, SessionUpdate};
use crate::send::{SendOutcome, SendPipeline};
use crate::transport::{TransportGuard, TransportGuardError};
use aaacord_net::error::{Error, Rejection};
use aaacord_net::gateway::{EventReceiver, GatewayError, event_channel};
use aaacord_net::identity::Identity;
use aaacord_net::rest::Session;
use aaacord_net::secret::Secret;
use aaacord_state::workspace::QueuedSend;
use aaacord_state::{Layout, Settings, Workspace};
use aaacord_types::activity::InviteKind;
use aaacord_types::{GatewayEvent, Id};
use chrono::{DateTime, Utc};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};
use tokio::sync::watch;
use tokio::task::JoinHandle;

const EVENT_QUEUE_CAPACITY: usize = 256;
/// How long a disconnect waits for the call engine before cancelling it.
pub const CALL_SHUTDOWN_LIMIT: Duration = Duration::from_secs(5);

/// The running call engine of the active account.
struct AccountCalls {
    handle: Arc<CallHandle>,
    engine: JoinHandle<()>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControllerState {
    Offline,
    Connecting,
    Live,
    Reconnecting,
    Rejected(Rejection),
}

#[derive(Debug, thiserror::Error)]
pub enum ConnectError {
    #[error("{0}")]
    Offline(TransportGuardError),
    #[error("{0}")]
    Net(Error),
    #[error("Account mismatch.")]
    AccountMismatch,
}

struct ActiveSession {
    session: Arc<Session>,
    events: EventReceiver,
    task: JoinHandle<Option<GatewayError>>,
    account_name: String,
}

/// Manages at most one active gateway session at a time with clean non-overlapping switching.
pub struct SessionController {
    guard: Arc<TransportGuard>,
    identity: Arc<Identity>,
    active: Option<ActiveSession>,
    calls: Option<AccountCalls>,
    state: ControllerState,
    pub reducer: SessionReducer,
    pub sends: SendPipeline,
    pub presence: PresenceGuard,
    pub typing: TypingGuard,
    pub reads: ReadReports,
    pub roster: RosterScheduler,
    /// Tracks live gateway task count so tests can prove zero overlap on account switch.
    running_tasks: Arc<AtomicUsize>,
    max_concurrent_tasks: Arc<AtomicUsize>,
    switch_count: u64,
    /// Why the last connection ended by itself, until someone asks.
    ended: Option<GatewayError>,
}

impl std::fmt::Debug for SessionController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SessionController")
            .field("state", &self.state)
            .field("has_active", &self.active.is_some())
            .field("running_tasks", &self.running_tasks())
            .field("max_concurrent_tasks", &self.max_concurrent_tasks())
            .field("switch_count", &self.switch_count)
            .finish()
    }
}

impl SessionController {
    /// Creates an idle controller. Sends nothing and never calls `Transports::real()`.
    pub fn new(guard: Arc<TransportGuard>, identity: Arc<Identity>) -> Self {
        Self {
            guard,
            identity,
            active: None,
            calls: None,
            state: ControllerState::Offline,
            reducer: SessionReducer::new(""),
            sends: SendPipeline::new(),
            presence: PresenceGuard::new(),
            typing: TypingGuard::new(),
            reads: ReadReports::new(),
            roster: RosterScheduler::new(),
            running_tasks: Arc::new(AtomicUsize::new(0)),
            max_concurrent_tasks: Arc::new(AtomicUsize::new(0)),
            switch_count: 0,
            ended: None,
        }
    }

    pub fn guard(&self) -> &Arc<TransportGuard> {
        &self.guard
    }

    pub fn state(&self) -> ControllerState {
        self.state
    }

    pub fn session(&self) -> Option<&Arc<Session>> {
        self.active.as_ref().map(|a| &a.session)
    }

    pub fn running_tasks(&self) -> usize {
        self.running_tasks.load(Ordering::SeqCst)
    }

    pub fn max_concurrent_tasks(&self) -> usize {
        self.max_concurrent_tasks.load(Ordering::SeqCst)
    }

    /// Why the connection ended, once. `None` when we closed it or were rejected.
    pub fn take_end_reason(&mut self) -> Option<GatewayError> {
        self.ended.take()
    }

    pub fn switch_count(&self) -> u64 {
        self.switch_count
    }

    /// Gives the active account its call engine, already running as `engine`.
    ///
    /// Call right after [`Self::connect`] succeeds and before anything else is awaited, so
    /// the voice hook is in place before the gateway task first runs. From here on every
    /// gateway event reaches the engine before the reducer, and every way of ending the
    /// session shuts the engine down first.
    pub fn set_calls(&mut self, handle: Arc<CallHandle>, engine: JoinHandle<()>) {
        if let Some(active) = &self.active {
            active.session.set_voice_hook(Some(handle.voice_hook()));
        }
        self.calls = Some(AccountCalls { handle, engine });
    }

    pub fn calls(&self) -> Option<&Arc<CallHandle>> {
        self.calls.as_ref().map(|calls| &calls.handle)
    }

    /// Ends the call and waits for the engine, for at most [`CALL_SHUTDOWN_LIMIT`].
    /// Cancel safe: the engine is kept until it has stopped.
    pub async fn end_calls(&mut self) {
        let Some(calls) = self.calls.as_mut() else {
            return;
        };
        if tokio::time::timeout(CALL_SHUTDOWN_LIMIT, calls.handle.shutdown())
            .await
            .is_err()
        {
            calls.engine.abort();
        }
        let _ = (&mut calls.engine).await;
        self.calls = None;
        if let Some(active) = &self.active {
            active.session.set_voice_hook(None);
        }
    }

    /// Stops and awaits the active gateway task (if any) and resets all per-account guards.
    /// Guarantees the previous session is completely torn down before returning.
    pub async fn disconnect(&mut self) -> Option<GatewayError> {
        // While the session is still open, so the engine's leave can go out.
        self.end_calls().await;
        let mut gateway_error = None;
        if let Some(active) = self.active.take() {
            active.session.close();
            drop(active.events);
            gateway_error = active.task.await.ok().flatten();
        }
        self.reset_account_state("");
        if !matches!(self.state, ControllerState::Rejected(_)) {
            self.state = ControllerState::Offline;
        }
        gateway_error
    }

    fn reset_account_state(&mut self, self_id: &str) {
        self.reducer.reset(self_id);
        self.sends.reset();
        self.presence.reset();
        self.typing.reset();
        self.reads.reset();
        self.roster.pause(&mut self.reducer.members);
    }

    /// Connects an account after refusing offline mode. Cancels and awaits any previous
    /// session **before** starting the new gateway task so two accounts never overlap.
    pub async fn connect(
        &mut self,
        token: Secret,
        account_name: impl Into<String>,
        expected_id: Option<&str>,
        settings: &Settings,
    ) -> Result<(), ConnectError> {
        // Resolve transport first so offline mode refuses without disturbing anything.
        let transports = self.guard.resolve().map_err(ConnectError::Offline)?;

        // Fully tear down any prior session before creating or starting the next one.
        let had_previous = self.active.is_some();
        self.disconnect().await;
        if had_previous {
            self.switch_count += 1;
        }
        self.state = ControllerState::Connecting;
        self.ended = None;

        let session = Arc::new(
            Session::new(token, transports, self.identity.clone()).map_err(ConnectError::Net)?,
        );
        session.set_auto_reconnect(settings.auto_reconnect);
        session.set_initial_status(settings.presence);
        if let Some(expected) = expected_id {
            session.set_self_id(expected.into());
        }

        let (tx, rx) = event_channel(EVENT_QUEUE_CAPACITY);
        let task_session = session.clone();
        let running = self.running_tasks.clone();
        let peak = self.max_concurrent_tasks.clone();
        let current = running.fetch_add(1, Ordering::SeqCst) + 1;
        peak.fetch_max(current, Ordering::SeqCst);

        let task = tokio::spawn(async move {
            let result = task_session.listen(tx).await.err();
            running.fetch_sub(1, Ordering::SeqCst);
            result
        });

        self.reset_account_state(expected_id.unwrap_or(""));
        self.active = Some(ActiveSession {
            session,
            events: rx,
            task,
            account_name: account_name.into(),
        });
        Ok(())
    }

    /// Switches cleanly to a new account: closes and awaits the old session before starting
    /// the next one. Never overlaps two gateway tasks.
    pub async fn switch_account(
        &mut self,
        token: Secret,
        account_name: impl Into<String>,
        expected_id: Option<&str>,
        settings: &Settings,
    ) -> Result<(), ConnectError> {
        self.state = ControllerState::Offline;
        self.connect(token, account_name, expected_id, settings)
            .await
    }

    /// Drains all currently queued gateway events through [`SessionReducer`].
    /// Stops immediately if the session has been rejected.
    pub fn drain_events(
        &mut self,
        workspace: &mut Workspace,
        layout: &mut Layout,
        settings: &Settings,
        now: DateTime<Utc>,
        monotonic: Instant,
    ) -> Vec<SessionUpdate> {
        let Some(active) = self.active.as_mut() else {
            return Vec::new();
        };
        if let Some(rejection) = active.session.rejection() {
            self.state = ControllerState::Rejected(rejection);
            return Vec::new();
        }
        let mut raw_events: Vec<GatewayEvent> = Vec::new();
        while let Some(event) = active.events.try_recv() {
            raw_events.push(event);
        }
        let mut updates = Vec::new();
        let ctx = DispatchContext::new(settings, now, monotonic);
        for event in raw_events {
            if let Some(calls) = &self.calls {
                calls.handle.gateway(event.clone());
            }
            let batch = self
                .reducer
                .apply(&event.kind, &event.data, workspace, layout, ctx);
            for update in &batch {
                match update {
                    SessionUpdate::Ready { .. } => {
                        self.state = ControllerState::Live;
                        let (status, activities) = active
                            .session
                            .identified_presence()
                            .unwrap_or((settings.presence, Vec::new()));
                        self.presence.mark_identified(status, activities);
                    }
                    SessionUpdate::Resumed => {
                        self.state = ControllerState::Live;
                    }
                    SessionUpdate::Reconnecting { .. } => {
                        self.state = ControllerState::Reconnecting;
                    }
                    _ => {}
                }
            }
            updates.extend(batch);
        }
        updates
    }

    /// Waits for the next gateway event (without polling) and reduces it.
    /// Returns `None` when no session is active or the gateway stream has ended.
    pub async fn next_event(
        &mut self,
        workspace: &mut Workspace,
        layout: &mut Layout,
        settings: &Settings,
        now: DateTime<Utc>,
        monotonic: Instant,
    ) -> Option<Vec<SessionUpdate>> {
        let event = {
            let active = self.active.as_mut()?;
            active.events.recv().await
        };
        let Some(event) = event else {
            // The queue closes a moment before the task that fed it is done.
            while self.active.as_ref().is_some_and(|a| !a.task.is_finished()) {
                tokio::task::yield_now().await;
            }
            self.poll_finished().await;
            return None;
        };
        if let Some(calls) = &self.calls {
            calls.handle.gateway(event.clone());
        }
        let ctx = DispatchContext::new(settings, now, monotonic);
        let batch = self
            .reducer
            .apply(&event.kind, &event.data, workspace, layout, ctx);
        for update in &batch {
            match update {
                SessionUpdate::Ready { .. } => {
                    self.state = ControllerState::Live;
                    let (status, activities) = self
                        .active
                        .as_ref()
                        .and_then(|a| a.session.identified_presence())
                        .unwrap_or((settings.presence, Vec::new()));
                    self.presence.mark_identified(status, activities);
                }
                SessionUpdate::Resumed => {
                    self.state = ControllerState::Live;
                }
                SessionUpdate::Reconnecting { .. } => {
                    self.state = ControllerState::Reconnecting;
                }
                _ => {}
            }
        }
        Some(batch)
    }

    /// Checks whether the active gateway task ended and updates controller state.
    pub async fn poll_finished(&mut self) -> Option<GatewayError> {
        let finished = self.active.as_ref().is_some_and(|a| a.task.is_finished());
        if !finished {
            return None;
        }
        self.end_calls().await;
        let active = self.active.take()?;
        let rejection = active.session.rejection();
        let error = active.task.await.ok().flatten();
        if let Some(why) = rejection.or(match error {
            Some(GatewayError::Rejected(why)) => Some(why),
            _ => None,
        }) {
            self.state = ControllerState::Rejected(why);
        } else {
            self.state = ControllerState::Offline;
            self.ended = error;
        }
        self.reset_account_state("");
        error
    }

    /// Sends one queued draft through the paced live send pipeline.
    /// Immediately stops the session on [`Rejection`].
    pub async fn send_draft(
        &mut self,
        workspace: &mut Workspace,
        room_id: &str,
        draft: QueuedSend,
        now_fn: impl Fn() -> DateTime<Utc>,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> SendOutcome {
        if self.guard.is_offline() {
            return SendOutcome::Offline;
        }
        let (session, account_name) = match self.active.as_ref() {
            Some(active) => (active.session.clone(), active.account_name.clone()),
            None => return SendOutcome::Offline,
        };
        let Some(room) = workspace.room_mut(room_id) else {
            return SendOutcome::Invalid {
                message: "Channel is not available.",
                restored: false,
            };
        };
        self.typing.clear_on_send(
            room_id,
            self.reducer.directory.self_id(),
            &mut self.reducer.typing,
        );
        let outcome = self
            .sends
            .send_queued(&session, room, &account_name, draft, now_fn, cancel)
            .await;
        if let SendOutcome::SessionRejected { rejection, .. } = outcome {
            self.state = ControllerState::Rejected(rejection);
            self.disconnect().await;
        }
        outcome
    }

    /// Sends a rich presence invite (`Join` or `Listen`) into `room_id` through the paced
    /// live send pipeline. Stops the session on [`Rejection`].
    #[allow(clippy::too_many_arguments)]
    pub async fn invite_to_activity(
        &mut self,
        workspace: &mut Workspace,
        room_id: &str,
        kind: InviteKind,
        app_id: Option<Id>,
        party_id: String,
        now_fn: impl Fn() -> DateTime<Utc>,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> SendOutcome {
        if kind == InviteKind::Request {
            return SendOutcome::Invalid {
                message: "Use ask to join for join requests.",
                restored: false,
            };
        }
        if self.guard.is_offline() {
            return SendOutcome::Offline;
        }
        let (session, account_name) = match self.active.as_ref() {
            Some(active) => (active.session.clone(), active.account_name.clone()),
            None => return SendOutcome::Offline,
        };
        let Some(room) = workspace.room_mut(room_id) else {
            return SendOutcome::Invalid {
                message: "Channel is not available.",
                restored: false,
            };
        };
        let outcome = self
            .sends
            .send_activity(
                &session,
                room,
                &account_name,
                kind,
                app_id,
                party_id,
                now_fn,
                cancel,
            )
            .await;
        if let SendOutcome::SessionRejected { rejection, .. } = outcome {
            self.state = ControllerState::Rejected(rejection);
            self.disconnect().await;
        }
        outcome
    }

    /// Sends a rich presence join request into an existing DM room through the paced live
    /// send pipeline. Stops the session on [`Rejection`].
    pub async fn ask_to_join(
        &mut self,
        workspace: &mut Workspace,
        room_id: &str,
        app_id: Id,
        party_id: String,
        now_fn: impl Fn() -> DateTime<Utc>,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> SendOutcome {
        if self.guard.is_offline() {
            return SendOutcome::Offline;
        }
        let (session, account_name) = match self.active.as_ref() {
            Some(active) => (active.session.clone(), active.account_name.clone()),
            None => return SendOutcome::Offline,
        };
        let Some(room) = workspace.room_mut(room_id) else {
            return SendOutcome::Invalid {
                message: "Open a direct message first to ask to join.",
                restored: false,
            };
        };
        if !room.channel.kind.is_dm() {
            return SendOutcome::Invalid {
                message: "Open a direct message first to ask to join.",
                restored: false,
            };
        }
        let outcome = self
            .sends
            .send_activity(
                &session,
                room,
                &account_name,
                InviteKind::Request,
                Some(app_id),
                party_id,
                now_fn,
                cancel,
            )
            .await;
        if let SendOutcome::SessionRejected { rejection, .. } = outcome {
            self.state = ControllerState::Rejected(rejection);
            self.disconnect().await;
        }
        outcome
    }
}
