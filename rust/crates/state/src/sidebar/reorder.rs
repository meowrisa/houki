//! Drag and "move up/down" rules. Every operation edits the layout only; the caller
//! saves the settings and rebuilds the rows.

use super::{Row, RowKind, sort_by_order};
use crate::settings::{Layout, Settings};
use crate::workspace::{DM_GROUP_ID, FAVORITES_ID, Workspace};
use aaacord_types::Id;

/// Which order a drop changed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Reordered {
    Servers,
    DirectMessages,
    Channels,
}

fn kind_of(row: &Row) -> Option<Reordered> {
    match row.kind {
        RowKind::Section { .. } if row.is_server() => Some(Reordered::Servers),
        RowKind::Channel { kind } if kind.is_dm() => Some(Reordered::DirectMessages),
        RowKind::Channel { .. }
            if row
                .group_id
                .as_deref()
                .is_some_and(|g| !matches!(g, DM_GROUP_ID | FAVORITES_ID)) =>
        {
            Some(Reordered::Channels)
        }
        _ => None,
    }
}

/// Servers move among servers of the same favorite and grouped state, DMs among DMs,
/// channels within their server and category.
pub fn can_reorder(settings: &Settings, workspace: &Workspace, source: &Row, target: &Row) -> bool {
    if source.same_entry(target) {
        return false;
    }
    let Some(kind) = kind_of(source).filter(|k| kind_of(target) == Some(*k)) else {
        return false;
    };
    match kind {
        Reordered::Servers => {
            let groups = settings.server_groups_of(workspace.id());
            let grouped = |row: &Row| groups.iter().any(|g| g.server_ids.contains(&row.id));
            let favorite = |row: &Row| {
                settings
                    .profiles
                    .get(&**workspace.id())
                    .is_some_and(|l| l.favorite_servers.contains(&row.id))
            };
            grouped(source) == grouped(target) && favorite(source) == favorite(target)
        }
        Reordered::DirectMessages => true,
        Reordered::Channels => {
            source.group_id == target.group_id && source.category_id == target.category_id
        }
    }
}

/// Servers in sidebar order: favorites first, then the saved order.
pub fn ordered_servers(workspace: &Workspace, layout: &Layout) -> Vec<Id> {
    let mut ids: Vec<Id> = workspace
        .groups()
        .iter()
        .filter(|g| &*g.id != DM_GROUP_ID)
        .map(|g| g.id.clone())
        .collect();
    sort_by_order(&mut ids, &layout.server_order, |id| id);
    ids.sort_by_key(|id| !layout.favorite_servers.contains(id));
    ids
}

pub fn ordered_dms(workspace: &Workspace, layout: &Layout) -> Vec<Id> {
    let mut ids = workspace
        .group(DM_GROUP_ID)
        .map_or_else(Vec::new, |g| g.rooms.clone());
    sort_by_order(&mut ids, &layout.dm_order, |id| id);
    ids
}

pub fn ordered_channels(workspace: &Workspace, layout: &Layout, group: &str) -> Vec<Id> {
    let mut ids = workspace
        .group(group)
        .map_or_else(Vec::new, |g| g.rooms.clone());
    if let Some(order) = layout.channel_order.get(group) {
        sort_by_order(&mut ids, order, |id| id);
    }
    ids
}

/// Moves `source` before or after `target`; `false` if nothing would move.
fn place(ids: &mut Vec<Id>, source: &str, target: &str, after: bool) -> bool {
    let position = |id: &str| ids.iter().position(|i| &**i == id);
    let (Some(from), Some(to)) = (position(source), position(target)) else {
        return false;
    };
    let mut insert = to + usize::from(after);
    if from < insert {
        insert -= 1;
    }
    if insert == from {
        return false;
    }
    let moved = ids.remove(from);
    ids.insert(insert.min(ids.len()), moved);
    true
}

