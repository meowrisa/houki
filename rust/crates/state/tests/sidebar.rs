//! Cases from `ServerGroupChecks`, the sidebar parts of `FeatureChecks`, forum ordering
//! and a timing check.

mod common;

use aaacord_state::Workspace;
use aaacord_state::settings::{ServerGroup, Settings};
use aaacord_state::sidebar::{
    self, CallState, Mark, Reordered, Row, RowKind, SidebarInput, can_reorder, drop_row,
    move_channel, move_dm, move_server, promote_dms, toggle_favorite_server,
};
use aaacord_state::workspace::{Group, Room};
use aaacord_types::{Channel, Id, RoomKind, VoiceMember};
use common::{demo, has, has_label, index, participants, row, rows, search};
use std::collections::HashSet;
use std::time::Instant;

fn group(id: &str, name: &str, color: &str, servers: &[&str], order: i32) -> ServerGroup {
    ServerGroup {
        id: id.into(),
        name: name.into(),
        letter: name[..1].into(),
        color: color.into(),
        server_ids: servers.iter().map(|&s| s.into()).collect(),
        order,
        ..Default::default()
    }
}

fn sections(rows: &[Row]) -> Vec<&str> {
    rows.iter()
        .filter(|r| r.is_server())
        .map(|r| &*r.id)
        .collect()
}

fn dms(rows: &[Row]) -> Vec<&str> {
    rows.iter()
        .filter(|r| matches!(r.kind, RowKind::Channel { kind } if kind.is_dm()))
        .map(|r| &*r.label)
        .collect()
}

#[test]
fn baseline_demo_sidebar() {
    let (space, settings) = demo();
    let rows = rows(&space, &settings);
    let ids: Vec<_> = rows.iter().take(9).map(|r| &*r.id).collect();
    assert_eq!(
        ids,
        [
            "@friends",
            "@notifications",
            "stars",
            "dm",
            "dm/Mika",
            "dm/Tess",
            "dm/nico",
            "dm/Rowan",
            "studio"
        ]
    );
    assert_eq!(sections(&rows), ["studio", "dev", "fm"]);
    let art = row(&rows, "studio/pixel-art");
    assert!(art.active && art.mark == Mark::Hash && art.group_id.as_deref() == Some("studio"));
    assert_eq!(row(&rows, "dm/nico").count, 1);
    assert_eq!(row(&rows, "dm/nico").mark, Mark::Portrait);
    assert_eq!(row(&rows, "studio/lounge").mark, Mark::Voice);
    assert_eq!(
        row(&rows, "studio").count,
        0,
        "open sections do not total unread"
    );
    assert_eq!(row(&rows, "studio").expanded, Some(true));
    let voices = participants(&rows, "studio");
    assert_eq!(voices.len(), 4);
    assert!(
        voices
            .iter()
            .all(|r| r.mark == Mark::Portrait && *r.label == *r.id)
    );
    assert_eq!(
        index(&rows, "studio/lounge") + 1,
        rows.iter().position(|r| r.same_entry(voices[0])).unwrap()
    );
    assert!(
        rows.iter()
            .all(|r| !matches!(r.kind, RowKind::ServerGroup { .. }))
    );
}

#[test]
fn locked_voice_channels_are_marked_but_text_channels_are_not() {
    let mut space = Workspace::new("1", "me");
    let mut group = Group::new("g", "Guild");
    group.loaded = true;
    space.put_group(group);
    for (id, kind, join) in [
        ("voice-locked", RoomKind::Voice, false),
        ("stage-locked", RoomKind::Stage, false),
        ("voice-open", RoomKind::Voice, true),
        ("text-locked", RoomKind::Text, false),
    ] {
        let mut channel = Channel::new(id, id, kind);
        channel.guild_id = Some("g".into());
        channel.access.join = join;
        space.add_channel("g", channel);
    }
    let list = rows(&space, &Settings::default());
    assert!(row(&list, "voice-locked").locked);
    assert!(row(&list, "stage-locked").locked);
    assert!(!row(&list, "voice-open").locked);
    assert!(!row(&list, "text-locked").locked);
}

