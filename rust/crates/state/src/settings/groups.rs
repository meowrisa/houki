//! User-made server folders (`ServerGroup`) and their operations.

use super::wire::{MapValue, stored};
use crate::palette::ServerGroupPalette;
use aaacord_types::{FRIENDS_ID, Id, NOTIFICATIONS_ID};
use std::collections::HashSet;
use std::hash::{BuildHasher, RandomState};
use unicode_segmentation::UnicodeSegmentation;

/// Fold key and sidebar section prefix of a server group.
pub const SERVER_GROUP_PREFIX: &str = "server-group:";

stored! {
    #[derive(Clone, Debug, PartialEq)]
    pub struct ServerGroup {
        "Id" => pub id: Id = "".into(),
        "Name" => pub name: String = String::new(),
        "Letter" => pub letter: String = String::new(),
        "Color" => pub color: String = String::new(),
        "ServerIds" => pub server_ids: Vec<Id> = Vec::new(),
        "Order" => pub order: i32 = 0,
    }
}

/// A `null` group list drops the account; `null` groups inside a list are skipped.
impl MapValue for Vec<ServerGroup> {
    type Stored = Vec<Option<ServerGroup>>;
    fn from_stored(stored: Option<Self::Stored>) -> Option<Self> {
        stored.map(|groups| groups.into_iter().flatten().collect())
    }
}

/// Truncates to at most `max` UTF-16 units without splitting a character.
fn truncate_utf16(text: &mut String, max: usize) {
    let mut units = 0;
    if let Some((end, _)) = text.char_indices().find(|(_, c)| {
        units += c.len_utf16();
        units > max
    }) {
        text.truncate(end);
    }
}

fn upper_invariant(text: &str) -> String {
    text.chars()
        .map(|c| {
            let mut upper = c.to_uppercase();
            match (upper.next(), upper.next()) {
                (Some(one), None) => one,
                _ => c,
            }
        })
        .collect()
}

impl ServerGroup {
    pub const MAX_NAME_LENGTH: usize = 40;

    pub fn clean_id(value: &str) -> String {
        let stripped: String = value.chars().filter(|c| !c.is_control()).collect();
        let mut text = stripped.trim().to_string();
        truncate_utf16(&mut text, 64);
        text
    }

    pub fn clean_name(value: &str) -> String {
        let mut text = String::new();
        let mut space = false;
        for c in value.chars().filter(|c| !c.is_control()) {
            if c.is_whitespace() {
                space = !text.is_empty();
                continue;
            }
            if std::mem::take(&mut space) {
                text.push(' ');
            }
            text.push(c);
        }
        if text.encode_utf16().count() > Self::MAX_NAME_LENGTH {
            truncate_utf16(&mut text, Self::MAX_NAME_LENGTH);
            text.truncate(text.trim_end().len());
        }
        text
    }

    /// Up to two text elements; empty falls back to the name's initial.
    pub fn clean_letter(value: &str, name: &str) -> String {
        let stripped: String = value.chars().filter(|c| !c.is_control()).collect();
        let text = stripped.trim();
        if text.is_empty() {
            return Self::first_letter(name);
        }
        text.graphemes(true).take(2).collect()
    }

    pub fn first_letter(name: &str) -> String {
        Self::clean_name(name)
            .graphemes(true)
            .next()
            .map_or_else(|| "G".into(), upper_invariant)
    }

    /// Orders, cleans and de-duplicates one account's groups. A server belongs to one group.
    pub fn normalize_all(groups: &mut Vec<ServerGroup>) {
        groups.sort_by_key(|group| group.order);
        let mut ids = HashSet::new();
        let mut assigned = HashSet::new();
        let mut order = 0;
        groups.retain_mut(|group| {
            let id: Id = Self::clean_id(&group.id).into();
            if id.is_empty() || !ids.insert(id.clone()) {
                return false;
            }
            group.id = id;
            group.name = Self::clean_name(&group.name);
            if group.name.is_empty() {
                group.name = "Group".into();
            }
            group.letter = Self::clean_letter(&group.letter, &group.name);
            group.color = ServerGroupPalette::normalize(&group.color, order);
            group.server_ids = std::mem::take(&mut group.server_ids)
                .into_iter()
                .filter_map(|value| {
                    let server = value.trim();
                    let reserved =
                        matches!(server, "" | "dm" | "stars" | FRIENDS_ID | NOTIFICATIONS_ID);
                    (!reserved && assigned.insert(Id::from(server))).then(|| Id::from(server))
                })
                .collect();
            group.order = order;
            order += 1;
            true
        });
    }

    /// Fold and sidebar key of this group.
    pub fn section_id(&self) -> String {
        format!("{SERVER_GROUP_PREFIX}{}", self.id)
    }
}

