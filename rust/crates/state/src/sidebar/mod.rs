//! The flat sidebar list and its reorder rules.

mod reorder;

pub use reorder::{
    Reordered, can_reorder, drop_row, move_channel, move_dm, move_server, ordered_channels,
    ordered_dms, ordered_servers, promote_dms, toggle_favorite_server,
};

use crate::palette::ServerGroupPalette;
use crate::settings::{Layout, SERVER_GROUP_PREFIX, ServerGroup, Settings};
use crate::workspace::{DM_GROUP_ID, FAVORITES_ID, Group, Room, Workspace};
use aaacord_types::{FRIENDS_ID, Id, NOTIFICATIONS_ID, RoomKind, Text, VoiceMember};
use std::collections::{HashMap, HashSet};

/// The call this client is in, which overrides what the gateway says about ourselves.
#[derive(Clone, Copy, Debug)]
pub struct CallState<'a> {
    pub room: &'a str,
    pub muted: bool,
    pub deafened: bool,
    pub speaking: bool,
    /// User ids currently speaking.
    pub speakers: &'a HashSet<Id>,
}

#[derive(Clone, Copy, Debug)]
pub struct SidebarInput<'a> {
    pub workspace: &'a Workspace,
    /// Layout and server groups are read from the workspace's profile.
    pub settings: &'a Settings,
    /// The raw filter box text.
    pub query: &'a str,
    /// Signed in: participants use account avatars instead of generated portraits.
    pub live: bool,
    pub pending_friends: u32,
    pub notifications: u32,
    /// Direct mentions waiting in each room.
    pub pings: Option<&'a HashMap<Id, u32>>,
    pub call: Option<CallState<'a>>,
}

impl SidebarInput<'_> {
    /// What the circle of a room counts: every message in a conversation, but only direct
    /// mentions in a server.
    fn count(&self, room: &Room) -> u32 {
        if room.channel.kind.is_dm() {
            return room.unread;
        }
        let pings = self.pings.and_then(|pings| pings.get(&room.channel.id));
        pings.copied().unwrap_or(0)
    }
}

/// Whether a room has messages worth pointing out.
fn is_unread(layout: &Layout, room: &Room) -> bool {
    let guild = room.channel.guild_id.as_ref();
    room.unread > 0
        && !layout.muted.contains(&room.channel.id)
        && !guild.is_some_and(|guild| layout.muted.contains(guild))
}

