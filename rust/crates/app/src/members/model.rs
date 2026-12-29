//! What the member pane lists, as plain rows.
//!
//! Demo rooms use the fixed statuses of `SeedDemoPresence`; live sessions feed
//! presence from the gateway roster.

use aaacord_directory::{Status, roster::group_members};
use aaacord_state::{Room, Settings, Workspace};
use aaacord_types::{Id, Member, Role, RoomKind, UserStatus, compare_ids};
use gpui::SharedString;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Person {
    pub id: Id,
    /// The name shown: the nickname when the setting asks.
    pub name: SharedString,
    /// The account name, which picks the drawn portrait.
    pub account: SharedString,
    /// The colour of the highest coloured role; 0 means none.
    pub color: u32,
    pub bot: bool,
    pub status: Status,
    /// Custom status or activity; empty while offline.
    pub activity: SharedString,
    /// The account's picture; see [`crate::face`].
    pub face: Option<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Heading {
        title: SharedString,
        count: usize,
        /// The role's colour; 0 means none.
        color: u32,
        /// The role's emoji icon, if any.
        icon: SharedString,
    },
    Member(Person),
}

/// `SeedDemoPresence`.
fn demo_presence(name: &str) -> (Status, &'static str) {
    match name {
        "Mika" => (Status::Online, "✦  Building tiny worlds"),
        "Tess" => (Status::DoNotDisturb, "🎧  Listening to Rain"),
        "nico" => (Status::Idle, "Playing Factorio"),
        "Rowan" => (Status::Online, ""),
        _ => (Status::Offline, ""),
    }
}

fn presence(space: &Workspace, settings: &Settings, member: &Member) -> (Status, &'static str) {
    if member.id == *space.id() {
        let own = match settings.presence {
            UserStatus::Online => Status::Online,
            UserStatus::Idle => Status::Idle,
            UserStatus::DoNotDisturb => Status::DoNotDisturb,
            UserStatus::Invisible => Status::Offline,
        };
        (own, "")
    } else if space.is_demo() {
        demo_presence(&member.name)
    } else {
        (Status::Offline, "")
    }
}

/// `NameColor`: the highest positioned role that has a colour.
fn name_color(member: &Member, roles: &[Role]) -> u32 {
    roles
        .iter()
        .filter(|role| role.color > 0 && member.roles.contains(&role.id))
        .max_by(|a, b| {
            a.position
                .cmp(&b.position)
                .then_with(|| compare_ids(&b.id, &a.id))
        })
        .map_or(0, |role| role.color)
}

fn person(space: &Workspace, settings: &Settings, member: &Member, roles: &[Role]) -> Row {
    let (status, activity) = presence(space, settings, member);
    let shown = if settings.nicknames {
        member.display()
    } else {
        &member.name
    };
    let name = match (shown.is_empty(), member.display().is_empty()) {
        (false, _) => shown.to_string(),
        (true, false) => member.display().to_string(),
        (true, true) => "Unknown user".into(),
    };
    Row::Member(Person {
        id: member.id.clone(),
        name: name.into(),
        account: member.name.to_string().into(),
        color: name_color(member, roles),
        bot: member.bot,
        status,
        activity: if status.is_online() {
            activity.into()
        } else {
            SharedString::default()
        },
        face: None,
    })
}

/// The pane's rows for `room`, or `None` when the pane is not shown.
pub fn rows(space: &Workspace, room: Option<&Room>, settings: &Settings) -> Option<Vec<Row>> {
    let room = room.filter(|_| settings.show_member_list)?;
    let channel = &room.channel;
    if channel.kind == RoomKind::GroupDm {
        let me = Member {
            id: space.id().clone(),
            name: space.user.clone(),
            ..Member::default()
        };
        let mut people: Vec<&Member> = channel.recipients.iter().chain([&me]).collect();
        people.sort_by_cached_key(|m| m.name.to_uppercase());
        let mut rows = vec![Row::Heading {
            title: "Members".into(),
            count: people.len(),
            color: 0,
            icon: SharedString::default(),
        }];
        rows.extend(people.iter().map(|m| person(space, settings, m, &[])));
        return Some(rows);
    }
    let group = space.group(channel.guild_id.as_deref()?)?;
    // Outside the demo the pane needs the live roster, which is not wired yet.
    if !space.is_demo() || group.members.is_empty() {
        return None;
    }
    let sections = group_members(
        &group.id,
        &group.members,
        &group.roles,
        |id| {
            group
                .member(id)
                .map_or(Status::Offline, |m| presence(space, settings, m).0)
        },
        settings.nicknames,
    );
    let mut rows = Vec::with_capacity(group.members.len() + sections.len());
    for section in sections {
        rows.push(Row::Heading {
            title: section.title.to_string().into(),
            count: section.members.len(),
            color: section.role.map_or(0, |role| role.color),
            icon: section
                .role
                .map(|role| role.unicode_emoji.to_string().into())
                .unwrap_or_default(),
        });
        for member in section.members {
            rows.push(person(space, settings, member, &group.roles));
        }
    }
    Some(rows)
}

