//! The member list: list identity, gateway op 37 payloads, sparse roster rows and
//! the subscription state around sends that can fail or finish late.
//!
//! Nothing here sends or sleeps. [`MemberPanel`] says when a send is due and
//! hands out a [`SendTicket`]; the caller reports the result back.

use crate::guild::GuildDirectory;
use crate::presence::{PresenceStore, Status};
use crate::ready::UserCache;
use crate::util::{cmp_ignore_case, non_empty, number};
use aaacord_types::json::Json;
use aaacord_types::{Id, Member, MemberSubscription, Role, Text};
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::time::{Duration, Instant};

/// Largest row index or count accepted from the gateway.
const MAX_INDEX: usize = 10_000_000;
/// Rows fetched and built beyond each edge of the viewport.
const OVERSCAN: usize = 8;
/// Scroll distance inside the built window before it is rebuilt.
const HYSTERESIS: usize = 12;
/// Fastest repeat of a subscription, and the pause that coalesces rapid switches.
const SEND_SPACING: Duration = Duration::from_millis(750);
const SEND_COALESCE: Duration = Duration::from_millis(80);
/// How long to wait for rows before offering a retry.
pub const ROSTER_TIMEOUT: Duration = Duration::from_secs(10);

/// Discord names a restricted channel's list with unsigned MurmurHash3 x86_32 of
/// the sorted view-channel overwrites (`allow:<id>` / `deny:<id>`).
pub fn list_id<I: IntoIterator<Item = S>, S: AsRef<str>>(rules: I) -> String {
    let mut rules: Vec<String> = rules.into_iter().map(|r| r.as_ref().to_owned()).collect();
    rules.sort_unstable();
    let joined = rules.join(",");
    let bytes = joined.as_bytes();
    let mut hash = 0u32;
    for chunk in bytes.chunks(4) {
        let mut block = 0u32;
        for (i, byte) in chunk.iter().enumerate() {
            block |= u32::from(*byte) << (8 * i);
        }
        hash ^= block
            .wrapping_mul(0xcc9e_2d51)
            .rotate_left(15)
            .wrapping_mul(0x1b87_3593);
        if chunk.len() == 4 {
            hash = hash
                .rotate_left(13)
                .wrapping_mul(5)
                .wrapping_add(0xe654_6b64);
        }
    }
    hash ^= bytes.len() as u32;
    hash = (hash ^ (hash >> 16)).wrapping_mul(0x85eb_ca6b);
    hash = (hash ^ (hash >> 13)).wrapping_mul(0xc2b2_ae35);
    (hash ^ (hash >> 16)).to_string()
}

/// The 100-row pages a subscription asks for: always the first, plus the viewport's.
pub fn pages(subscription: &MemberSubscription) -> Vec<u32> {
    let mut result = vec![0];
    if !subscription.thread {
        result.extend(subscription.first_page.max(1)..=subscription.last_page);
    }
    result
}

/// Gateway op 37. Leaving a guild releases everything it had subscribed.
pub fn subscription_payload(
    previous: Option<&MemberSubscription>,
    current: Option<&MemberSubscription>,
) -> Value {
    let mut subscriptions = Map::new();
    if let Some(previous) = previous
        && current.is_none_or(|c| c.guild != previous.guild)
    {
        subscriptions.insert(
            previous.guild.to_string(),
            json!({"typing": false, "activities": false, "threads": false,
                "channels": {}, "thread_member_lists": []}),
        );
    }
    if let Some(current) = current {
        let mut channels = Map::new();
        let mut threads = Vec::new();
        if current.thread {
            threads.push(&*current.channel);
        } else {
            let ranges: Vec<[u64; 2]> = pages(current)
                .into_iter()
                .map(|p| [u64::from(p) * 100, u64::from(p) * 100 + 99])
                .collect();
            channels.insert(current.channel.to_string(), json!(ranges));
        }
        subscriptions.insert(
            current.guild.to_string(),
            json!({"typing": true, "activities": true, "threads": true,
                "channels": channels, "thread_member_lists": threads}),
        );
    }
    json!({"op": 37, "d": {"subscriptions": subscriptions}})
}