impl<'a> SidebarInput<'a> {
    pub fn new(workspace: &'a Workspace, settings: &'a Settings) -> Self {
        Self {
            workspace,
            settings,
            query: "",
            live: false,
            pending_friends: 0,
            notifications: 0,
            pings: None,
            call: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum RowKind {
    Friends,
    Notifications,
    /// A user-made folder of servers. The row id is its `server-group:` section id.
    ServerGroup {
        letter: Text,
        color: u32,
    },
    /// Favorites (`stars`), direct messages (`dm`) or a server.
    Section {
        icon_hash: Text,
        favorite: bool,
        loading: bool,
    },
    Category,
    Channel {
        kind: RoomKind,
    },
    Participant {
        room: Id,
        avatar: Text,
        muted: bool,
        deafened: bool,
        streaming: bool,
        speaking: bool,
    },
}

/// The glyph or picture before the label.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mark {
    Friends,
    Inbox,
    Star,
    Dm,
    Server,
    Hash,
    Voice,
    User,
    Thread,
    /// The generated portrait for the row's label.
    Portrait,
    /// The account avatar of a voice participant.
    Avatar,
    /// Categories have only the disclosure arrow.
    None,
    GroupBadge,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Row {
    pub kind: RowKind,
    /// Section, category, room or member id.
    pub id: Id,
    pub label: Text,
    pub mark: Mark,
    /// `Some` for rows with a disclosure arrow.
    pub expanded: Option<bool>,
    pub count: u32,
    /// Something new here or, for a closed row, inside of it, unless that is muted.
    pub unread: bool,
    pub active: bool,
    pub muted: bool,
    /// A voice channel the signed-in user may see but not join.
    pub locked: bool,
    /// The section this row sits in (a section row's own id).
    pub group_id: Option<Id>,
    pub category_id: Option<Id>,
    /// The server-group dot on a grouped server's row.
    pub group_color: Option<u32>,
}

impl Row {
    fn new(kind: RowKind, id: Id, label: Text, mark: Mark) -> Self {
        Self {
            kind,
            id,
            label,
            mark,
            expanded: None,
            count: 0,
            unread: false,
            active: false,
            muted: false,
            locked: false,
            group_id: None,
            category_id: None,
            group_color: None,
        }
    }

    /// A server's own section row.
    pub fn is_server(&self) -> bool {
        matches!(self.kind, RowKind::Section { .. })
            && !matches!(&*self.id, DM_GROUP_ID | FAVORITES_ID)
    }

    /// The same list entry, whatever its current counts and state.
    pub fn same_entry(&self, other: &Row) -> bool {
        if let (RowKind::Participant { room: a, .. }, RowKind::Participant { room: b, .. }) =
            (&self.kind, &other.kind)
            && a != b
        {
            return false;
        }
        std::mem::discriminant(&self.kind) == std::mem::discriminant(&other.kind)
            && self.id == other.id
            && self.group_id == other.group_id
    }
}

fn fold(c: char) -> char {
    let mut upper = c.to_uppercase();
    match (upper.next(), upper.next()) {
        (Some(one), None) => one,
        _ => c,
    }
}

/// Case-insensitive substring match without allocating per candidate.
struct Query(Vec<char>);

impl Query {
    fn new(raw: &str) -> Self {
        Self(
            raw.trim()
                .trim_start_matches('#')
                .chars()
                .map(fold)
                .collect(),
        )
    }

    fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn matches(&self, value: &str) -> bool {
        self.is_empty()
            || value.char_indices().any(|(at, _)| {
                let mut rest = value[at..].chars().map(fold);
                self.0.iter().all(|&c| rest.next() == Some(c))
            })
    }
}

/// Stable sort by position in `order`; unlisted entries keep their order at the end.
fn sort_by_order<T>(items: &mut [T], order: &[Id], id: impl Fn(&T) -> &str) {
    if order.is_empty() {
        return;
    }
    let mut positions: HashMap<&str, usize> = HashMap::with_capacity(order.len());
    for (at, key) in order.iter().enumerate() {
        positions.entry(key).or_insert(at);
    }
    items.sort_by_key(|item| positions.get(id(item)).copied().unwrap_or(usize::MAX));
}

struct Section<'a> {
    id: Id,
    name: Text,
    icon: Text,
    loaded: bool,
    loading: bool,
    rooms: Vec<&'a Room>,
}

impl<'a> Section<'a> {
    fn of(workspace: &'a Workspace, group: &Group) -> Self {
        Self {
            id: group.id.clone(),
            name: group.name.clone(),
            icon: group.icon.clone(),
            loaded: group.loaded,
            loading: group.loading,
            rooms: group
                .rooms
                .iter()
                .filter_map(|id| workspace.room(id))
                .collect(),
        }
    }
}

fn sections<'a>(workspace: &'a Workspace, layout: &Layout) -> Vec<Section<'a>> {
    let favorites = Section {
        id: FAVORITES_ID.into(),
        name: "Favorites".into(),
        icon: "".into(),
        loaded: true,
        loading: false,
        rooms: if layout.stars.is_empty() {
            Vec::new()
        } else {
            workspace
                .rooms()
                .filter(|r| layout.stars.contains(r.id()))
                .collect()
        },
    };
    let mut servers: Vec<&Group> = workspace
        .groups()
        .iter()
        .filter(|g| &*g.id != DM_GROUP_ID)
        .collect();
    sort_by_order(&mut servers, &layout.server_order, |g| &g.id);
    servers.sort_by_key(|g| !layout.favorite_servers.contains(&g.id));
    std::iter::once(favorites)
        .chain(
            workspace
                .group(DM_GROUP_ID)
                .into_iter()
                .chain(servers)
                .map(|g| Section::of(workspace, g)),
        )
        .collect()
}

