//! Activity and roster guards:
//! - 15 s presence change cooldown.
//! - 9 s typing indicator send throttle (off by default, NEVER in voice-channel text chats,
//!   blocked before first-send confirmation and while Invisible, clears on send).
//! - Member-list scroll-range subscription scheduler (debounce/spacing/timeout/retry).
//! - Read-state ACK helper, and the queue that tells Discord what was read.

use aaacord_directory::Directory;
use aaacord_directory::roster::{MemberPanel, ROSTER_TIMEOUT, Schedule};
use aaacord_directory::typing::Typing;
use aaacord_net::api::MAX_READS;
use aaacord_net::error::{Error, Rejection};
use aaacord_net::rest::Session;
use aaacord_state::workspace::Room;
use aaacord_state::{Layout, Settings, Workspace};
use aaacord_types::{Id, UserStatus, compare_ids, is_snowflake};
use serde_json::Value;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// Minimum interval between outbound op 3 presence updates.
pub const PRESENCE_COOLDOWN: Duration = Duration::from_secs(15);
/// Minimum interval between outbound typing POSTs per channel.
pub const TYPING_THROTTLE: Duration = Duration::from_secs(9);
/// Maximum wait for an in-flight typing POST before sending a message.
pub const TYPING_WAIT_BEFORE_SEND: Duration = Duration::from_millis(750);
/// How long a read waits for others to go with it.
pub const READ_DELAY: Duration = Duration::from_secs(1);
/// Minimum interval between requests that say what was read.
pub const READ_SPACING: Duration = Duration::from_secs(3);
/// How often in a row such a request may fail before its reads are given up.
const READ_ATTEMPTS: u8 = 3;
/// Minimum delay before a deferred presence update is retried.
const MIN_PRESENCE_RETRY: Duration = Duration::from_millis(400);

#[derive(Clone, Debug, PartialEq, Eq)]
struct PresenceState {
    status: UserStatus,
    activities: Vec<Value>,
}

impl PresenceState {
    fn new(status: UserStatus, activities: Vec<Value>) -> Self {
        let activities = if status == UserStatus::Invisible {
            Vec::new()
        } else {
            activities
        };
        Self { status, activities }
    }
}

/// Decision returned by [`PresenceGuard::request`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PresenceAction {
    /// Already sent this status and activities; nothing to do.
    Unchanged,
    /// Allowed to send immediately.
    Send(UserStatus),
    /// Inside the 15 s cooldown; wait `after` before sending.
    Defer { status: UserStatus, after: Duration },
}

/// Enforces the 15 s cooldown on outbound presence changes (status and activities together).
#[derive(Debug, Default)]
pub struct PresenceGuard {
    desired: Option<PresenceState>,
    sent: Option<PresenceState>,
    next_allowed: Option<Instant>,
}

impl PresenceGuard {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn desired(&self) -> Option<UserStatus> {
        self.desired.as_ref().map(|s| s.status)
    }

    pub fn sent(&self) -> Option<UserStatus> {
        self.sent.as_ref().map(|s| s.status)
    }

    pub fn desired_activities(&self) -> &[Value] {
        self.desired
            .as_ref()
            .map_or(&[], |s| s.activities.as_slice())
    }

    pub fn sent_activities(&self) -> &[Value] {
        self.sent.as_ref().map_or(&[], |s| s.activities.as_slice())
    }

    /// Records the status and activities carried in Identify (`READY`) so we do not
    /// immediately re-send them, while anything different will be sent.
    pub fn mark_identified(&mut self, status: UserStatus, activities: Vec<Value>) {
        let state = PresenceState::new(status, activities);
        self.sent = Some(state.clone());
        if self.desired.is_none() {
            self.desired = Some(state);
        }
    }

    pub fn reset(&mut self) {
        *self = Self::default();
    }