/// The rows a scrolled member list shows: `[first, last)`.
pub fn visible_rows(
    scroll_offset: f64,
    viewport_height: f64,
    row_height: f64,
    length: usize,
) -> (usize, usize) {
    let row_height = row_height.max(1.0);
    let rows = (viewport_height.max(240.0) / row_height).ceil() as usize + 1;
    let first = ((scroll_offset.max(0.0) / row_height) as usize).min(length.saturating_sub(rows));
    (first, length.min(first + rows))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RosterEntry {
    /// A group heading: a role id, `online` or `offline`.
    Heading { id: Id, count: usize },
    /// A removed member keeps its index so later rows do not shift.
    Member { id: Id, removed: bool },
}

impl RosterEntry {
    pub fn id(&self) -> &Id {
        match self {
            Self::Heading { id, .. } | Self::Member { id, .. } => id,
        }
    }
}

/// What to draw at a position in the member list.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RosterRow {
    /// Blank space this many rows tall.
    Space(usize),
    /// The first missing row in view.
    Loading,
    Heading {
        id: Id,
        count: usize,
    },
    Member {
        id: Id,
        offline: bool,
    },
}

/// One server-side member list. Indexes include group headings and stay sparse, so
/// invalidating a range never shifts other rows or reveals another channel's members.
#[derive(Clone, Debug)]
pub struct MemberRoster {
    guild: Id,
    channel: Id,
    thread: bool,
    expected_id: Option<String>,
    list_seen: Option<String>,
    received: bool,
    length: usize,
    total: usize,
    online: usize,
    items: BTreeMap<usize, RosterEntry>,
    present: HashMap<Id, u32>,
    counts: HashMap<Id, usize>,
}

fn clamped(value: &Value, key: &str) -> Option<usize> {
    number(value, key).map(|n| (n.max(0) as usize).min(MAX_INDEX))
}

impl MemberRoster {
    pub fn new(
        guild: impl Into<Id>,
        channel: impl Into<Id>,
        thread: bool,
        expected_id: Option<String>,
    ) -> Self {
        Self {
            guild: guild.into(),
            channel: channel.into(),
            thread,
            expected_id,
            list_seen: None,
            received: false,
            length: 0,
            total: 0,
            online: 0,
            items: BTreeMap::new(),
            present: HashMap::new(),
            counts: HashMap::new(),
        }
    }

    pub fn guild(&self) -> &Id {
        &self.guild
    }
    pub fn channel(&self) -> &Id {
        &self.channel
    }
    pub fn is_thread(&self) -> bool {
        self.thread
    }
    pub fn expected_id(&self) -> Option<&str> {
        self.expected_id.as_deref()
    }
    pub fn list_id_seen(&self) -> Option<&str> {
        self.list_seen.as_deref()
    }
    pub fn received(&self) -> bool {
        self.received
    }
    pub fn len(&self) -> usize {
        self.length
    }
    pub fn is_empty(&self) -> bool {
        self.length == 0
    }
    pub fn total(&self) -> usize {
        self.total
    }
    pub fn online(&self) -> usize {
        self.online
    }
    pub fn items(&self) -> &BTreeMap<usize, RosterEntry> {
        &self.items
    }
    pub fn contains(&self, user: &str) -> bool {
        self.present.contains_key(user)
    }

    /// Channels can share a Discord list, and the server may then send only later
    /// deltas when the client switches between them. Returns whether this roster
    /// now serves `room`.
    pub fn use_for(&mut self, guild: &str, room: &str, thread: bool, list: Option<&str>) -> bool {
        if &*self.guild != guild || self.thread != thread || list != self.expected_id.as_deref() {
            return false;
        }
        if &*self.channel != room {
            if thread || list.is_none() {
                return false;
            }
            self.channel = room.into();
        }
        true
    }

    fn track(&mut self, entry: &RosterEntry) {
        if let RosterEntry::Member { id, removed: false } = entry {
            *self.present.entry(id.clone()).or_default() += 1;
        }
    }