/// `ToString("N0")`.
pub fn count_label(count: usize) -> String {
    let digits = count.to_string();
    let mut label = String::with_capacity(digits.len() + digits.len() / 3);
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            label.push(',');
        }
        label.push(digit);
    }
    label
}

/// The text a mention adds to a draft: `<@id>` for a real id, else the name.
pub fn mention(person: &Person) -> String {
    let id: &str = &person.id;
    if (17..=20).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_digit()) {
        format!("<@{id}>")
    } else {
        format!("@{}", person.name)
    }
}

/// The existing direct conversation with this person.
pub fn direct_message(space: &Workspace, person: &Id) -> Option<Id> {
    let dms = space.group(aaacord_state::workspace::DM_GROUP_ID)?;
    dms.rooms
        .iter()
        .filter_map(|id| space.room(id))
        .find(|room| {
            room.channel.kind == RoomKind::Dm
                && room
                    .channel
                    .recipients
                    .first()
                    .is_some_and(|m| m.id == *person)
        })
        .map(|room| room.channel.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::Store;

    fn demo(room: &str, settings: &Settings) -> Option<Vec<Row>> {
        let store = Store::demo(Settings::default(), None);
        let space = store.workspace();
        rows(space, space.room(room), settings)
    }

    fn outline(rows: &[Row]) -> Vec<String> {
        rows.iter()
            .map(|row| match row {
                Row::Heading { title, count, .. } => format!("# {title} {count}"),
                Row::Member(person) => person.name.to_string(),
            })
            .collect()
    }

    #[test]
    fn groups_hoisted_roles_then_offline() {
        let rows = demo("studio/lounge", &Settings::default()).unwrap();
        assert_eq!(
            outline(&rows),
            [
                "# Admin 1",
                "Mika",
                "# Artist 2",
                "nico",
                "Tess",
                "# Member 1",
                "Rowan",
                "# Offline 1",
                "PixelBot"
            ]
        );
        let Row::Heading { color, .. } = &rows[0] else {
            panic!()
        };
        assert_eq!(*color, 0xE67E22);
        let Row::Member(mika) = &rows[1] else {
            panic!()
        };
        assert_eq!((mika.color, mika.status), (0xE67E22, Status::Online));
        assert_eq!(&*mika.activity, "✦  Building tiny worlds");
        let Row::Member(bot) = &rows[8] else { panic!() };
        assert!(bot.bot && bot.activity.is_empty() && !bot.status.is_online());
    }

    #[test]
    fn hidden_by_the_setting_and_in_rooms_without_a_server() {
        let settings = Settings {
            show_member_list: false,
            ..Default::default()
        };
        assert!(demo("studio/lounge", &settings).is_none());
        assert!(demo("dm/Mika", &Settings::default()).is_none());
        assert!(demo("studio/pixel-art", &Settings::default()).is_none());
    }

    #[test]
    fn a_group_message_lists_everyone_and_me_by_name() {
        let store = Store::demo(Settings::default(), None);
        let space = store.workspace();
        let mut room = space.room("dm/Mika").unwrap().clone();
        room.channel.kind = RoomKind::GroupDm;
        let extra = Member {
            id: "zed".into(),
            name: "Zed".into(),
            ..Member::default()
        };
        room.channel.recipients.push(extra);
        let rows = rows(space, Some(&room), &Settings::default()).unwrap();
        assert_eq!(outline(&rows), ["# Members 3", "Local demo", "Mika", "Zed"]);
    }

    #[test]
    fn counts_and_mentions() {
        assert_eq!(count_label(7), "7");
        assert_eq!(count_label(1_234_567), "1,234,567");
        let mut person = Person {
            id: "123456789012345678".into(),
            name: "Ada".into(),
            account: "ada".into(),
            color: 0,
            bot: false,
            status: Status::Online,
            activity: "".into(),
            face: None,
        };
        assert_eq!(mention(&person), "<@123456789012345678>");
        person.id = "ada".into();
        assert_eq!(mention(&person), "@Ada");
    }

    #[test]
    fn the_existing_direct_message_is_found() {
        let store = Store::demo(Settings::default(), None);
        assert_eq!(
            direct_message(store.workspace(), &"mika".into()).as_deref(),
            Some("dm/Mika")
        );
        assert_eq!(direct_message(store.workspace(), &"pixelbot".into()), None);
    }
}
