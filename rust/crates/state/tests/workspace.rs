//! Tabs, navigation, the recent-room cache, history merging and the demo.

mod common;

use aaacord_state::settings::{Layout, SavedMessage};
use aaacord_state::workspace::{Group, MESSAGE_LIMIT, QueuedSend, Room, Upload, UploadSource};
use aaacord_state::{IndexSet, Workspace};
use aaacord_types::{Channel, FRIENDS_ID, Id, NOTIFICATIONS_ID, Post, RoomKind};
use common::{demo, now};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

fn post(id: u32) -> Post {
    Post::new(
        id.to_string(),
        "44",
        "Aster",
        format!("message {id}"),
        now(),
    )
}

fn message_ids(room: &Room) -> Vec<u32> {
    room.messages
        .iter()
        .map(|p| p.id.parse().unwrap())
        .collect()
}

fn tabs(space: &Workspace) -> Vec<&str> {
    space.tabs().iter().map(|t| &**t).collect()
}

fn current(space: &Workspace) -> &str {
    space.current_id().map_or("", |id| id)
}

fn live(rooms: u32) -> Workspace {
    let mut space = Workspace::new("7", "Aster");
    space.put_group(Group::new("g", "Guild"));
    for i in 0..rooms {
        space.add_channel(
            "g",
            Channel::new(format!("r{i}"), format!("room-{i}"), RoomKind::Text),
        );
    }
    space
}

#[test]
fn demo_matches_the_sample() {
    let (space, _) = demo();
    assert_eq!(&**space.id(), "demo");
    assert_eq!(
        tabs(&space),
        ["studio/pixel-art", "dm/Mika", "dev/graphics"]
    );
    assert_eq!(current(&space), "studio/pixel-art");
    let art = space.current().unwrap();
    assert_eq!(message_ids(art), (1..=12).collect::<Vec<_>>());
    assert_eq!(&*art.label(), "#pixel-art");
    assert_eq!(
        &*art.channel.topic,
        "Sprites, backgrounds and works in progress"
    );
    let reply = &art.messages[9];
    assert_eq!(reply.reply_to.as_deref(), Some("9"));
    assert_eq!(
        reply.quote.as_deref(),
        Some("nico   What resolution is this running at?")
    );
    let picture = &art.messages[6];
    assert!(picture.landscape && picture.at == now() - chrono::TimeDelta::minutes(23));
    assert_eq!(
        picture
            .reactions
            .iter()
            .map(|r| r.count)
            .collect::<Vec<_>>(),
        [8, 5, 2]
    );
    assert_eq!(art.messages.iter().filter(|p| p.landscape).count(), 1);
    assert_eq!(&*space.room("dm/Mika").unwrap().label(), "Mika");
    assert_eq!(
        &*space.room("dm/nico").unwrap().channel.recipients[0].id,
        "nico"
    );
    let general = space.room("studio/general").unwrap();
    assert!(
        general.unread == 3
            && general.messages[0].mentioned_everyone
            && &*general.messages[0].id == "14"
    );
    let graphics = space.room("dev/graphics").unwrap();
    assert_eq!(
        (graphics.unread, &*graphics.messages[0].mentions[0].0),
        (2, "demo")
    );
    // Every other room has one filler message, numbered in sidebar order.
    assert_eq!(&*space.room("dm/Tess").unwrap().messages[0].id, "16");
    assert_eq!(&*space.room("dm/Tess").unwrap().messages[0].author, "Tess");
    assert_eq!(
        &*space.room("studio/announcements").unwrap().messages[0].author,
        "Rowan"
    );
    assert!(space.rooms().all(|r| r.loaded && !r.messages.is_empty()));
    assert_eq!(space.rooms().count(), 4 + 8 + 6 + 4);
    let lounge = space.room("studio/lounge").unwrap();
    assert_eq!(
        lounge.listeners.keys().map(|k| &**k).collect::<Vec<_>>(),
        ["Mika", "Tess", "nico", "Rowan"]
    );
    assert!(lounge.listeners["Tess"].muted && lounge.channel.guild_id.as_deref() == Some("studio"));
    let studio = space.group("studio").unwrap();
    assert_eq!(
        (
            studio.members.len(),
            studio.roles.len(),
            studio.emojis.len()
        ),
        (5, 3, 2)
    );
    assert!(studio.member("pixelbot").unwrap().bot);
}