/// Completes a drag. `None` when the drop is not allowed or changes nothing.
pub fn drop_row(
    settings: &mut Settings,
    workspace: &Workspace,
    source: &Row,
    target: &Row,
    after: bool,
) -> Option<Reordered> {
    if !can_reorder(settings, workspace, source, target) {
        return None;
    }
    let kind = kind_of(source)?;
    let layout = settings.profile_mut(workspace.id());
    let mut ids = match kind {
        Reordered::Servers => ordered_servers(workspace, layout),
        Reordered::DirectMessages => ordered_dms(workspace, layout),
        Reordered::Channels => ordered_channels(workspace, layout, source.group_id.as_deref()?),
    };
    if !place(&mut ids, &source.id, &target.id, after) {
        return None;
    }
    match kind {
        Reordered::Servers => layout.server_order = ids,
        Reordered::DirectMessages => layout.dm_order = ids,
        Reordered::Channels => {
            layout.channel_order.insert(source.group_id.clone()?, ids);
        }
    }
    Some(kind)
}

/// Adds or removes a server from the favorite servers. Returns whether it is now one.
pub fn toggle_favorite_server(layout: &mut Layout, server: &Id) -> bool {
    if matches!(&**server, DM_GROUP_ID | FAVORITES_ID)
        || layout.favorite_servers.shift_remove(server)
    {
        return false;
    }
    layout.favorite_servers.insert(server.clone())
}

fn neighbor(ids: &[Id], id: &str, delta: isize) -> Option<(usize, usize)> {
    let index = ids.iter().position(|i| &**i == id)?;
    let target = index
        .checked_add_signed(delta)
        .filter(|&t| t < ids.len() && t != index)?;
    Some((index, target))
}

/// One step up or down, never across the favorite boundary.
pub fn move_server(workspace: &Workspace, layout: &mut Layout, server: &str, delta: isize) -> bool {
    let mut ids = ordered_servers(workspace, layout);
    let Some((index, target)) = neighbor(&ids, server, delta) else {
        return false;
    };
    if layout.favorite_servers.contains(&ids[index])
        != layout.favorite_servers.contains(&ids[target])
    {
        return false;
    }
    ids.swap(index, target);
    layout.server_order = ids;
    true
}

pub fn move_dm(workspace: &Workspace, layout: &mut Layout, room: &str, delta: isize) -> bool {
    let mut ids = ordered_dms(workspace, layout);
    let Some((index, target)) = neighbor(&ids, room, delta) else {
        return false;
    };
    ids.swap(index, target);
    layout.dm_order = ids;
    true
}

/// Moves a channel past its nearest neighbor in the same category.
pub fn move_channel(workspace: &Workspace, layout: &mut Layout, room: &str, delta: isize) -> bool {
    let Some(source) = workspace.room(room) else {
        return false;
    };
    let group = source
        .channel
        .guild_id
        .as_ref()
        .filter(|g| workspace.group(g).is_some())
        .unwrap_or(&source.group_id)
        .clone();
    if delta == 0 || matches!(&*group, DM_GROUP_ID | FAVORITES_ID) {
        return false;
    }
    let mut ids = ordered_channels(workspace, layout, &group);
    let Some(index) = ids.iter().position(|i| &**i == room) else {
        return false;
    };
    let category = &source.channel.category_id;
    let mut target = index.checked_add_signed(delta);
    while let Some(at) = target.filter(|&t| t < ids.len()) {
        if workspace
            .room(&ids[at])
            .is_some_and(|r| r.channel.category_id == *category)
        {
            ids.swap(index, at);
            layout.channel_order.insert(group, ids);
            return true;
        }
        target = at.checked_add_signed(delta);
    }
    false
}

/// Moves conversations with new activity to the top, keeping the given order.
pub fn promote_dms(workspace: &Workspace, layout: &mut Layout, rooms: &[Id]) -> bool {
    let Some(group) = workspace.group(DM_GROUP_ID) else {
        return false;
    };
    let mut fresh: Vec<Id> = Vec::new();
    for id in rooms {
        if group.rooms.contains(id) && !fresh.contains(id) {
            fresh.push(id.clone());
        }
    }
    let mut order = ordered_dms(workspace, layout);
    if fresh.is_empty() || order.starts_with(&fresh) {
        return false;
    }
    order.retain(|id| !fresh.contains(id));
    order.splice(0..0, fresh);
    layout.dm_order = order;
    true
}
