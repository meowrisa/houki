//! Relationships, DM titles and order, presence, typing and voice names.

mod common;

use aaacord_directory::UserCache;
use aaacord_directory::dms::{self, DirectRooms};
use aaacord_directory::presence::*;
use aaacord_directory::relationships::{self, Relationships};
use aaacord_directory::typing::{TYPING_TTL, Typing, typing_name};
use aaacord_directory::voice::VoiceIndex;
use aaacord_types::{Id, RelationshipKind};
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn users(rows: &[(&str, &str, &str)]) -> UserCache {
    let mut cache = UserCache::default();
    for (id, name, handle) in rows {
        cache.insert(&json!({"id": id, "global_name": name, "username": handle}));
    }
    cache
}

fn rooms(data: Value, known: &UserCache) -> DirectRooms {
    let mut rooms = DirectRooms::default();
    rooms.merge(&[data], "41", known);
    rooms
}

fn user_change(rooms: &mut DirectRooms, channel: &str, user: Value, added: bool, nick: &str) {
    let event = if added {
        "CHANNEL_RECIPIENT_ADD"
    } else {
        "CHANNEL_RECIPIENT_REMOVE"
    };
    rooms.apply(
        event,
        &json!({"channel_id": channel, "user": user, "nick": nick}),
        "41",
        &UserCache::default(),
    );
}

#[test]
fn group_dm_titles_follow_recipients_and_nicks() {
    let known = users(&[("50", "Ash", "ash"), ("51", "Lin", "lin")]);
    let mut dm = rooms(
        json!({"id": "31", "type": 3, "recipient_ids": ["41", "50", "51"]}),
        &known,
    );
    let room = &dm.all()[0];
    assert_eq!(
        (&*room.channel.name, room.channel.recipients.len()),
        ("Ash, Lin", 2)
    );
    assert!(room.peer().is_none() && room.channel.access.stream && room.channel.access.send);
    user_change(&mut dm, "31", json!({"id": "51"}), false, "");
    assert_eq!(&*dm.all()[0].channel.name, "Ash");

    let mut dm = rooms(
        json!({"id": "32", "type": 3, "recipient_ids": ["41", "50"], "nicks": [{"id": "50", "nick": "Ashley"}]}),
        &known,
    );
    assert_eq!(&*dm.all()[0].channel.name, "Ashley");
    user_change(
        &mut dm,
        "32",
        json!({"id": "51", "username": "lin"}),
        true,
        "Linny",
    );
    assert_eq!(&*dm.all()[0].channel.name, "Ashley, Linny");
    assert_eq!(&*dm.all()[0].channel.topic, "3 members");
    user_change(&mut dm, "32", json!({"id": "41"}), false, "");
    assert!(dm.all().is_empty(), "self removal closes the group");
}

#[test]
fn self_dms_empty_groups_and_names() {
    let known = users(&[("41", "Aster", "aster")]);
    let dm = rooms(
        json!({"id": "33", "type": 1, "recipient_ids": ["41"]}),
        &known,
    );
    assert_eq!(&*dm.all()[0].channel.name, "Aster");
    let dm = rooms(json!({"id": "34", "type": 3, "recipients": []}), &known);
    assert_eq!(&*dm.all()[0].channel.name, "Group DM");
    let dm = rooms(json!({"id": "35", "type": 1}), &known);
    assert_eq!(&*dm.all()[0].channel.name, "35");
    let dm = rooms(
        json!({"id": "36", "type": 1, "recipients": [{"id": "9", "username": "nine"}]}),
        &known,
    );
    assert_eq!(&*dm.all()[0].channel.name, "nine");
    assert_eq!(&*dm.all()[0].peer().unwrap().id, "9");
}

#[test]
fn promotion_moves_conversations_to_the_front_once() {
    let mut list = DirectRooms::default();
    let channels: Vec<Value> = ["1", "2", "3", "4"]
        .iter()
        .map(|id| json!({"id": id, "type": 1}))
        .collect();
    list.merge(&channels, "41", &UserCache::default());
    let ids = |values: &[&str]| -> Vec<Id> { values.iter().map(|v| (*v).into()).collect() };
    let mut saved = ids(&["3", "1"]);
    let order: Vec<&str> = dms::ordered(list.all(), &saved)
        .iter()
        .map(|r| &*r.channel.id)
        .collect();
    assert_eq!(order, ["3", "1", "2", "4"]);
    assert!(
        !dms::promote(&mut saved, list.all(), &ids(&["3"])),
        "already on top"
    );
    assert!(!dms::promote(&mut saved, list.all(), &ids(&["99"])));
    assert!(dms::promote(&mut saved, list.all(), &ids(&["4", "2"])));
    assert_eq!(saved, ids(&["4", "2", "3", "1"]));
}