#[test]
fn counts_and_flags_from_outside() {
    let (space, mut settings) = demo();
    settings.dm_avatars = false;
    settings.profile_mut("demo").muted.insert("studio".into());
    let speakers = HashSet::from([Id::from("nico")]);
    let call = CallState {
        room: "studio/lounge",
        muted: true,
        deafened: true,
        speaking: true,
        speakers: &speakers,
    };
    let rows = sidebar::rows(&SidebarInput {
        pending_friends: 2,
        notifications: 5,
        live: true,
        call: Some(call),
        ..SidebarInput::new(&space, &settings)
    });
    assert_eq!(
        (
            row(&rows, "@friends").count,
            row(&rows, "@notifications").count
        ),
        (2, 5)
    );
    assert_eq!(row(&rows, "dm/nico").mark, Mark::User);
    assert!(row(&rows, "studio").muted && row(&rows, "studio/lounge").muted);
    let voices = participants(&rows, "studio");
    assert!(voices.iter().all(|r| r.mark == Mark::Avatar));
    let state = |name: &str| match &voices.iter().find(|r| &*r.id == name).unwrap().kind {
        RowKind::Participant {
            muted, speaking, ..
        } => (*muted, *speaking),
        _ => unreachable!(),
    };
    assert_eq!(state("nico"), (false, true));
    assert_eq!(state("Tess"), (true, false));
}

#[test]
fn favorites_show_their_voice_participants() {
    let (space, mut settings) = demo();
    assert!(
        settings
            .profile_mut("demo")
            .toggle_star(&"studio/lounge".into())
    );
    let with = rows(&space, &settings);
    let voices = participants(&with, "stars");
    assert_eq!(voices.len(), 4);
    assert!(voices.iter().any(|r| &*r.label == "Mika"
        && matches!(&r.kind, RowKind::Participant { room, .. } if &**room == "studio/lounge")));
    let first = with.iter().position(|r| r.same_entry(voices[0])).unwrap();
    assert!(index(&with, "stars") < first && first < index(&with, "dm"));
    assert!(
        !settings
            .profile_mut("demo")
            .toggle_star(&"studio/lounge".into())
    );
    assert!(participants(&rows(&space, &settings), "stars").is_empty());
}

#[test]
fn server_groups_fold_and_search() {
    let (space, mut settings) = demo();
    settings.server_groups_mut("demo").extend([
        group("creative", "Creative", "#ED4245", &["studio", "fm"], 0),
        group("devs", "Dev", "sky", &[], 1),
    ]);
    settings.normalize_server_groups();
    let open = rows(&space, &settings);
    let header = row(&open, "server-group:creative");
    assert!(
        header.kind
            == RowKind::ServerGroup {
                letter: "C".into(),
                color: 0xED4245
            }
    );
    assert_eq!(
        (header.count, header.expanded, header.mark),
        (0, Some(true), Mark::GroupBadge)
    );
    let order = [
        "server-group:creative",
        "studio",
        "fm",
        "server-group:devs",
        "dev",
    ]
    .map(|id| index(&open, id));
    assert!(order.is_sorted(), "{order:?}");
    assert_eq!(row(&open, "studio").group_color, Some(0xED4245));
    assert_eq!(row(&open, "fm").group_color, Some(0xED4245));
    assert_eq!(row(&open, "dev").group_color, None);
    assert!(
        has_label(&open, "general")
            && !participants(&open, "studio").is_empty()
            && has_label(&open, "Mika")
    );

    let creative: Id = "server-group:creative".into();
    assert!(settings.profile_mut("demo").toggle_folded(&creative));
    let folded = rows(&space, &settings);
    assert_eq!(
        (
            row(&folded, &creative).count,
            row(&folded, &creative).expanded
        ),
        (0, Some(false)),
        "ordinary messages in servers are not counted"
    );
    assert!(row(&folded, &creative).unread);
    assert!(
        !has(&folded, "studio")
            && !has(&folded, "fm")
            && has(&folded, "dev")
            && has(&folded, "server-group:devs")
    );
    // Searching ignores folding.
    let found = search(&space, &settings, "hardware");
    assert!(has(&found, &creative) && has(&found, "fm") && has_label(&found, "hardware"));
    assert!(!has(&found, "studio") && !has(&found, "server-group:devs") && !has(&found, "dev"));
    let found = search(&space, &settings, " Nightshift ");
    assert!(
        has(&found, &creative)
            && has(&found, "studio")
            && !has(&found, "fm")
            && has_label(&found, "pixel-art")
    );
    let found = search(&space, &settings, "#CREATIVE");
    assert!(
        has(&found, &creative)
            && !has(&found, "studio")
            && !has(&found, "fm")
            && !has(&found, "server-group:devs")
    );
    assert!(search(&space, &settings, "zzzz").is_empty());

    assert!(!settings.profile_mut("demo").toggle_folded(&creative));
    settings.profile_mut("demo").toggle_folded(&"studio".into());
    let inner = rows(&space, &settings);
    assert_eq!(
        (row(&inner, "studio").count, row(&inner, "studio").unread),
        (0, true),
        "server folding still works inside a group"
    );
    assert!(!has_label(&inner, "pixel-art") && has(&inner, &creative));
}