    fn untrack(&mut self, entry: &RosterEntry) {
        if let RosterEntry::Member { id, removed: false } = entry
            && let Some(n) = self.present.get_mut(id)
        {
            *n -= 1;
            if *n == 0 {
                self.present.remove(id);
            }
        }
    }

    fn drop_row(&mut self, index: usize) {
        if let Some(old) = self.items.remove(&index) {
            self.untrack(&old);
        }
    }

    /// The server's count for a heading.
    pub fn group_count(&self, id: &str, fallback: usize) -> usize {
        self.counts.get(id).copied().unwrap_or(fallback)
    }

    pub fn is_offline_index(&self, index: usize) -> bool {
        match self.counts.get("offline") {
            Some(&n) if n > 0 => index >= self.length.saturating_sub(n),
            _ => self
                .items
                .range(..index)
                .rev()
                .find_map(|(_, entry)| match entry {
                    RosterEntry::Heading { id, .. } => Some(&**id == "offline"),
                    RosterEntry::Member { .. } => None,
                })
                .unwrap_or(false),
        }
    }

    /// Releases rows outside the pages of the given ranges. Threads keep everything.
    pub fn keep_pages(&mut self, ranges: &[Option<&MemberSubscription>]) {
        if self.thread {
            return;
        }
        let kept: HashSet<usize> = ranges
            .iter()
            .flatten()
            .filter(|r| !r.thread && r.guild == self.guild)
            .flat_map(|r| pages(r))
            .map(|p| p as usize)
            .collect();
        if kept.is_empty() {
            return;
        }
        let gone: Vec<usize> = self
            .items
            .keys()
            .copied()
            .filter(|i| !kept.contains(&(i / 100)))
            .collect();
        for index in gone {
            self.drop_row(index);
        }
    }

    pub fn remove_member(&mut self, user: &str) {
        for entry in self.items.values_mut() {
            if let RosterEntry::Member { id, removed } = entry
                && &**id == user
            {
                *removed = true;
            }
        }
        self.present.remove(user);
    }

    fn put(&mut self, index: usize, item: &Value, read: &mut dyn FnMut(&Value) -> Option<Id>) {
        self.drop_row(index);
        let group = item.field("group");
        let entry = if let Some(id) = group.id("id") {
            RosterEntry::Heading {
                id,
                count: clamped(group, "count").unwrap_or(0),
            }
        } else {
            let member = item.field("member");
            if !member.is_object() {
                return;
            }
            let Some(id) = read(member) else { return };
            RosterEntry::Member { id, removed: false }
        };
        self.track(&entry);
        self.items.insert(index, entry);
    }

    fn drop_range(&mut self, start: usize, end: usize) {
        let gone: Vec<usize> = self.items.range(start..=end).map(|(k, _)| *k).collect();
        for index in gone {
            self.drop_row(index);
        }
    }