#[test]
fn relationship_events_and_friend_lists() {
    let cache = UserCache::default();
    let mut friends = Relationships::default();
    let row = |id: &str, kind: i32, name: &str| json!({"id": id, "type": kind, "user": {"id": id, "username": name.to_lowercase(), "global_name": name}});
    friends.replace(
        &[
            row("1", 1, "zed"),
            row("2", 1, "Amy"),
            row("3", 1, "bo"),
            row("4", 2, "Blocked"),
            row("5", 3, "In"),
            row("6", 4, "Out"),
            json!({"type": 1}),
        ],
        &cache,
    );
    assert_eq!(friends.all().len(), 6);
    let status = |id: &str| match id {
        "1" => Status::Online,
        "2" => Status::DoNotDisturb,
        _ => Status::Invisible,
    };
    let names = |list: Vec<&aaacord_types::Relationship>| -> Vec<String> {
        list.iter()
            .map(|r| relationships::name(r).to_string())
            .collect()
    };
    assert_eq!(names(friends.friends(status)), ["zed", "Amy", "bo"]);
    assert_eq!(names(friends.online_friends(status)), ["zed", "Amy"]);
    assert_eq!(
        names(friends.friends(|_| Status::Offline)),
        ["Amy", "bo", "zed"]
    );
    assert_eq!(
        (
            friends.incoming().len(),
            friends.outgoing().len(),
            friends.blocked().len()
        ),
        (1, 1, 1)
    );
    assert_eq!(friends.pending_count(), 1);

    assert!(friends.apply(
        "RELATIONSHIP_UPDATE",
        &json!({"id": "5", "type": 1}),
        &cache
    ));
    let accepted = friends.get("5").unwrap();
    assert!(accepted.kind == RelationshipKind::Friend && &*accepted.user.name == "In");
    assert!(friends.apply("RELATIONSHIP_ADD", &row("7", 3, "New"), &cache));
    assert!(friends.apply(
        "RELATIONSHIP_REMOVE",
        &json!({"id": "7", "type": 3}),
        &cache
    ));
    assert!(!friends.apply("RELATIONSHIP_REMOVE", &json!({"id": "7"}), &cache));
    assert!(!friends.apply("RELATIONSHIP_NOPE", &json!({"id": "1"}), &cache));
    let spam = relationships::parse_relationship(
        &json!({"id": "8", "type": 3, "is_spam_request": true, "stranger_request": true,
            "note": "hi", "since": "2026-12-01T00:00:00Z",
            "user": {"id": "8", "username": "s", "public_flags": 64,
                "primary_guild": {"identity_enabled": true, "tag": "AB", "identity_guild_id": "9", "badge": "b"}}}),
        &cache,
    )
    .unwrap();
    assert!(spam.spam && spam.stranger && spam.since.is_some());
    assert_eq!(
        (&*spam.user.tag, &*spam.user.tag_guild_id, spam.user.flags),
        ("AB", "9", 64)
    );
}