#[test]
fn tabs_close_and_reopen() {
    let (mut space, mut settings) = demo();
    let layout = settings.profile_mut("demo").clone();
    assert!(space.open(FRIENDS_ID, &layout));
    assert!(space.room(FRIENDS_ID).is_none() && space.tab(FRIENDS_ID).unwrap().is_page());
    assert!(!space.open("nowhere", &layout));
    assert!(space.close(FRIENDS_ID, &layout));
    assert_eq!(current(&space), "dev/graphics", "the neighbor takes over");
    assert!(space.close("dm/Mika", &layout));
    assert_eq!(
        current(&space),
        "dev/graphics",
        "closing another tab keeps the current one"
    );
    assert!(space.reopen(&layout));
    assert_eq!(current(&space), "dm/Mika");
    assert!(space.reopen(&layout));
    assert_eq!(current(&space), FRIENDS_ID);
    assert!(!space.reopen(&layout));
    assert!(space.cycle(1, &layout));
    assert_eq!(current(&space), "studio/pixel-art", "cycling wraps");
    assert!(space.move_tab("studio/pixel-art", 99));
    assert_eq!(space.tabs().last().map(|t| &**t), Some("studio/pixel-art"));
    assert!(!space.move_tab("studio/pixel-art", 1), "stops at the end");
    assert!(!space.move_tab("missing", 1));
    space.close_others("dev/graphics", &layout);
    assert_eq!(tabs(&space), ["dev/graphics"]);
    space.open(NOTIFICATIONS_ID, &layout);
    space.open("fm/hardware", &layout);
    space.close_to_right("dev/graphics", &layout);
    assert_eq!(tabs(&space), ["dev/graphics"]);
}

#[test]
fn navigation_history() {
    let mut space = live(3);
    let layout = Layout::default();
    for id in ["r0", "r1", "r1", "r2"] {
        space.open(id, &layout);
    }
    assert!(space.navigate(-1, &layout) && current(&space) == "r1");
    assert!(space.navigate(-1, &layout) && current(&space) == "r0");
    assert!(!space.navigate(-1, &layout));
    assert!(space.navigate(1, &layout) && current(&space) == "r1");
    space.open("r0", &layout);
    assert!(
        !space.navigate(1, &layout),
        "a new visit drops the forward entries"
    );
}

#[test]
fn only_recent_rooms_stay_loaded() {
    let mut space = live(20);
    let layout = Layout {
        split_room_id: Some("r0".into()),
        split_room_id2: Some("r1".into()),
        ..Default::default()
    };
    for i in 0..20 {
        let id = format!("r{i}");
        let room = space.room_mut(&id).unwrap();
        room.add(post(i));
        room.loaded = true;
        space.open(&id, &layout);
    }
    let loaded: Vec<_> = space
        .rooms()
        .filter(|r| r.loaded)
        .map(|r| r.id().to_string())
        .collect();
    assert_eq!(loaded.len(), 12);
    assert!(
        loaded.contains(&"r0".into()) && loaded.contains(&"r1".into()),
        "split rooms are exempt"
    );
    assert!(!space.is_cached("r2") && space.room("r2").unwrap().messages.is_empty());
    assert!(space.is_cached("r19"));

    let (mut demo, mut settings) = demo();
    let layout = settings.profile_mut("demo").clone();
    for id in demo.rooms().map(|r| r.id().clone()).collect::<Vec<_>>() {
        demo.open(&id, &layout);
    }
    assert!(demo.rooms().all(|r| r.loaded), "the demo keeps everything");
}

#[test]
fn restore_and_remember() {
    let (mut space, mut settings) = demo();
    let layout = settings.profile_mut("demo");
    layout.stars.insert("fm/hardware".into());
    layout
        .bookmarks
        .push(SavedMessage::new("studio/general", "14"));
    space.close("dev/graphics", layout);
    space.remember(true, layout);
    assert_eq!(layout.current.as_deref(), Some("studio/pixel-art"));
    assert_eq!(layout.tabs.len(), 2);
    assert_eq!(
        layout.servers,
        IndexSet::<Id>::from_iter(["studio".into(), "fm".into()])
    );
    space.remember(false, layout);
    assert!(layout.tabs.is_empty() && layout.current.is_none());

    let mut space = live(3);
    let mut layout = Layout {
        tabs: ["r2", "gone", "r2", "r1", "@friends"]
            .map(Id::from)
            .to_vec(),
        current: Some("r1".into()),
        ..Default::default()
    };
    space.restore(true, &layout);
    assert_eq!(tabs(&space), ["r2", "r1", "@friends"]);
    assert_eq!(current(&space), "r1");
    let mut waiting = live(3);
    layout.current = Some("later".into());
    waiting.restore_tabs(&layout.tabs, layout.current.as_deref(), true, &layout);
    assert!(waiting.current_id().is_none() && waiting.tabs().len() == 3);
    let mut fresh = live(3);
    fresh.restore(false, &layout);
    assert_eq!(tabs(&fresh), ["r0"]);
}