    /// Applies `GUILD_MEMBER_LIST_UPDATE`. `read` merges a member row into the
    /// directory and returns its user id. Returns whether the roster changed.
    pub fn apply(&mut self, data: &Value, read: &mut dyn FnMut(&Value) -> Option<Id>) -> bool {
        if data.str_("guild_id") != &*self.guild {
            return false;
        }
        let id = data.str_("id");
        if id.is_empty() {
            return false;
        }
        if let Some(expected) = self.expected_id.as_deref().or(self.list_seen.as_deref())
            && id != expected
            && !(self.thread && id == &*self.channel)
        {
            return false;
        }
        let ops = data.list("ops");
        if !self.received && !ops.iter().any(|op| op.str_("op") == "SYNC") {
            return false;
        }
        self.list_seen = Some(id.to_owned());
        self.received = true;
        self.total = clamped(data, "member_count").unwrap_or(self.total);
        self.online = clamped(data, "online_count").unwrap_or(self.online);
        if data.field("groups").is_array() {
            self.counts = data
                .list("groups")
                .iter()
                .filter_map(|g| Some((g.id("id")?, clamped(g, "count").unwrap_or(0))))
                .collect();
        }
        for op in ops {
            let kind = op.str_("op");
            if matches!(kind, "SYNC" | "INVALIDATE") {
                let range = op.list("range");
                let bound = |i: usize| {
                    range
                        .get(i)
                        .and_then(Value::as_u64)
                        .and_then(|n| usize::try_from(n).ok())
                };
                let (Some(start), Some(end)) = (bound(0), bound(1)) else {
                    continue;
                };
                if range.len() != 2 || end < start || end > MAX_INDEX {
                    continue;
                }
                self.drop_range(start, end);
                if kind == "SYNC" {
                    for (offset, item) in op.list("items").iter().take(end - start + 1).enumerate()
                    {
                        self.put(start + offset, item, read);
                    }
                }
                continue;
            }
            let Some(index) = number(op, "index")
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n <= MAX_INDEX)
            else {
                continue;
            };
            match kind {
                "DELETE" => {
                    self.drop_row(index);
                    for (key, entry) in self.items.split_off(&(index + 1)) {
                        self.items.insert(key - 1, entry);
                    }
                }
                "INSERT" | "UPDATE" => {
                    if kind == "INSERT" {
                        for (key, entry) in self.items.split_off(&index) {
                            self.items.insert(key + 1, entry);
                        }
                    }
                    self.put(index, op.field("item"), read);
                }
                _ => {}
            }
        }
        // Large guilds omit offline users, even when member_count includes them.
        let extent = self.items.keys().next_back().map_or(0, |i| i + 1);
        let rows = if self.counts.is_empty() {
            self.total
        } else {
            self.counts
                .values()
                .filter(|&&n| n > 0)
                .fold(0usize, |sum, &n| sum.saturating_add(n + 1))
        };
        self.length = extent.max(rows.min(MAX_INDEX));
        true
    }

    /// Applies `THREAD_MEMBER_LIST_UPDATE` or `THREAD_MEMBERS_UPDATE` to a thread
    /// roster. Members keep their order; new ones are appended.
    pub fn apply_thread(
        &mut self,
        kind: &str,
        data: &Value,
        read: &mut dyn FnMut(&Value) -> Option<Id>,
    ) -> bool {
        let guild = data.str_("guild_id");
        let thread = non_empty(data.str_("thread_id")).unwrap_or(data.str_("id"));
        if !self.thread || (!guild.is_empty() && guild != &*self.guild) || thread != &*self.channel
        {
            return false;
        }
        if kind == "THREAD_MEMBER_LIST_UPDATE" {
            self.items.clear();
            self.present.clear();
        } else if !self.received {
            return false;
        }
        let removed: HashSet<&str> = data
            .list("removed_member_ids")
            .iter()
            .filter_map(Value::as_str)
            .collect();
        let mut seen = HashSet::new();
        let mut ids: Vec<Id> = Vec::new();
        for entry in std::mem::take(&mut self.items).into_values() {
            if let RosterEntry::Member { id, removed: false } = entry
                && !removed.contains(&*id)
                && seen.insert(id.clone())
            {
                ids.push(id);
            }
        }
        for row in data
            .list("members")
            .iter()
            .chain(data.list("added_members"))
        {
            if let Some(user) = read(row)
                && seen.insert(user.clone())
            {
                ids.push(user);
            }
        }
        self.present = ids.iter().map(|id| (id.clone(), 1)).collect();
        self.items = ids
            .into_iter()
            .map(|id| RosterEntry::Member { id, removed: false })
            .enumerate()
            .collect();
        self.length = self.items.len();
        self.total = self.length;
        self.received = true;
        true
    }

    /// The rows to build for `[first_row, last_row)`, with spacers for the rest of
    /// the list; `first_visible` is the top row in view. The flag says whether rows
    /// in view are still missing.
    pub fn window(
        &self,
        first_row: usize,
        last_row: usize,
        first_visible: usize,
    ) -> (Vec<RosterRow>, bool) {
        let mut rows = Vec::new();
        let space = |rows: &mut Vec<RosterRow>, n: usize| {
            if n == 0 {
                return;
            }
            if let Some(RosterRow::Space(total)) = rows.last_mut() {
                *total += n;
            } else {
                rows.push(RosterRow::Space(n));
            }
        };
        let last_row = last_row.min(self.length);
        space(&mut rows, first_row.min(self.length));
        let mut waiting = false;
        let mut shown = HashSet::new();
        for index in first_row..last_row {
            match self.items.get(&index) {
                None if waiting || index < first_visible => space(&mut rows, 1),
                None => {
                    waiting = true;
                    rows.push(RosterRow::Loading);
                }
                Some(RosterEntry::Heading { id, count }) => rows.push(RosterRow::Heading {
                    id: id.clone(),
                    count: self.group_count(id, *count),
                }),
                Some(RosterEntry::Member { removed: true, .. }) => {}
                Some(RosterEntry::Member { id, .. }) => {
                    if shown.insert(id) {
                        rows.push(RosterRow::Member {
                            id: id.clone(),
                            offline: self.is_offline_index(index),
                        });
                    } else {
                        space(&mut rows, 1);
                    }
                }
            }
        }
        space(&mut rows, self.length.saturating_sub(last_row));
        (rows, waiting)
    }
}