    pub fn request(
        &mut self,
        status: UserStatus,
        activities: &[Value],
        now: Instant,
    ) -> PresenceAction {
        let target = PresenceState::new(status, activities.to_vec());
        self.desired = Some(target.clone());
        if self.sent.as_ref() == Some(&target) {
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
        activities: &[Value],
        now: Instant,
    ) -> Result<PresenceAction, Error> {
        let target = PresenceState::new(status, activities.to_vec());
        session.set_initial_status(status);
        session.set_initial_activities(target.activities.clone());
        if !session.live() {
            self.desired = Some(target);
            return Err(Error::NotConnected);
        }
        match self.request(status, &target.activities, now) {
            action @ (PresenceAction::Unchanged | PresenceAction::Defer { .. }) => Ok(action),
            PresenceAction::Send(status) => {
                // Reserve the cooldown window before awaiting so overlapping callers respect it.
                self.next_allowed = Some(now + PRESENCE_COOLDOWN);
                match session.set_presence(status, &target.activities).await {
                    Ok(()) => {
                        self.sent = Some(target);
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

/// Reads Discord has yet to be told about, the newest message of each channel. They go out
/// together, one request at a time.
#[derive(Debug, Default)]
pub struct ReadReports {
    pending: Vec<(Id, Id)>,
    due: Option<Instant>,
    /// When the last request went out, or may be tried again.
    next_allowed: Option<Instant>,
    sending: bool,
    failures: u8,
    /// Tells the answers of an earlier account apart.
    account: u64,
}

/// A request to be made, and what [`ReadReports::finish`] needs back.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadBatch {
    account: u64,
    pub reads: Vec<(Id, Id)>,
}

impl ReadReports {
    pub fn new() -> Self {
        Self::default()
    }

    /// Forgets everything, including the answer to a request on its way.
    pub fn reset(&mut self) {
        *self = Self {
            account: self.account + 1,
            ..Self::default()
        };
    }

    /// Drops what has not been sent.
    pub fn clear(&mut self) {
        self.pending.clear();
        self.due = None;
    }

    pub fn queue(&mut self, channel: Id, message: Id, now: Instant) {
        // Pages and demo rooms have ids of their own.
        if !is_snowflake(&channel) || !is_snowflake(&message) {
            return;
        }
        match self.pending.iter_mut().find(|(id, _)| *id == channel) {
            Some((_, last)) if compare_ids(&message, last).is_gt() => *last = message,
            Some(_) => {}
            None => self.pending.push((channel, message)),
        }
        self.due.get_or_insert(now + READ_DELAY);
    }

    /// When the next request may go out.
    pub fn next_due(&self) -> Option<Instant> {
        if self.sending || self.pending.is_empty() {
            return None;
        }
        self.due.max(self.next_allowed)
    }

    /// The next request, if it is time. Its result goes to [`Self::finish`].
    pub fn take_due(&mut self, now: Instant) -> Option<ReadBatch> {
        if self.next_due().is_none_or(|due| now < due) {
            return None;
        }
        let count = self.pending.len().min(MAX_READS);
        let reads = self.pending.drain(..count).collect();
        self.sending = true;
        self.next_allowed = Some(now + READ_SPACING);
        if self.pending.is_empty() {
            self.due = None;
        }
        Some(ReadBatch {
            account: self.account,
            reads,
        })
    }

    /// Takes the result of a request: tries again after a limit or a lost connection, and
    /// gives up quietly on a refusal. Returns why the session ended, if it did.
    pub fn finish(
        &mut self,
        batch: ReadBatch,
        result: Result<(), Error>,
        now: Instant,
    ) -> Option<Rejection> {
        if batch.account != self.account {
            return None;
        }
        self.sending = false;
        let wait = match result {
            Err(Error::SessionRejected(rejection)) => {
                self.clear();
                return Some(rejection);
            }
            Err(Error::RateLimited { retry_after, .. }) => retry_after.max(READ_SPACING),
            Err(Error::Uncertain(_)) if self.failures + 1 < READ_ATTEMPTS => {
                self.failures += 1;
                READ_SPACING * 2u32.pow(self.failures.into())
            }
            _ => {
                self.failures = 0;
                return None;
            }
        };
        for (channel, message) in batch.reads {
            self.queue(channel, message, now);
        }
        self.next_allowed = Some(now + wait);
        None
    }
}

/// Marks a channel read as [`ack_channel`] does, and returns the newest message if Discord
/// has yet to be told that it was read.
pub fn read_channel(
    workspace: &mut Workspace,
    layout: &mut Layout,
    directory: &mut Directory,
    channel_id: &str,
    explicit: bool,
    persist: bool,
) -> Option<Id> {
    let was_unread = workspace.room(channel_id)?.unread > 0;
    let known = directory
        .read_state(channel_id)
        .map(|state| state.last_message_id.clone())
        .filter(|id| !id.is_empty());
    let last = ack_channel(workspace, layout, directory, channel_id, explicit, persist)?;
    let news = match known {
        Some(known) => compare_ids(&last, &known).is_gt(),
        // Without a read state only what is in front of the reader, or new here. "Mark all"
        // would otherwise report every channel of every server.
        None => !explicit || was_unread,
    };
    // Discord takes a channel as read by whoever writes in it.
    let own = workspace
        .room(channel_id)?
        .messages
        .last()
        .is_some_and(|post| post.id == last && post.user_id == *directory.self_id());
    (news && !own).then_some(last)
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