/// The order favorites follow: the DM order, then every server's channel order.
fn favorite_order(layout: &Layout) -> Vec<Id> {
    layout
        .dm_order
        .iter()
        .chain(layout.channel_order.values().flatten())
        .cloned()
        .collect()
}

/// Builds the sidebar. Pure and cheap: labels and ids are shared, not copied.
pub fn rows(input: &SidebarInput<'_>) -> Vec<Row> {
    let SidebarInput {
        workspace,
        settings,
        live,
        call,
        ..
    } = *input;
    let default_layout = Layout::default();
    let layout = settings
        .profiles
        .get(&**workspace.id())
        .unwrap_or(&default_layout);
    let query = Query::new(input.query);
    let current = workspace.current_id().map(|id| &**id);
    let mut rows = Vec::new();
    for (id, name, kind, mark, count) in [
        (
            FRIENDS_ID,
            "Friends",
            RowKind::Friends,
            Mark::Friends,
            input.pending_friends,
        ),
        (
            NOTIFICATIONS_ID,
            "Notifications",
            RowKind::Notifications,
            Mark::Inbox,
            input.notifications,
        ),
    ] {
        if query.matches(name) {
            let mut row = Row::new(kind, id.into(), name.into(), mark);
            row.count = count;
            row.active = current == Some(id);
            rows.push(row);
        }
    }
    let category_key: Id = "".into();
    for mut section in sections(workspace, layout) {
        let is_favorites = &*section.id == FAVORITES_ID;
        let is_dm = &*section.id == DM_GROUP_ID;
        let section_matches = query.matches(&section.name);
        if !section_matches {
            section.rooms.retain(|r| {
                query.matches(&r.channel.name)
                    || query.matches(r.channel.category.as_deref().unwrap_or(""))
            });
        }
        if query.is_empty() {
            if is_dm {
                sort_by_order(&mut section.rooms, &layout.dm_order, |r| &r.channel.id);
            } else if is_favorites {
                sort_by_order(&mut section.rooms, &favorite_order(layout), |r| {
                    &r.channel.id
                });
            } else if let Some(order) = layout.channel_order.get(&section.id) {
                sort_by_order(&mut section.rooms, order, |r| &r.channel.id);
            }
        }
        if section.rooms.is_empty() && !section_matches {
            continue;
        }
        let folded = section.loaded && layout.folded.contains(&section.id) && query.is_empty();
        let server = !is_favorites && !is_dm;
        let favorite = server && layout.favorite_servers.contains(&section.id);
        let mark = match () {
            () if is_dm => Mark::Dm,
            () if is_favorites || favorite => Mark::Star,
            () => Mark::Server,
        };
        let label = if section.loading {
            format!("{} …", section.name).into()
        } else {
            section.name.clone()
        };
        let kind = RowKind::Section {
            icon_hash: section.icon.clone(),
            favorite,
            loading: section.loading,
        };
        let mut header = Row::new(kind, section.id.clone(), label, mark);
        header.expanded = Some(!folded && section.loaded);
        if folded {
            header.count = section.rooms.iter().map(|r| input.count(r)).sum();
            header.unread = section.rooms.iter().any(|r| is_unread(layout, r));
        }
        header.muted = layout.muted.contains(&section.id);
        header.group_id = Some(section.id.clone());
        rows.push(header);
        if folded {
            continue;
        }
        let mut category = &category_key;
        for room in section.rooms {
            let channel = &room.channel;
            if let Some(id) = &channel.category_id
                && !is_favorites
            {
                let hidden = query.is_empty() && layout.folded.contains(id);
                if category != id {
                    let name = channel.category.clone().unwrap_or_else(|| "".into());
                    let mut row = Row::new(RowKind::Category, id.clone(), name, Mark::None);
                    row.expanded = Some(!hidden);
                    row.category_id = Some(id.clone());
                    row.group_id = Some(section.id.clone());
                    rows.push(row);
                }
                category = id;
                if hidden {
                    continue;
                }
            }
            let dm = channel.kind.is_dm();
            let mark = if channel.kind.is_voice() {
                Mark::Voice
            } else if channel.kind == RoomKind::Thread {
                Mark::Thread
            } else if dm && settings.dm_avatars {
                if live { Mark::Avatar } else { Mark::Portrait }
            } else if dm {
                Mark::User
            } else {
                Mark::Hash
            };
            let mut row = Row::new(
                RowKind::Channel { kind: channel.kind },
                channel.id.clone(),
                channel.name.clone(),
                mark,
            );
            row.count = input.count(room);
            row.unread = is_unread(layout, room);
            row.active = current == Some(&*channel.id);
            row.muted = layout.muted.contains(&channel.id)
                || channel
                    .guild_id
                    .as_ref()
                    .is_some_and(|g| layout.muted.contains(g));
            row.locked = channel.kind.is_voice() && !channel.access.join;
            row.group_id = Some(section.id.clone());
            row.category_id = channel.category_id.clone();
            rows.push(row);
            if settings.voice_names
                && (channel.kind.is_voice() || room.has_call)
                && query.is_empty()
            {
                let owner = workspace.group(&room.group_id);
                for person in room.listeners.values() {
                    rows.push(participant(
                        workspace,
                        owner,
                        room,
                        person,
                        live,
                        call,
                        &section.id,
                    ));
                }
            }
        }
    }
    order_forum_threads(workspace, &mut rows);
    group_servers(
        input,
        settings.server_groups_of(workspace.id()),
        layout,
        &query,
        rows,
    )
}