/// Heading text for a live roster group.
pub fn heading_label<'a>(id: &str, role: Option<&'a Role>) -> &'a str {
    match id {
        "offline" => "Offline",
        "online" => "Online",
        _ => role.map_or("Members", |r| &r.name),
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct MemberSection<'a> {
    /// The hoisted role, or `None` for "Members" and "Offline".
    pub role: Option<&'a Role>,
    pub title: Text,
    pub offline: bool,
    pub members: Vec<&'a Member>,
}

/// Groups a locally known member list: hoisted roles from the top, then everyone
/// else online, then offline. Used where there is no live roster.
pub fn group_members<'a>(
    guild: &str,
    members: impl IntoIterator<Item = &'a Member>,
    roles: impl IntoIterator<Item = &'a Role>,
    status: impl Fn(&str) -> Status,
    nicknames: bool,
) -> Vec<MemberSection<'a>> {
    let mut hoisted: Vec<&Role> = roles
        .into_iter()
        .filter(|r| r.hoist && &*r.id != guild)
        .collect();
    hoisted.sort_by(|a, b| {
        b.position
            .cmp(&a.position)
            .then_with(|| cmp_ignore_case(&a.name, &b.name))
            .then_with(|| a.id.cmp(&b.id))
    });
    let mut assigned: Vec<Vec<&Member>> = vec![Vec::new(); hoisted.len()];
    let mut others = Vec::new();
    let mut offline = Vec::new();
    for member in members {
        if !status(&member.id).is_online() {
            offline.push(member);
        } else if let Some(i) = hoisted.iter().position(|r| member.roles.contains(&r.id)) {
            assigned[i].push(member);
        } else {
            others.push(member);
        }
    }
    let section =
        |role: Option<&'a Role>, title: Text, offline: bool, mut list: Vec<&'a Member>| {
            list.sort_by(|a, b| {
                let name = |m: &'a Member| if nicknames { m.display() } else { &m.name };
                cmp_ignore_case(name(a), name(b)).then_with(|| a.id.cmp(&b.id))
            });
            (!list.is_empty()).then_some(MemberSection {
                role,
                title,
                offline,
                members: list,
            })
        };
    let mut result: Vec<MemberSection> = hoisted
        .iter()
        .zip(assigned)
        .filter_map(|(role, list)| {
            let title = if role.name.is_empty() {
                "Role".into()
            } else {
                role.name.clone()
            };
            section(Some(*role), title, false, list)
        })
        .collect();
    result.extend(section(None, "Members".into(), false, others));
    result.extend(section(None, "Offline".into(), true, offline));
    result
}

/// Whether the caller should (re)start or cancel its send timer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Schedule {
    /// Leave any pending timer as it is.
    Unchanged,
    /// Stop a pending timer; nothing needs sending.
    Cancel,
    /// Call [`MemberPanel::begin_send`] after this delay, replacing any pending timer.
    After(Duration),
}