#[test]
fn forgetting_a_room_drops_everything_about_it() {
    let mut space = live(3);
    let layout = Layout::default();
    let cancel = Arc::new(AtomicBool::new(false));
    for id in ["r0", "r1", "r2"] {
        space.open(id, &layout);
    }
    space.close("r1", &layout);
    space.open("r1", &layout);
    let room = space.room_mut("r1").unwrap();
    room.add(post(1));
    room.draft = "half".into();
    room.send_cancel = Some(cancel.clone());
    room.send_queue.push_back(QueuedSend::default());
    space.forget("r1");
    let room = space.room("r1").unwrap();
    assert!(room.messages.is_empty() && room.draft.is_empty() && room.send_queue.is_empty());
    assert!(cancel.load(Ordering::Relaxed));
    assert_eq!(tabs(&space), ["r0", "r2"]);
    assert!(space.current_id().is_none() && !space.is_cached("r1"));
    assert!(
        !space.reopen(&layout),
        "a forgotten room cannot be reopened"
    );
    assert!(space.remove_room("r2").is_some());
    assert!(space.room("r2").is_none() && space.group("g").unwrap().rooms.len() == 2);
    assert!(space.remove_group("g").is_some());
    assert_eq!(space.rooms().count(), 0);
    assert!(space.tabs().is_empty());
}

#[test]
fn channel_updates_keep_room_state() {
    let mut space = live(2);
    space.put_group(Group::new("h", "Other"));
    space.room_mut("r0").unwrap().draft = "kept".into();
    assert!(space.add_channel("h", Channel::new("r0", "renamed", RoomKind::Text)));
    let room = space.room("r0").unwrap();
    assert_eq!(
        (room.draft.as_str(), &*room.channel.name, &*room.group_name),
        ("kept", "renamed", "Other")
    );
    assert_eq!(
        (
            space.group("g").unwrap().rooms.len(),
            space.group("h").unwrap().rooms.len()
        ),
        (1, 1)
    );
    space.put_group(Group::new("h", "Renamed"));
    assert_eq!(&*space.room("r0").unwrap().group_name, "Renamed");
    assert!(!space.add_channel("missing", Channel::new("x", "x", RoomKind::Text)));
    assert!(!space.add_channel("g", Channel::new(FRIENDS_ID, "x", RoomKind::Text)));
}

#[test]
fn messages_stay_ordered_unique_and_bounded() {
    let mut room = Room::new(Channel::new("1", "a", RoomKind::Text));
    for id in [10, 9, 100, 11] {
        assert!(room.add(post(id)));
    }
    assert!(!room.add(post(9)) && !room.add(post(100)));
    assert_eq!(message_ids(&room), [9, 10, 11, 100]);
    for id in 101..=2200 {
        room.add(post(id));
    }
    assert_eq!(room.messages.len(), MESSAGE_LIMIT);
    assert!(!room.add(post(1)), "older than a full room");
    assert!(!room.add(post(50)));
    assert_eq!(room.messages.len(), MESSAGE_LIMIT);
    let oldest = message_ids(&room)[0];
    assert_eq!((oldest, *message_ids(&room).last().unwrap()), (201, 2200));
    let mut edited = post(300);
    edited.edited = true;
    assert!(room.update(edited) && room.message("300").unwrap().edited);
    assert!(!room.update(post(1)));
}