#[test]
fn circles_count_direct_mentions_and_conversations() {
    let (space, mut settings) = demo();
    let room = "studio/general";
    assert!(space.room(room).unwrap().unread > 0);
    let pings = [(Id::from(room), 2)].into();
    let build = |settings: &Settings| {
        sidebar::rows(&SidebarInput {
            pings: Some(&pings),
            ..SidebarInput::new(&space, settings)
        })
    };
    let open = build(&settings);
    assert_eq!(row(&open, room).count, 2);
    assert!(row(&open, room).unread);
    assert_eq!(row(&open, "dm/nico").count, 1);
    assert_eq!(
        (row(&open, "studio").count, row(&open, "studio").unread),
        (0, false)
    );

    settings.profile_mut("demo").toggle_folded(&"studio".into());
    let folded = build(&settings);
    assert_eq!(
        (row(&folded, "studio").count, row(&folded, "studio").unread),
        (2, true)
    );

    // A muted server still counts mentions but is not pointed out for anything else.
    let layout = settings.profile_mut("demo");
    layout
        .muted
        .extend(["studio".into(), "studio/general".into()]);
    layout.toggle_folded(&"studio".into());
    let muted = build(&settings);
    assert_eq!(
        (row(&muted, room).count, row(&muted, room).unread),
        (2, false)
    );
}

#[test]
fn groups_tolerate_deleted_servers() {
    let (mut space, mut settings) = demo();
    settings.server_groups_mut("demo").push(group(
        "mixed",
        "Mixed",
        "#5865F2",
        &["studio", "ghost"],
        0,
    ));
    assert!(!has(&rows(&space, &settings), "ghost"));
    space.remove_group("studio");
    let after = rows(&space, &settings);
    assert_eq!(row(&after, "server-group:mixed").count, 0);
    assert!(!has(&after, "studio") && has(&after, "dev") && has(&after, "fm"));
}