fn participant(
    workspace: &Workspace,
    owner: Option<&Group>,
    room: &Room,
    person: &VoiceMember,
    live: bool,
    call: Option<CallState<'_>>,
    section: &Id,
) -> Row {
    let call = call.filter(|c| *c.room == **room.id());
    let ours = call.filter(|_| person.id == *workspace.id());
    let avatar: Text = match person.avatar.as_ref().filter(|a| !a.is_empty()) {
        _ if !live => "".into(),
        Some(avatar) => avatar.clone(),
        None => owner
            .and_then(|g| g.member(&person.id))
            .map_or_else(|| "".into(), |m| m.avatar.clone()),
    };
    let kind = RowKind::Participant {
        room: room.id().clone(),
        avatar,
        muted: ours.map_or(person.muted, |c| c.muted),
        deafened: ours.map_or(person.deafened, |c| c.deafened),
        streaming: person.streaming,
        speaking: ours.map_or_else(
            || call.is_some_and(|c| c.speakers.contains(&person.id)),
            |c| c.speaking,
        ),
    };
    let mark = if live { Mark::Avatar } else { Mark::Portrait };
    let mut row = Row::new(kind, person.id.clone(), person.name.clone(), mark);
    row.group_id = Some(section.clone());
    row
}

/// Threads listed under a forum move to sit directly below it, and the forum gets no
/// category heading of its own.
fn order_forum_threads(workspace: &Workspace, rows: &mut Vec<Row>) {
    let forums: HashSet<(Id, Option<Id>)> = rows
        .iter()
        .filter(|row| matches!(row.kind, RowKind::Channel { kind } if kind.is_forum()))
        .map(|row| (row.id.clone(), row.group_id.clone()))
        .collect();
    if forums.is_empty() {
        return;
    }
    let forum_ids: HashSet<&str> = forums.iter().map(|(id, _)| &**id).collect();
    let mut threads: HashMap<(Id, Option<Id>), Vec<Row>> = HashMap::new();
    let mut rest = Vec::with_capacity(rows.len());
    for row in rows.drain(..) {
        if row.kind == RowKind::Category && forum_ids.contains(&*row.id) {
            continue;
        }
        let parent = matches!(
            row.kind,
            RowKind::Channel {
                kind: RoomKind::Thread
            }
        )
        .then(|| workspace.room(&row.id)?.channel.parent_id.clone())
        .flatten()
        .map(|parent| (parent, row.group_id.clone()))
        .filter(|key| forums.contains(key));
        match parent {
            Some(key) => threads.entry(key).or_default().push(row),
            None => rest.push(row),
        }
    }
    for row in rest {
        let below = matches!(row.kind, RowKind::Channel { kind } if kind.is_forum())
            .then(|| threads.remove(&(row.id.clone(), row.group_id.clone())))
            .flatten();
        rows.push(row);
        rows.extend(below.into_iter().flatten());
    }
}

