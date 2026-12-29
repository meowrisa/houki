//! Activity and roster guards:
//! - 15 s presence change cooldown.
//! - 9 s typing indicator send throttle (off by default, NEVER in voice-channel text chats,
//!   blocked before first-send confirmation and while Invisible, clears on send).
//! - Member-list scroll-range subscription scheduler (debounce/spacing/timeout/retry).
//! - Read-state ACK helper.

use aaacord_directory::Directory;
use aaacord_directory::roster::{MemberPanel, ROSTER_TIMEOUT, Schedule};
use aaacord_directory::typing::Typing;
use aaacord_net::error::{Error, Rejection};
use aaacord_net::rest::Session;
use aaacord_state::workspace::Room;
use aaacord_state::{Layout, Settings, Workspace};
use aaacord_types::{Id, UserStatus};
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Minimum interval between outbound op 3 presence updates.
pub const PRESENCE_COOLDOWN: Duration = Duration::from_secs(15);
/// Minimum interval between outbound typing POSTs per channel.
pub const TYPING_THROTTLE: Duration = Duration::from_secs(9);
/// Maximum wait for an in-flight typing POST before sending a message.
pub const TYPING_WAIT_BEFORE_SEND: Duration = Duration::from_millis(750);
/// Minimum delay before a deferred presence update is retried.
const MIN_PRESENCE_RETRY: Duration = Duration::from_millis(400);

/// Decision returned by [`PresenceGuard::request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceAction {
    /// Already sent this status; nothing to do.
    Unchanged,
    /// Allowed to send immediately.
    Send(UserStatus),
    /// Inside the 15 s cooldown; wait `after` before sending.
    Defer { status: UserStatus, after: Duration },
}

/// Enforces the 15 s cooldown on outbound presence changes.
#[derive(Debug, Default)]
pub struct PresenceGuard {
    desired: Option<UserStatus>,
    sent: Option<UserStatus>,
    next_allowed: Option<Instant>,
}

impl PresenceGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn desired(&self) -> Option<UserStatus> {
        self.desired
    }

    pub fn sent(&self) -> Option<UserStatus> {
        self.sent
    }

    /// Records the status carried in Identify (`READY`) so we do not immediately re-send it.
    pub fn mark_identified(&mut self, status: UserStatus) {
        self.desired = Some(status);
        self.sent = Some(status);
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn request(&mut self, status: UserStatus, now: Instant) -> PresenceAction {
        self.desired = Some(status);
        if self.sent == Some(status) {
            return PresenceAction::Unchanged;
        }
        if let Some(next) = self.next_allowed
            && now < next
        {
            return PresenceAction::Defer {
                status,
                after: (next - now).max(MIN_PRESENCE_RETRY),
            };
        }
        PresenceAction::Send(status)
    }

    /// Sends op 3 if allowed by the 15 s cooldown and session liveness.
    pub async fn apply(
        &mut self,
        session: &Session,
        status: UserStatus,
        now: Instant,
    ) -> Result<PresenceAction, Error> {
        if !session.live() {
            self.desired = Some(status);
            return Err(Error::NotConnected);
        }
        session.set_initial_status(status);
        match self.request(status, now) {
            action @ (PresenceAction::Unchanged | PresenceAction::Defer { .. }) => Ok(action),
            PresenceAction::Send(status) => {
                // Reserve the cooldown window before awaiting so overlapping callers respect it.
                self.next_allowed = Some(now + PRESENCE_COOLDOWN);
                match session.set_presence(status).await {
                    Ok(()) => {
                        self.sent = Some(status);
                        Ok(PresenceAction::Send(status))
                    }
                    Err(Error::SessionRejected(rejection)) => {
                        session.close();
                        Err(Error::SessionRejected(rejection))
                    }
                    Err(err) => Err(err),
                }
            }
        }
    }
}

/// Guards outbound typing indicators.
#[derive(Debug, Default)]
pub struct TypingGuard {
    next_allowed: HashMap<Id, Instant>,
}

impl TypingGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn reset(&mut self) {
        self.next_allowed.clear();
    }

    /// Checks every safety guard before sending a typing indicator.
    #[allow(clippy::too_many_arguments)]
    pub fn can_send(
        &self,
        settings: &Settings,
        first_send_confirmed: bool,
        room: &Room,
        focused: bool,
        session_live: bool,
        now: Instant,
    ) -> bool {
        if !settings.report_typing
            || !first_send_confirmed
            || room.channel.kind.is_voice()
            || !focused
            || !session_live
            || room.edit.is_some()
            || room.sending
            || room.draft.is_empty()
            || !room.channel.access.send
            || settings.presence == UserStatus::Invisible
        {
            return false;
        }
        self.next_allowed
            .get(&room.channel.id)
            .is_none_or(|&until| now >= until)
    }

    /// Sends a typing indicator only if all guards pass and the 9 s throttle allows it.
    /// Returns `Ok(true)` if sent, `Ok(false)` if suppressed.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_if_allowed(
        &mut self,
        session: &Session,
        settings: &Settings,
        first_send_confirmed: bool,
        room: &Room,
        focused: bool,
        now: Instant,
    ) -> Result<bool, Rejection> {
        if !self.can_send(
            settings,
            first_send_confirmed,
            room,
            focused,
            session.live(),
            now,
        ) {
            return Ok(false);
        }
        let channel = room.channel.id.clone();
        self.next_allowed
            .insert(channel.clone(), now + TYPING_THROTTLE);
        match session.typing(&channel).await {
            Ok(()) => Ok(true),
            Err(Error::SessionRejected(rejection)) => {
                session.close();
                Err(rejection)
            }
            // Typing is an optional signal; non-rejection failures stay quiet.
            Err(_) => Ok(false),
        }
    }

    /// Clears local typing state and outbound throttle for `channel` when a message is sent.
    pub fn clear_on_send(&mut self, channel: &str, self_id: &str, typing: &mut Typing) {
        self.next_allowed.remove(channel);
        typing.end(channel, self_id);
    }
}