#[test]
fn reordering_and_its_boundaries() {
    let (mut space, mut settings) = demo();
    let before = rows(&space, &settings);
    let pick = |rows: &[Row], id: &str| row(rows, id).clone();
    let [studio, dev, fm] = ["studio", "dev", "fm"].map(|id| pick(&before, id));
    assert!(can_reorder(&settings, &space, &studio, &fm));
    assert!(!can_reorder(&settings, &space, &studio, &studio));
    assert_eq!(
        drop_row(&mut settings, &space, &studio, &dev, false),
        None,
        "no movement"
    );
    assert_eq!(
        drop_row(&mut settings, &space, &studio, &fm, true),
        Some(Reordered::Servers)
    );
    assert_eq!(sections(&rows(&space, &settings)), ["dev", "fm", "studio"]);

    assert!(toggle_favorite_server(
        settings.profile_mut("demo"),
        &"dev".into()
    ));
    let now = rows(&space, &settings);
    assert_eq!(row(&now, "dev").mark, Mark::Star);
    let (dev_row, studio_row) = (pick(&now, "dev"), pick(&now, "studio"));
    assert!(
        !can_reorder(&settings, &space, &dev_row, &studio_row),
        "favorite boundary"
    );
    assert_eq!(
        drop_row(&mut settings, &space, &dev_row, &studio_row, false),
        None
    );
    let layout = settings.profile_mut("demo");
    assert!(!move_server(&space, layout, "dev", 1) && !move_server(&space, layout, "fm", -1));
    assert!(move_server(&space, layout, "fm", 1) && !move_server(&space, layout, "fm", 1));
    assert_eq!(sections(&rows(&space, &settings)), ["dev", "studio", "fm"]);

    let now = rows(&space, &settings);
    let (mika, tess) = (pick(&now, "dm/Mika"), pick(&now, "dm/Tess"));
    assert_eq!(
        drop_row(&mut settings, &space, &mika, &tess, true),
        Some(Reordered::DirectMessages)
    );
    assert_eq!(
        dms(&rows(&space, &settings)),
        ["Tess", "Mika", "nico", "Rowan"]
    );
    let layout = settings.profile_mut("demo");
    assert!(!move_dm(&space, layout, "dm/Tess", -1) && !move_dm(&space, layout, "dm/Rowan", 1));
    assert!(move_dm(&space, layout, "dm/Rowan", -1));
    assert_eq!(
        dms(&rows(&space, &settings)),
        ["Tess", "Mika", "Rowan", "nico"]
    );

    let now = rows(&space, &settings);
    let (lounge, general) = (pick(&now, "studio/lounge"), pick(&now, "studio/general"));
    assert!(
        !can_reorder(&settings, &space, &lounge, &pick(&now, "dev/rust")),
        "other server"
    );
    assert!(!can_reorder(&settings, &space, &lounge, &mika));
    assert_eq!(
        drop_row(&mut settings, &space, &lounge, &general, false),
        Some(Reordered::Channels)
    );
    let order = &settings.profiles["demo"].channel_order["studio"];
    let at = |id: &str| order.iter().position(|i| &**i == id).unwrap();
    assert_eq!(at("studio/lounge") + 1, at("studio/general"));

    let mut categories = Group::new("cat", "Category Guild");
    categories.loaded = true;
    space.put_group(categories);
    for (id, category) in [("c1", "A"), ("c2", "A"), ("c3", "B"), ("c4", "A")] {
        let mut channel = Channel::new(id, id, RoomKind::Text);
        channel.guild_id = Some("cat".into());
        channel.category_id = Some(format!("cat{category}").into());
        channel.category = Some(category.into());
        space.add_channel("cat", channel);
    }
    let now = rows(&space, &settings);
    let [one, two, three] = ["c1", "c2", "c3"].map(|id| pick(&now, id));
    assert!(
        can_reorder(&settings, &space, &one, &two) && !can_reorder(&settings, &space, &one, &three)
    );
    assert_eq!(
        drop_row(&mut settings, &space, &one, &two, true),
        Some(Reordered::Channels)
    );
    let order = |s: &Settings| {
        s.profiles["demo"].channel_order["cat"]
            .iter()
            .map(|i| i.to_string())
            .collect::<Vec<_>>()
    };
    assert_eq!(order(&settings), ["c2", "c1", "c3", "c4"]);
    let layout = settings.profile_mut("demo");
    assert!(
        move_channel(&space, layout, "c4", -1),
        "skips the other category"
    );
    assert_eq!(order(&settings), ["c2", "c4", "c3", "c1"]);
    let layout = settings.profile_mut("demo");
    assert!(!move_channel(&space, layout, "c2", -1) && !move_channel(&space, layout, "c3", 1));
    assert!(!move_channel(&space, layout, "c1", 0) && !move_channel(&space, layout, "dm/Mika", 1));
}

#[test]
fn grouped_and_ungrouped_servers_do_not_trade_places() {
    let (space, mut settings) = demo();
    settings
        .server_groups_mut("demo")
        .push(group("g", "G", "mint", &["fm"], 0));
    let rows = rows(&space, &settings);
    let pick = |id: &str| row(&rows, id);
    assert!(!can_reorder(&settings, &space, pick("fm"), pick("studio")));
    assert!(can_reorder(&settings, &space, pick("studio"), pick("dev")));
    assert!(!can_reorder(
        &settings,
        &space,
        pick("server-group:g"),
        pick("dev")
    ));
}

#[test]
fn incoming_direct_messages_move_to_the_top() {
    let (space, mut settings) = demo();
    let layout = settings.profile_mut("demo");
    assert!(
        !promote_dms(&space, layout, &["dm/Mika".into()]),
        "already on top"
    );
    assert!(promote_dms(&space, layout, &["dm/Rowan".into()]));
    assert_eq!(layout.dm_order[0].as_ref(), "dm/Rowan");
    assert!(!promote_dms(&space, layout, &["dm/Rowan".into()]));
    assert!(!promote_dms(&space, layout, &["studio/general".into()]));
    assert_eq!(
        dms(&rows(&space, &settings)),
        ["Rowan", "Mika", "Tess", "nico"]
    );
}