#[test]
fn presence_parses_activities_and_clears_them_offline() {
    let mut store = PresenceStore::default();
    let online = json!({"user": {"id": "45"}, "status": "online",
    "client_status": {"mobile": "idle", "desktop": "online", "web": "offline", "embedded": "online"},
    "activities": [
        {"type": 4, "state": "Busy", "emoji": {"name": "wave", "id": "12", "animated": true}},
        {"type": 2, "name": "Spotify", "details": "Song", "timestamps": {"start": 1000, "end": 2000},
         "assets": {"large_image": "spotify:abc"}},
        {"type": 0, "name": "a"}, {"type": 0, "name": "b"}, {"type": 0, "name": "c"}, {"type": 0, "name": "d"}
    ]});
    store.apply(&online, None).unwrap();
    let presence = store.get("45").unwrap();
    assert_eq!(&*presence.custom, "<a:wave:12> Busy");
    assert_eq!(presence.activities.len(), 4);
    assert_eq!(presence.platforms, [Platform::Desktop, Platform::Mobile]);
    let song = &presence.activities[0];
    assert_eq!(
        (song.verb(), &**song.title(), song.start, song.end),
        ("Listening to", "Song", Some(1000), Some(2000))
    );
    // A status-only update keeps activities.
    store.apply(&json!({"user_id": "45", "status": "idle"}), None);
    assert_eq!(store.get("45").unwrap().activities.len(), 4);
    store.apply(
        &json!({"user_id": "45", "status": "invisible",
        "activities": [{"type": 4, "state": "Hidden"}]}),
        None,
    );
    let gone = store.get("45").unwrap();
    assert!(gone.custom.is_empty() && gone.activities.is_empty() && gone.platforms.is_empty());
    assert!(!gone.status.is_online());
    assert!(store.apply(&json!({"user_id": "45"}), None).is_none());
    assert!(store.apply(&json!({"status": "online"}), None).is_none());
    assert_eq!(
        &*store
            .apply(&json!({"status": "online"}), Some("9"))
            .unwrap()
            .user,
        "9"
    );
}

#[test]
fn presence_is_bounded_and_evicts_the_oldest_whole_entry() {
    let mut store = PresenceStore::default();
    let online = |id: usize| {
        json!({"user_id": id.to_string(), "status": "online",
        "activities": [{"type": 0, "name": "x"}]})
    };
    for i in 0..PRESENCE_LIMIT {
        assert!(store.apply(&online(i), None).unwrap().evicted.is_none());
    }
    // Updating a known user evicts nothing.
    assert!(store.apply(&online(0), None).unwrap().evicted.is_none());
    let change = store.apply(&online(PRESENCE_LIMIT), None).unwrap();
    assert_eq!(change.evicted.as_deref(), Some("0"));
    assert!(store.get("0").is_none() && store.len() == PRESENCE_LIMIT);
}

#[test]
fn activity_images_accept_only_known_shapes() {
    let ok = |image, app| activity_image(image, app);
    assert_eq!(
        ok("spotify:ab12", "").as_deref(),
        Some("https://i.scdn.co/image/ab12")
    );
    assert_eq!(
        ok("mp:external/x/https/y.png", "").as_deref(),
        Some("https://media.discordapp.net/external/x/https/y.png")
    );
    assert_eq!(
        ok("mp:app-assets/12/a_b", "").as_deref(),
        Some("https://cdn.discordapp.com/app-assets/12/a_b.png")
    );
    assert_eq!(
        ok("key", "34").as_deref(),
        Some("https://cdn.discordapp.com/app-assets/34/key.png")
    );
    for (image, app) in [
        ("", "1"),
        ("spotify:a/b", ""),
        ("mp:external/a?b", ""),
        ("mp:external/a b", ""),
        ("../x", "1"),
        ("key", "abc"),
        ("https://evil.example/x", "1"),
    ] {
        assert_eq!(ok(image, app), None, "{image}");
    }
}

#[test]
fn typing_expires_and_follows_open_channels() {
    let now = Instant::now();
    let mut typing = Typing::default();
    let data =
        json!({"member": {"nick": "Oliver", "user": {"username": "otto", "global_name": "Otto"}}});
    assert_eq!(typing_name(&data, true).as_deref(), Some("Oliver"));
    assert_eq!(typing_name(&data, false).as_deref(), Some("Otto"));
    assert_eq!(typing_name(&json!({}), true), None);
    typing.start("201", "45", "Oliver".into(), now);
    assert_eq!(
        typing.line("201", now).as_deref(),
        Some("Oliver is typing…")
    );
    typing.start("201", "46", "Nadia".into(), now + Duration::from_secs(5));
    assert_eq!(
        typing.line("201", now + Duration::from_secs(5)).as_deref(),
        Some("Oliver and Nadia are typing…")
    );
    assert_eq!(typing.next_expiry(), Some(now + TYPING_TTL));
    assert_eq!(
        typing.line("201", now + TYPING_TTL).as_deref(),
        Some("Nadia is typing…")
    );
    assert_eq!(
        typing.until("201"),
        Some(now + Duration::from_secs(5) + TYPING_TTL)
    );
    assert_eq!(typing.sweep(now + TYPING_TTL, |_| true), ["201".into()]);
    assert!(typing.end("201", "46") && !typing.end("201", "46"));
    for id in ["1", "2", "3"] {
        typing.start("5", id, id.into(), now);
    }
    assert_eq!(
        typing.line("5", now).as_deref(),
        Some("Several people are typing…")
    );
    // Each room is named once, whichever room is in front.
    typing.start("6", "1", "1".into(), now);
    assert_eq!(
        typing.sweep(now + TYPING_TTL, |_| true),
        ["5".into(), "6".into()]
    );
    typing.start("5", "1", "1".into(), now);
    typing.start("6", "1", "1".into(), now);
    assert_eq!(typing.sweep(now, |channel| channel != "5"), ["5".into()]);
    assert_eq!(typing.clear(), ["6".into()]);
    assert!(typing.next_expiry().is_none());
}