/// One op 37 send in flight. Report its outcome with [`MemberPanel::complete`].
#[derive(Debug)]
pub struct SendTicket {
    pub payload: Value,
    epoch: u64,
    sequence: u64,
    release: bool,
    next: Option<MemberSubscription>,
    roster: Option<u64>,
    directory: Option<u64>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RosterChange {
    /// The roster on screen changed and needs drawing.
    pub visible: bool,
}

/// The member pane's subscription state. It keeps the rows of the last range the
/// gateway accepted, so a failed or late send never blanks or mixes lists.
#[derive(Debug, Default)]
pub struct MemberPanel {
    rosters: HashMap<u64, MemberRoster>,
    next_key: u64,
    current: Option<u64>,
    subscribed_roster: Option<u64>,
    acknowledged_roster: Option<u64>,
    /// The directory instance last passed to `show`.
    current_directory: Option<u64>,
    subscribed_directory: Option<u64>,
    acknowledged_directory: Option<u64>,
    requested: Option<MemberSubscription>,
    subscribed: Option<MemberSubscription>,
    acknowledged: Option<MemberSubscription>,
    in_flight: Vec<u64>,
    restart: bool,
    epoch: u64,
    send_sequence: u64,
    acknowledged_sequence: u64,
    last_sent: Option<Instant>,
    failed: bool,
    built: (usize, usize),
}

impl MemberPanel {
    pub fn new() -> Self {
        Self::default()
    }

    /// The roster for the channel on screen.
    pub fn roster(&self) -> Option<&MemberRoster> {
        self.current.and_then(|k| self.rosters.get(&k))
    }
    pub fn requested(&self) -> Option<&MemberSubscription> {
        self.requested.as_ref()
    }
    pub fn subscribed(&self) -> Option<&MemberSubscription> {
        self.subscribed.as_ref()
    }
    pub fn acknowledged(&self) -> Option<&MemberSubscription> {
        self.acknowledged.as_ref()
    }
    /// Offer a retry.
    pub fn failed(&self) -> bool {
        self.failed
    }
    /// The row range last asked for by [`Self::show`].
    pub fn built_rows(&self) -> (usize, usize) {
        self.built
    }

    fn collect(&mut self) {
        let keep = [
            self.current,
            self.subscribed_roster,
            self.acknowledged_roster,
        ];
        let in_flight = &self.in_flight;
        self.rosters
            .retain(|key, _| keep.contains(&Some(*key)) || in_flight.contains(key));
    }

    /// Forgets everything after the gateway connection is lost. Outstanding
    /// tickets become no-ops.
    pub fn pause(&mut self) {
        let epoch = self.epoch + 1;
        *self = Self {
            epoch,
            next_key: self.next_key,
            send_sequence: self.send_sequence,
            acknowledged_sequence: self.send_sequence,
            last_sent: self.last_sent,
            ..Self::default()
        };
    }

    /// Shows the member list of `room` with rows `[first, last)` in view and asks
    /// for them. The flag says the list changed, so scroll back to the top.
    /// `list` and `directory` come from [`GuildDirectory::member_list_id`] and
    /// [`GuildDirectory::instance`].
    #[allow(clippy::too_many_arguments)]
    pub fn show(
        &mut self,
        guild: &str,
        room: &str,
        thread: bool,
        list: Option<&str>,
        directory: u64,
        first: usize,
        last: usize,
        now: Instant,
    ) -> (bool, Schedule) {
        let reset = self.roster().is_none_or(|r| {
            &**r.channel() != room
                || r.expected_id() != list
                || (self.current == self.subscribed_roster
                    && self.subscribed_directory != Some(directory))
        });
        if reset {
            let shared = self
                .subscribed_roster
                .filter(|_| self.subscribed_directory == Some(directory));
            let reused = shared.filter(|key| {
                self.rosters
                    .get_mut(key)
                    .is_some_and(|r| r.use_for(guild, room, thread, list))
            });
            self.current = Some(reused.unwrap_or_else(|| {
                self.next_key += 1;
                self.rosters.insert(
                    self.next_key,
                    MemberRoster::new(guild, room, thread, list.map(str::to_owned)),
                );
                self.next_key
            }));
            self.built = (0, 0);
            self.collect();
        }
        self.current_directory = Some(directory);
        let length = self.roster().map_or(0, MemberRoster::len);
        let (first, last) = if reset {
            (0, length.min(last.saturating_sub(first).max(1)))
        } else {
            (first, last)
        };
        let first_row = first.saturating_sub(OVERSCAN);
        let last_row = length.min(last + OVERSCAN);
        self.built = (first_row, last_row);
        let page = first_row / 100;
        let end = (page + 2).min(last_row.saturating_sub(1) / 100);
        let target = MemberSubscription {
            guild: guild.into(),
            channel: room.into(),
            thread,
            first_page: if thread { 0 } else { page as u32 },
            last_page: if thread { 0 } else { end as u32 },
        };
        let restart = reset
            && self.current != self.subscribed_roster
            && self
                .subscribed
                .as_ref()
                .is_some_and(|s| &*s.channel == room);
        (reset, self.request(Some(target), restart, now))
    }