/// Moves each grouped server, with everything under it, below its group's header.
/// Ungrouped servers follow all groups.
fn group_servers(
    input: &SidebarInput<'_>,
    groups: &[ServerGroup],
    layout: &Layout,
    query: &Query,
    rows: Vec<Row>,
) -> Vec<Row> {
    if groups.is_empty() {
        return rows;
    }
    let mut membership: HashMap<&str, usize> = HashMap::new();
    for (index, group) in groups.iter().enumerate() {
        for server in &group.server_ids {
            membership.entry(server).or_insert(index);
        }
    }
    let mut out = Vec::with_capacity(rows.len() + groups.len());
    let mut grouped: Vec<Vec<Vec<Row>>> = groups.iter().map(|_| Vec::new()).collect();
    let mut ungrouped = Vec::new();
    let mut block: Vec<Row> = Vec::new();
    let mut file = |block: &mut Vec<Row>| {
        if let Some(header) = block.first() {
            match membership.get(&*header.id) {
                Some(&index) => grouped[index].push(std::mem::take(block)),
                None => ungrouped.append(block),
            }
        }
    };
    for row in rows {
        if row.is_server() {
            file(&mut block);
            block.push(row);
        } else if block.is_empty() {
            out.push(row);
        } else {
            block.push(row);
        }
    }
    file(&mut block);
    for (group, blocks) in groups.iter().zip(grouped) {
        let name_matches = !query.is_empty() && query.matches(&group.name);
        if !query.is_empty() && blocks.is_empty() && !name_matches {
            continue;
        }
        let id: Id = format!("{SERVER_GROUP_PREFIX}{}", group.id).into();
        let folded = query.is_empty() && layout.folded.contains(&id);
        let color = ServerGroupPalette::color(&group.color);
        let letter: Text = if group.letter.is_empty() {
            ServerGroup::first_letter(&group.name).into()
        } else {
            group.letter.as_str().into()
        };
        let mut header = Row::new(
            RowKind::ServerGroup { letter, color },
            id,
            group.name.as_str().into(),
            Mark::GroupBadge,
        );
        header.expanded = Some(!folded);
        if folded {
            let workspace = input.workspace;
            let rooms = blocks
                .iter()
                .filter_map(|block| workspace.group(&block[0].id))
                .flat_map(|server| &server.rooms)
                .filter_map(|room| workspace.room(room));
            for room in rooms {
                header.count += input.count(room);
                header.unread |= is_unread(layout, room);
            }
        }
        out.push(header);
        if folded {
            continue;
        }
        for mut block in blocks {
            block[0].group_color = Some(color);
            out.append(&mut block);
        }
    }
    out.append(&mut ungrouped);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn participant_same_entry_requires_matching_room() {
        let mut a = Row::new(
            RowKind::Participant {
                room: "100".into(),
                avatar: "".into(),
                muted: false,
                deafened: false,
                streaming: false,
                speaking: false,
            },
            "42".into(),
            "Alice".into(),
            Mark::Avatar,
        );
        a.group_id = Some("g1".into());
        let mut moved = a.clone();
        moved.kind = RowKind::Participant {
            room: "200".into(),
            avatar: "".into(),
            muted: false,
            deafened: false,
            streaming: false,
            speaking: false,
        };
        assert!(a.same_entry(&a));
        assert!(!a.same_entry(&moved));
    }
}