#[test]
fn categories_fold_and_forum_posts_sit_under_their_forum() {
    let mut space = Workspace::new("1", "me");
    space.put_group(Group::new("g", "Guild"));
    let mut add = |id: &str, kind, parent: Option<&str>, category: Option<&str>| {
        let mut channel = Channel::new(id, id, kind);
        channel.guild_id = Some("g".into());
        channel.parent_id = parent.map(Into::into);
        channel.category_id = category.map(Into::into);
        channel.category = category.map(Into::into);
        space.add_channel("g", channel);
    };
    add("general", RoomKind::Text, None, Some("talk"));
    add("help", RoomKind::Forum, None, Some("talk"));
    add("side", RoomKind::Text, None, Some("talk"));
    add("post-a", RoomKind::Thread, Some("help"), Some("help"));
    add("reply", RoomKind::Thread, Some("general"), None);
    add("post-b", RoomKind::Thread, Some("help"), None);
    let mut settings = Settings::default();
    let list = rows(&space, &settings);
    let ids: Vec<_> = list.iter().skip(3).map(|r| &*r.id).collect();
    assert_eq!(
        ids,
        [
            "g", "talk", "general", "help", "post-a", "post-b", "side", "reply"
        ]
    );
    assert_eq!(row(&list, "post-a").mark, Mark::Thread);
    assert_eq!(row(&list, "talk").kind, RowKind::Category);
    settings.profile_mut("1").toggle_folded(&"talk".into());
    let folded = rows(&space, &settings);
    assert_eq!(row(&folded, "talk").expanded, Some(false));
    assert!(!has(&folded, "general") && has(&folded, "reply"));
    assert!(has(&search(&space, &settings, "gener"), "general"));
    assert!(
        has(&search(&space, &settings, "talk"), "side"),
        "category names match too"
    );
}

#[test]
fn unloaded_and_loading_servers() {
    let mut space = Workspace::new("1", "me");
    let mut group = Group::new("g", "Guild");
    group.loaded = false;
    group.loading = true;
    space.put_group(group);
    let rows = rows(&space, &Settings::default());
    let header = row(&rows, "g");
    assert_eq!((&*header.label, header.expanded), ("Guild …", Some(false)));
}

#[test]
fn a_large_account_builds_quickly() {
    let mut space = Workspace::new("1", "me");
    let mut settings = Settings::default();
    for g in 0..100 {
        let id = format!("guild-{g}");
        space.put_group(Group::new(id.as_str(), format!("Guild {g}")));
        for c in 0..50 {
            let kind = match c % 10 {
                0 => RoomKind::Voice,
                1 => RoomKind::Forum,
                2 => RoomKind::Thread,
                _ => RoomKind::Text,
            };
            let mut channel = Channel::new(format!("{g}-{c}"), format!("channel-{c}"), kind);
            channel.guild_id = Some(id.as_str().into());
            channel.parent_id = (kind == RoomKind::Thread).then(|| format!("{g}-1").into());
            channel.category_id = Some(format!("cat-{g}-{}", c / 10).into());
            let mut room = Room::new(channel);
            room.unread = 1;
            if c == 0 {
                room.listeners.insert(
                    "u".into(),
                    VoiceMember {
                        id: "u".into(),
                        name: "U".into(),
                        ..Default::default()
                    },
                );
            }
            space.add_room(&id, room);
        }
    }
    let layout = settings.profile_mut("1");
    layout.stars = (0..100).map(|g| format!("{g}-5").into()).collect();
    layout.server_order = (0..100)
        .rev()
        .map(|g| format!("guild-{g}").into())
        .collect();
    layout.channel_order = (0..100)
        .map(|g| {
            (
                format!("guild-{g}").into(),
                (0..50).rev().map(|c| format!("{g}-{c}").into()).collect(),
            )
        })
        .collect();
    let servers: Vec<Id> = (0..50).map(|g| format!("guild-{g}").into()).collect();
    settings.server_groups_mut("1").push(ServerGroup {
        id: "a".into(),
        name: "A".into(),
        server_ids: servers,
        ..Default::default()
    });
    for query in ["", "channel-4"] {
        let start = Instant::now();
        let mut count = 0;
        for _ in 0..20 {
            count = search(&space, &settings, query).len();
        }
        let each = start.elapsed() / 20;
        println!("sidebar with query {query:?}: {count} rows in {each:?}");
        assert!(count > 500);
        assert!(each.as_millis() < 100, "{each:?}");
    }
}