    /// The member pane is hidden or shows something else: release the range.
    pub fn hide(&mut self, now: Instant) -> Schedule {
        let schedule = self.request(None, false, now);
        self.current = None;
        self.collect();
        schedule
    }

    /// Whether scrolling to `[first, last)` needs another [`Self::show`].
    pub fn needs_scroll_update(&self, first: usize, last: usize) -> bool {
        let (built_first, built_last) = self.built;
        self.current.is_some()
            && (first < built_first
                || last > built_last
                || first - built_first > HYSTERESIS
                || built_last - last > HYSTERESIS)
    }

    fn request(
        &mut self,
        target: Option<MemberSubscription>,
        restart: bool,
        now: Instant,
    ) -> Schedule {
        if !restart && self.requested == target {
            return Schedule::Unchanged;
        }
        self.requested = target;
        self.restart |= restart;
        self.failed = false;
        if !restart && self.requested == self.subscribed {
            return Schedule::Cancel;
        }
        // Coalesce rapid tab changes and thumb drags; only the last state is sent.
        let cooldown = self.last_sent.map_or(Duration::ZERO, |at| {
            SEND_SPACING.saturating_sub(now.saturating_duration_since(at))
        });
        Schedule::After(cooldown.max(SEND_COALESCE))
    }

    /// Releases and renews the same range; a plain repeat can be ignored by Discord.
    pub fn retry(&mut self, now: Instant) -> Schedule {
        self.request(self.requested.clone(), true, now)
    }

    /// The send timer fired.
    pub fn begin_send(&mut self, now: Instant) -> Option<SendTicket> {
        if !self.restart && self.requested == self.subscribed {
            return None;
        }
        let previous = std::mem::replace(&mut self.subscribed, self.requested.clone());
        let next = self.subscribed.clone();
        let restart = self.restart && previous.is_some() && next.is_some();
        self.restart = false;
        let roster = next.as_ref().and(self.current);
        let directory = next.as_ref().and(self.current_directory);
        self.subscribed_roster = roster;
        self.subscribed_directory = directory;
        self.last_sent = Some(now);
        self.send_sequence += 1;
        self.in_flight.extend(roster);
        self.collect();
        let payload = if restart {
            subscription_payload(previous.as_ref(), None)
        } else {
            subscription_payload(previous.as_ref(), next.as_ref())
        };
        Some(SendTicket {
            payload,
            epoch: self.epoch,
            sequence: self.send_sequence,
            release: restart,
            next,
            roster,
            directory,
        })
    }

    fn settle(&mut self, roster: Option<u64>) {
        if let Some(key) = roster
            && let Some(at) = self.in_flight.iter().position(|k| *k == key)
        {
            self.in_flight.swap_remove(at);
        }
        self.collect();
    }