#[test]
fn history_pages_merge_around_live_changes() {
    let mut room = Room::new(Channel::new("1", "a", RoomKind::Text));
    for id in [5, 6, 7] {
        room.add(post(id));
    }
    room.at_latest = false;
    room.loading = true;
    let snapshot = room.messages.clone();
    // While the request is in flight: one new message, one edit, one deletion.
    room.add(post(9));
    let mut edited = post(6);
    edited.text = "edited".into();
    room.update(edited);
    room.remove("8");
    room.mark_deleted("7");
    room.merge_history([4, 6, 7, 8].map(post), &snapshot, false);
    assert_eq!(message_ids(&room), [4, 6, 7, 9]);
    assert_eq!(&*room.message("6").unwrap().text, "edited");
    assert!(room.at_latest);

    room.loading = false;
    room.deleted_while_loading = None;
    let snapshot = room.messages.clone();
    room.merge_history([1, 2, 3].map(post), &snapshot, true);
    assert_eq!(message_ids(&room), [1, 2, 3, 4, 6, 7, 9]);

    let mut full = Room::new(Channel::new("1", "a", RoomKind::Text));
    for id in 100..100 + MESSAGE_LIMIT as u32 - 2 {
        full.add(post(id));
    }
    let snapshot = full.messages.clone();
    full.merge_history([1, 2, 3, 4].map(post), &snapshot, true);
    assert_eq!(
        &message_ids(&full)[..3],
        [3, 4, 100],
        "only the newest older messages fit"
    );
}

#[test]
fn drafts_queue_restore_and_edit() {
    let mut room = Room::new(Channel::new("1", "a", RoomKind::Text));
    room.draft = "one".into();
    room.silent = true;
    room.queue_draft(Some("n".into()));
    assert!(room.draft.is_empty() && !room.silent);
    let send = room.send_queue.pop_front().unwrap();
    room.draft = "two".into();
    assert!(!room.restore_draft(send.clone()), "a newer draft wins");
    room.draft.clear();
    assert!(room.restore_draft(send));
    assert!(room.draft == "one" && room.silent && room.send_nonce.as_deref() == Some("n"));
    room.begin_edit(Arc::new(post(1)));
    assert_eq!(room.draft, "message 1");
    room.begin_edit(Arc::new(post(2)));
    room.finish_edit();
    assert_eq!(room.draft, "one");

    let memo = Upload {
        name: "voice-message.ogg".into(),
        description: "".into(),
        spoiler: true,
        size: 3,
        source: UploadSource::Memo {
            data: Arc::from([1u8, 2, 3]),
            seconds: 1.0,
            waveform: Arc::from([0u8]),
        },
    };
    assert_eq!(memo.file_name(), "SPOILER_voice-message.ogg");
    room.uploads = vec![memo.clone()];
    assert!(room.memo_staged() && Upload::validate(&room.uploads).is_ok());
    assert!(Upload::validate(&vec![memo; 11]).is_err());
}

#[test]
fn read_state() {
    let mut space = live(1);
    let mut layout = Layout::default();
    let room = space.room_mut("r0").unwrap();
    for id in [10, 11, 12] {
        room.add(post(id));
    }
    room.channel.last_id = Some("12".into());
    assert_eq!(
        space.mark_read("r0", &mut layout, false, true).as_deref(),
        Some("12")
    );
    assert_eq!(layout.read_through["r0"].as_ref(), "12");
    assert!(space.mark_unread("r0", "11", &mut layout, true));
    assert_eq!(
        (
            space.room("r0").unwrap().unread,
            layout.read_through["r0"].as_ref()
        ),
        (2, "10")
    );
    assert!(space.mark_unread("r0", "10", &mut layout, true));
    assert_eq!(layout.read_through["r0"].as_ref(), "0");

    let room = space.room_mut("r0").unwrap();
    room.unread = 0;
    room.channel.last_id = Some("20".into());
    space.restore_unread("r0", &layout, false);
    assert_eq!(space.room("r0").unwrap().unread, 0);
    space.restore_unread("r0", &layout, true);
    assert_eq!(space.room("r0").unwrap().unread, 1);

    space.room_mut("r0").unwrap().at_latest = false;
    assert_eq!(space.mark_read("r0", &mut layout, false, true), None);
    assert_eq!(
        space.mark_read("r0", &mut layout, true, true).as_deref(),
        Some("20")
    );
    assert_eq!(layout.read_through["r0"].as_ref(), "20");
}

#[test]
fn appending_to_a_full_room_is_cheap() {
    let mut room = Room::new(Channel::new("1", "a", RoomKind::Text));
    let posts: Vec<_> = (0..12_000).map(|i| Arc::new(post(100_000 + i))).collect();
    for p in &posts[..MESSAGE_LIMIT] {
        room.add(p.clone());
    }
    let start = Instant::now();
    for p in &posts[MESSAGE_LIMIT..] {
        room.add(p.clone());
    }
    let elapsed = start.elapsed();
    println!("10,000 appends to a full room: {elapsed:?}");
    assert_eq!(room.messages.len(), MESSAGE_LIMIT);
    assert!(elapsed.as_secs_f64() < 2.0);
}