/// Thin async scheduler wrapping [`MemberPanel`]'s debounce, spacing, timeout, and
/// two-step release/renew retry logic.
#[derive(Debug, Default)]
pub struct RosterScheduler {
    pending_due: Option<Instant>,
    timeout_due: Option<Instant>,
}

impl RosterScheduler {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pending_due(&self) -> Option<Instant> {
        self.pending_due
    }

    pub fn timeout_due(&self) -> Option<Instant> {
        self.timeout_due
    }

    pub fn apply_schedule(&mut self, schedule: Schedule, now: Instant) {
        match schedule {
            Schedule::Unchanged => {}
            Schedule::Cancel => self.pending_due = None,
            Schedule::After(delay) => self.pending_due = Some(now + delay),
        }
    }

    /// Updates the panel for a channel/scroll range and records the next debounce deadline.
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        panel: &mut MemberPanel,
        guild: &str,
        room: &str,
        thread: bool,
        list_id: Option<&str>,
        directory_instance: u64,
        first_row: usize,
        last_row: usize,
        now: Instant,
    ) -> (bool, Schedule) {
        let (reset, schedule) = panel.show(
            guild,
            room,
            thread,
            list_id,
            directory_instance,
            first_row,
            last_row,
            now,
        );
        self.apply_schedule(schedule, now);
        if reset {
            self.timeout_due = None;
        }
        (reset, schedule)
    }

    pub fn hide(&mut self, panel: &mut MemberPanel, now: Instant) -> Schedule {
        let schedule = panel.hide(now);
        self.apply_schedule(schedule, now);
        self.timeout_due = None;
        schedule
    }

    pub fn retry(&mut self, panel: &mut MemberPanel, now: Instant) -> Schedule {
        let schedule = panel.retry(now);
        self.apply_schedule(schedule, now);
        self.timeout_due = None;
        schedule
    }

    pub fn pause(&mut self, panel: &mut MemberPanel) {
        panel.pause();
        self.pending_due = None;
        self.timeout_due = None;
    }

    /// Starts or cancels the 10 s roster timeout depending on whether rows are missing.
    pub fn update_timeout(&mut self, panel: &MemberPanel, waiting: bool, now: Instant) {
        if panel.should_time_out(waiting) {
            self.timeout_due.get_or_insert(now + ROSTER_TIMEOUT);
        } else {
            self.timeout_due = None;
        }
    }

    /// Fires the timeout if due, returning `true` if the panel moved to retry state.
    pub fn check_timeout(&mut self, panel: &mut MemberPanel, now: Instant) -> bool {
        if self.timeout_due.is_some_and(|due| now >= due) {
            self.timeout_due = None;
            panel.timed_out();
            return panel.failed();
        }
        false
    }

    /// Sends the pending op 37 subscription if its debounce deadline has passed.
    /// Handles release+renew two-step tickets returned by [`MemberPanel::complete`].
    pub async fn flush_due(
        &mut self,
        session: &Session,
        panel: &mut MemberPanel,
        now: Instant,
    ) -> Result<bool, Error> {
        let Some(due) = self.pending_due else {
            return Ok(false);
        };
        if now < due {
            return Ok(false);
        }
        self.pending_due = None;
        if !session.live() {
            return Ok(false);
        }
        let previous = panel.subscribed().cloned();
        let target = panel.requested().cloned();
        let Some(mut ticket) = panel.begin_send(now) else {
            return Ok(false);
        };
        let mut releasing = previous.is_some()
            && target.is_some()
            && ticket
                .payload
                .get("d")
                .and_then(|d| d.get("subscriptions"))
                .and_then(|s| s.as_object())
                .is_some_and(|subs| {
                    subs.values().all(|v| {
                        v.get("typing").and_then(serde_json::Value::as_bool) == Some(false)
                    })
                });
        let mut released = false;
        loop {
            let result = if releasing {
                session.subscribe_members(previous.as_ref(), None).await
            } else {
                let from = if released || (previous.is_some() && target == previous) {
                    None
                } else {
                    previous.as_ref()
                };
                session.subscribe_members(from, target.as_ref()).await
            };
            let sent = result.is_ok();
            let follow_up = panel.complete(ticket, sent);
            if let Err(Error::SessionRejected(rejection)) = result {
                session.close();
                return Err(Error::SessionRejected(rejection));
            }
            match follow_up {
                Some(next) => {
                    releasing = false;
                    released = true;
                    ticket = next;
                }
                None => {
                    if !sent {
                        return result.map(|()| true);
                    }
                    return Ok(true);
                }
            }
        }
    }
}

/// Marks a channel read locally and updates `Directory::read_state`.
/// Returns the newest message id marked read, if any.
pub fn ack_channel(
    workspace: &mut Workspace,
    layout: &mut Layout,
    directory: &mut Directory,
    channel_id: &str,
    explicit: bool,
    persist: bool,
) -> Option<Id> {
    let last = workspace.mark_read(channel_id, layout, explicit, persist)?;
    directory.set_read(channel_id, &last);
    Some(last)
}