    /// Records a send's outcome. A release that succeeded returns the renewal to
    /// send next. A completion for a range no longer wanted changes nothing else.
    pub fn complete(&mut self, ticket: SendTicket, sent: bool) -> Option<SendTicket> {
        if ticket.epoch != self.epoch {
            return None;
        }
        if !sent {
            if ticket.next == self.subscribed {
                self.subscribed = self.acknowledged.clone();
                self.subscribed_roster = self.acknowledged_roster;
                self.subscribed_directory = self.acknowledged_directory;
                if let Some(range) = &self.acknowledged
                    && let Some(roster) = self
                        .acknowledged_roster
                        .and_then(|k| self.rosters.get_mut(&k))
                {
                    roster.keep_pages(&[Some(range)]);
                }
                self.failed = true;
            }
            self.settle(ticket.roster);
            return None;
        }
        if ticket.release {
            if ticket.sequence > self.acknowledged_sequence {
                self.acknowledged_sequence = ticket.sequence;
                self.acknowledged = None;
                self.acknowledged_roster = None;
                self.acknowledged_directory = None;
            }
            if ticket.next != self.subscribed {
                self.settle(ticket.roster);
                return None;
            }
            self.send_sequence += 1;
            return Some(SendTicket {
                payload: subscription_payload(None, ticket.next.as_ref()),
                sequence: self.send_sequence,
                release: false,
                ..ticket
            });
        }
        if ticket.sequence > self.acknowledged_sequence {
            self.acknowledged_sequence = ticket.sequence;
            self.acknowledged = ticket.next.clone();
            self.acknowledged_roster = ticket.roster;
            self.acknowledged_directory = ticket.directory;
        }
        if ticket.next.is_some() && ticket.next == self.subscribed {
            if let Some(roster) = self
                .subscribed_roster
                .and_then(|k| self.rosters.get_mut(&k))
            {
                roster.keep_pages(&[ticket.next.as_ref()]);
            }
            self.failed = false;
        }
        self.settle(ticket.roster);
        None
    }

    /// Whether to run the [`ROSTER_TIMEOUT`] timer while rows are missing.
    pub fn should_time_out(&self, waiting: bool) -> bool {
        waiting
            && !self.failed
            && self.requested == self.subscribed
            && self.current == self.subscribed_roster
    }

    /// The timeout fired.
    pub fn timed_out(&mut self) {
        if self.current.is_some() && self.should_time_out(true) {
            self.failed = true;
        }
    }

    /// The guild whose directory [`Self::apply`] needs.
    pub fn subscribed_guild(&self) -> Option<&Id> {
        self.subscribed.as_ref().map(|s| &s.guild)
    }

    /// Applies a member list or thread member event to the subscribed roster.
    /// Members and presences in it are merged into the directory and store.
    pub fn apply(
        &mut self,
        kind: &str,
        data: &Value,
        directory: &mut GuildDirectory,
        users: &UserCache,
        presence: &mut PresenceStore,
    ) -> Option<RosterChange> {
        self.subscribed.as_ref()?;
        let key = self.subscribed_roster?;
        let roster = self.rosters.get_mut(&key)?;
        if directory.guild_id() != roster.guild() {
            return None;
        }
        let mut read = |member: &Value| {
            let id = directory.member(member, users)?;
            let status = member
                .get("presence")
                .unwrap_or_else(|| member.field("member").field("presence"));
            if status.is_object() {
                presence.apply(status, Some(&id));
            }
            Some(id)
        };
        let changed = if kind == "GUILD_MEMBER_LIST_UPDATE" {
            roster.apply(data, &mut read)
        } else {
            roster.apply_thread(kind, data, &mut read)
        };
        if !changed {
            return None;
        }
        roster.keep_pages(&[self.acknowledged.as_ref(), self.subscribed.as_ref()]);
        let visible = self.current == Some(key);
        if visible {
            self.failed = false;
        }
        Some(RosterChange { visible })
    }

    /// `GUILD_MEMBER_REMOVE` for the guild on screen.
    pub fn remove_member(&mut self, guild: &str, user: &str) {
        if let Some(roster) = self.current.and_then(|k| self.rosters.get_mut(&k))
            && &**roster.guild() == guild
        {
            roster.remove_member(user);
        }
    }
}