fn renumber(groups: &mut [ServerGroup]) {
    for (order, group) in groups.iter_mut().enumerate() {
        group.order = order as i32;
    }
}

fn find<'a>(groups: &'a mut [ServerGroup], id: &str) -> Option<&'a mut ServerGroup> {
    groups.iter_mut().find(|group| &*group.id == id)
}

/// Creates a group at the end, moving `server` into it. Returns the new group's id.
pub fn create_group(groups: &mut Vec<ServerGroup>, name: &str, server: Option<&str>) -> Id {
    let seed = RandomState::new();
    let id: Id = (0u32..)
        .map(|attempt| Id::from(format!("g{:08x}", seed.hash_one(attempt) as u32)))
        .find(|id| groups.iter().all(|group| group.id != *id))
        .unwrap_or_else(|| "g".into());
    let mut name = ServerGroup::clean_name(name);
    if name.is_empty() {
        name = "Group".into();
    }
    let mut group = ServerGroup {
        id: id.clone(),
        letter: ServerGroup::clean_letter("", &name),
        color: ServerGroupPalette::for_index(groups.len() as i32).into(),
        name,
        order: groups.len() as i32,
        ..Default::default()
    };
    if let Some(server) = server.filter(|s| !s.is_empty()) {
        remove_server(groups, server);
        group.server_ids.push(server.into());
    }
    groups.push(group);
    id
}

/// Moves a server into a group. Returns whether anything changed.
pub fn assign_server(groups: &mut [ServerGroup], server: &str, group: &str) -> bool {
    if !groups.iter().any(|g| &*g.id == group) {
        return false;
    }
    let mut changed = false;
    for other in groups.iter_mut() {
        if &*other.id != group {
            let before = other.server_ids.len();
            other.server_ids.retain(|s| &**s != server);
            changed |= before != other.server_ids.len();
        } else if !other.server_ids.iter().any(|s| &**s == server) {
            other.server_ids.push(server.into());
            changed = true;
        }
    }
    changed
}

/// Takes a server out of every group.
pub fn remove_server(groups: &mut [ServerGroup], server: &str) -> bool {
    let mut removed = false;
    for group in groups {
        let before = group.server_ids.len();
        group.server_ids.retain(|s| &**s != server);
        removed |= before != group.server_ids.len();
    }
    removed
}

/// Swaps a group with its neighbor; `false` at either end.
pub fn move_group(groups: &mut [ServerGroup], id: &str, delta: isize) -> bool {
    let Some(index) = groups.iter().position(|g| &*g.id == id) else {
        return false;
    };
    let Some(target) = index
        .checked_add_signed(delta)
        .filter(|&t| t < groups.len() && t != index)
    else {
        return false;
    };
    groups.swap(index, target);
    renumber(groups);
    true
}

/// Removes a group. The caller also drops [`ServerGroup::section_id`] from the folded set.
pub fn delete_group(groups: &mut Vec<ServerGroup>, id: &str) -> bool {
    let Some(index) = groups.iter().position(|g| &*g.id == id) else {
        return false;
    };
    groups.remove(index);
    renumber(groups);
    true
}

/// Renames a group; a letter that was the old initial follows the new name.
pub fn rename_group(groups: &mut [ServerGroup], id: &str, name: &str) -> bool {
    let name = ServerGroup::clean_name(name);
    let Some(group) = find(groups, id).filter(|_| !name.is_empty()) else {
        return false;
    };
    if group.letter == ServerGroup::first_letter(&group.name) {
        group.letter = ServerGroup::first_letter(&name);
    }
    group.name = name;
    true
}

/// Sets the badge text; rejects control characters and more than two text elements.
pub fn set_group_letter(
    groups: &mut [ServerGroup],
    id: &str,
    letter: &str,
) -> Result<(), &'static str> {
    let letter = letter.trim();
    if letter.chars().any(char::is_control) {
        return Err("Use a letter, number or symbol.");
    }
    if letter.graphemes(true).count() > 2 {
        return Err("Use up to 2 characters or a single symbol.");
    }
    let group = find(groups, id).ok_or("That group no longer exists.")?;
    group.letter = ServerGroup::clean_letter(letter, &group.name);
    Ok(())
}

/// Sets the color from a palette name or a 3- or 6-digit hex value.
pub fn set_group_color(
    groups: &mut [ServerGroup],
    id: &str,
    color: &str,
) -> Result<(), &'static str> {
    let hex = ServerGroupPalette::try_normalize(color)
        .ok_or("Enter a color like #5865F2 or choose a palette color.")?;
    find(groups, id)
        .ok_or("That group no longer exists.")?
        .color = hex;
    Ok(())
}