#[test]
fn voice_index_keeps_order_and_scopes_by_guild() {
    let mut voice = VoiceIndex::default();
    let state = |user: &str, channel: Value| json!({"user_id": user, "channel_id": channel});
    voice.apply(Some("1"), &state("a", json!("10")));
    voice.apply(Some("1"), &state("b", json!("10")));
    voice.apply(
        Some("1"),
        &json!({"user_id": "a", "channel_id": "10", "mute": true}),
    );
    assert_eq!(
        voice
            .states("10")
            .iter()
            .map(|s| (&*s.user_id, s.muted))
            .collect::<Vec<_>>(),
        [("a", true), ("b", false)]
    );
    voice.apply(Some("2"), &state("a", json!("20")));
    let moved = voice.apply(Some("1"), &state("a", json!("11"))).unwrap();
    assert_eq!(
        (moved.from.as_deref(), moved.to.as_deref()),
        (Some("10"), Some("11"))
    );
    assert_eq!(voice.channel_of(Some("2"), "a").map(|c| &**c), Some("20"));
    voice.clear_guild(Some("1"));
    assert!(voice.states("10").is_empty() && voice.states("11").is_empty());
    assert_eq!(voice.states("20").len(), 1);
    assert!(voice.remove(Some("2"), "a") && !voice.remove(Some("2"), "a"));
    assert!(voice.apply(None, &state("z", Value::Null)).is_none());
}

#[test]
fn parse_activities_reads_rich_presence_fields_and_tolerates_wrong_types() {
    let payload = json!({"activities": [
        {
            "type": 0,
            "name": "Rocket League",
            "application_id": "379286085710381999",
            "session_id": "sess_abc-123",
            "sync_id": "track42",
            "flags": 3,
            "timestamps": {"start": "1695164482423", "end": "1695164582423"},
            "party": {"id": "party-1", "size": [2, 4]},
            "buttons": ["Join Discord", 123, "", "Watch", "Third"]
        },
        {
            "type": 2,
            "name": "BadTypes",
            "session_id": 999,
            "flags": "48",
            "timestamps": {"start": "not-a-num", "end": 5000},
            "party": {"id": false, "size": [0, 4]},
            "buttons": "not-an-array"
        },
        {
            "type": 0,
            "name": "ZeroMax",
            "party": {"id": "p2", "size": [2, 0]}
        },
        {
            "type": 0,
            "name": "ShortSize",
            "party": {"id": "p3", "size": [2]}
        },
        {
            "type": 0,
            "name": "DroppedFifth"
        }
    ]});
    let list = parse_activities(&payload);
    assert_eq!(list.len(), 4);

    let first = &list[0];
    assert_eq!(&*first.session_id, "sess_abc-123");
    assert_eq!(&*first.party_id, "party-1");
    assert_eq!(first.party_size, Some((2, 4)));
    assert_eq!(&*first.sync_id, "track42");
    assert_eq!(first.flags, 3);
    assert_eq!(first.start, Some(1_695_164_482_423));
    assert_eq!(first.end, Some(1_695_164_582_423));
    let labels: Vec<&str> = first.buttons.iter().map(|b| &**b).collect();
    assert_eq!(labels, ["Join Discord", "Watch"]);
    assert!(first.joinable());

    let second = &list[1];
    assert!(second.session_id.is_empty());
    assert_eq!(second.flags, 48);
    assert_eq!(second.start, None);
    assert_eq!(second.end, Some(5000));
    assert!(second.party_id.is_empty());
    assert_eq!(second.party_size, None);
    assert!(second.buttons.is_empty());

    assert_eq!(list[2].party_size, None);
    assert_eq!(list[3].party_size, None);
}
