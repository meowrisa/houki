//! Merged READY shapes: guild names in `properties`, members by position,
//! de-duplicated users, lazy private channels and passive updates.

mod common;

use aaacord_directory::roster::{MemberPanel, Schedule};
use aaacord_directory::{Change, Directory, Status};
use aaacord_types::{Id, RelationshipKind};
use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn ready() -> Value {
    json!({
        "user": {"id": "41", "username": "Aster"},
        "users": [{"id": "45", "username": "otto", "global_name": "Otto", "avatar": "oav"},
            {"id": "72", "username": "fuzz", "global_name": "Blake"}],
        "guilds": [
            {"id": "10000", "properties": {"name": "Studio", "owner_id": "99", "icon": "ic", "system_channel_flags": 3},
             "roles": [{"id": "10000", "permissions": "68608", "name": "@everyone"},
                 {"id": "22", "name": "Moderators", "hoist": true, "color": 8630257, "permissions": "0"}],
             "emojis": [{"id": "555", "name": "party"}, {"id": "x", "name": "bad"}],
             "stickers": [{"id": "900", "name": "  Wave \n hi ", "tags": "a, b,a", "format_type": 2},
                 {"id": "901", "name": "gone", "available": false}],
             "channels": [{"id": "111", "type": 0, "name": "lobby"},
                 {"id": "112", "type": 0, "name": "staff", "position": 1,
                  "permission_overwrites": [rule("10000", 0, 0, 1024), rule("22", 0, 1024, 0)]},
                 {"id": "113", "type": 2, "name": "Studio voice"},
                 {"id": "115", "type": 0, "name": "public", "position": 2},
                 {"id": "114", "type": 0, "name": "hidden", "permission_overwrites": [rule("10000", 0, 0, 1024)]}]},
            {"id": "20000", "unavailable": true},
            {"id": "30000", "properties": {"name": "Annex"},
             "roles": [{"id": "30000", "permissions": "1024", "name": "@everyone"}],
             "channels": [{"id": "311", "type": 0, "name": "workshop"}],
             "voice_states": [], "presences": [{"user": {"id": "72"}, "status": "dnd"}]}
        ],
        "merged_members": [
            [{"user_id": "41", "roles": ["22"]}],
            [],
            [{"user_id": "41", "roles": []}, {"user_id": "72", "roles": [], "nick": "Bee"}]
        ],
        "private_channels": [
            {"id": "80", "type": 1, "recipient_ids": ["45"], "last_message_id": "500"},
            {"id": "81", "type": 3, "recipient_ids": ["45", "72"]}
        ],
        "read_state": {"version": 1, "entries": [
            {"id": "111", "last_message_id": "7", "mention_count": 2},
            {"id": "41", "read_state_type": 1, "badge_count": 3}
        ]},
        "relationships": [{"id": "72", "type": 1, "nickname": "B"}, {"id": "45", "type": 3, "user_id": "45"}],
        "presences": [{"user": {"id": "45"}, "status": "online"}]
    })
}

fn supplemental() -> Value {
    json!({
        "guilds": [{"id": "10000", "voice_states": [{"channel_id": "113", "user_id": "45", "self_stream": true}]}],
        "users": [{"id": "48", "username": "bree", "global_name": "Bree"}],
        "merged_members": [[{"user_id": "45", "nick": "Oliver", "roles": []},
            {"user_id": "48", "nick": "", "roles": ["22"]}]],
        "merged_presences": {"friends": [{"user_id": "45", "status": "idle"}], "guilds": [[{"user_id": "48", "status": "dnd"}]]},
        "lazy_private_channels": [{"id": "82", "type": 3, "recipients": [
            {"id": "45", "username": "otto", "global_name": "Otto"},
            {"id": "72", "username": "fuzz", "global_name": "Blake"}]}],
        "voice_states": [{"guild_id": "30000", "channel_id": "311", "user_id": "72"}]
    })
}

fn started() -> (Directory, Vec<Change>) {
    let mut directory = Directory::new("");
    let changes = directory.apply("READY", &ready());
    (directory, changes)
}

fn id(value: &str) -> Id {
    value.into()
}

fn visible(directory: &Directory, guild: &str) -> Vec<String> {
    directory
        .guild(guild)
        .unwrap()
        .visible(now())
        .iter()
        .map(|c| c.name.to_string())
        .collect()
}

fn voice_names(directory: &Directory, channel: &str) -> Vec<String> {
    directory
        .voice_members(Some("10000"), channel, true)
        .iter()
        .map(|m| m.name.to_string())
        .collect()
}

#[test]
fn ready_reads_properties_merged_members_and_private_channels() {
    let (directory, changes) = started();
    assert_eq!(&**directory.self_id(), "41");
    let server = directory.server("10000").unwrap();
    assert_eq!(
        (&*server.name, &*server.icon, server.system_channel_flags),
        ("Studio", "ic", 3)
    );
    assert_eq!(server.emojis.len(), 1);
    assert_eq!(server.stickers.len(), 1);
    let sticker = &server.stickers[0];
    assert_eq!(
        (&*sticker.name, sticker.format, sticker.tags.len()),
        ("Wave hi", 2, 2)
    );
    assert!(directory.server("20000").is_none(), "unavailable guild");
    assert_eq!(&*directory.server("30000").unwrap().name, "Annex");
    assert_eq!(
        visible(&directory, "10000"),
        ["lobby", "staff", "public", "Studio voice"]
    );
    assert_eq!(visible(&directory, "30000"), ["workshop"]);
    let annex = directory.guild("30000").unwrap();
    assert_eq!(&**annex.find_member("72").unwrap().display(), "Bee");
    assert_eq!(
        &*annex.find_member("72").unwrap().name,
        "Blake",
        "resolved from users"
    );

    let names: Vec<_> = directory
        .direct
        .all()
        .iter()
        .map(|r| r.channel.name.to_string())
        .collect();
    assert_eq!(names, ["Otto", "Otto, Blake"]);
    assert_eq!(
        directory
            .direct
            .get("80")
            .unwrap()
            .peer()
            .unwrap()
            .avatar
            .as_ref(),
        "oav"
    );

    let read = directory.read_state("111").unwrap();
    assert_eq!((&*read.last_message_id, read.mention_count), ("7", 2));
    assert!(
        directory.read_state("41").is_none(),
        "non-channel entries skipped"
    );

    let friend = directory.friends.get("72").unwrap();
    assert!(friend.kind == RelationshipKind::Friend && &*friend.user.name == "Blake");
    assert_eq!(directory.friends.pending_count(), 1);
    assert_eq!(directory.presence.status("45"), Status::Online);
    assert_eq!(directory.presence.status("72"), Status::DoNotDisturb);

    for expected in [
        Change::ServerAdded(id("10000")),
        Change::ServerAdded(id("30000")),
        Change::Channels(id("10000")),
        Change::DirectPromoted(vec![id("80"), id("81")]),
        Change::Voice(Some(id("30000"))),
        Change::ReadStates,
        Change::Friends,
    ] {
        assert!(changes.contains(&expected), "{expected:?}");
    }
}

#[test]
fn supplemental_adds_voice_members_presences_and_prunes_stale_dms() {
    let (mut directory, _) = started();
    // A conversation REST knew about that neither READY nor the lazy list mentions.
    let users = directory.users.clone();
    let me = directory.self_id().clone();
    directory.direct.merge(
        &[json!({"id": "70", "type": 1, "recipient_ids": ["45"]})],
        &me,
        &users,
    );
    let changes = directory.apply("READY_SUPPLEMENTAL", &supplemental());

    let guild = directory.guild("10000").unwrap();
    let otto = guild.find_member("45").unwrap();
    assert_eq!((&*otto.name, &**otto.display()), ("Otto", "Oliver"));
    assert_eq!(&*guild.find_member("48").unwrap().name, "Bree");
    assert_eq!(voice_names(&directory, "113"), ["Oliver"]);
    let voice = directory.voice_members(Some("10000"), "113", false);
    assert!(voice[0].streaming && &*voice[0].name == "Otto");
    assert_eq!(voice[0].avatar.as_deref(), Some("oav"));
    assert_eq!(
        directory.voice.states("311").len(),
        1,
        "top-level voice states"
    );
    assert_eq!(directory.presence.status("45"), Status::Idle);
    assert_eq!(directory.presence.status("48"), Status::DoNotDisturb);

    let dms: Vec<_> = directory
        .direct
        .all()
        .iter()
        .map(|r| &*r.channel.id)
        .collect();
    assert_eq!(dms, ["80", "81", "82"]);
    assert_eq!(
        &*directory.direct.get("82").unwrap().channel.name,
        "Otto, Blake"
    );
    assert!(changes.contains(&Change::DirectRemoved(id("70"))));
    assert!(changes.contains(&Change::Voice(Some(id("10000")))));
    assert!(directory.users.is_empty(), "the account cache is not kept");
}

#[test]
fn scoped_member_ranges_follow_channel_switches_after_merged_ready() {
    let (mut directory, _) = started();
    directory.apply("READY_SUPPLEMENTAL", &supplemental());
    let mut panel = MemberPanel::new();
    let mut clock = Instant::now();
    let users = directory.users.clone();
    let show = |directory: &Directory, panel: &mut MemberPanel, room: &str, clock: &mut Instant| {
        *clock += Duration::from_secs(1);
        let guild = directory.guild("10000").unwrap();
        let list = guild.member_list_id(room);
        let (_, schedule) = panel.show(
            "10000",
            room,
            false,
            list.as_deref(),
            guild.instance(),
            0,
            10,
            *clock,
        );
        if matches!(schedule, Schedule::After(_)) {
            let ticket = panel.begin_send(*clock).unwrap();
            let payload = ticket.payload.clone();
            panel.complete(ticket, true);
            Some(payload)
        } else {
            None
        }
    };
    let sent = show(&directory, &mut panel, "111", &mut clock).unwrap();
    assert_eq!(
        sent["d"]["subscriptions"]["10000"]["channels"]["111"],
        json!([[0, 99]])
    );
    let update = json!({"guild_id": "10000", "id": "everyone", "member_count": 2, "online_count": 2,
    "groups": [{"id": "22", "count": 1}],
    "ops": [{"op": "SYNC", "range": [0, 99], "items": [
        {"group": {"id": "22", "count": 1}},
        {"member": {"user": {"id": "49", "username": "Maple"}, "roles": ["22"], "presence": {"status": "online"}}}
    ]}]});
    let mut presence = std::mem::take(&mut directory.presence);
    let guild = directory.guild_mut("10000").unwrap();
    assert!(
        panel
            .apply(
                "GUILD_MEMBER_LIST_UPDATE",
                &update,
                guild,
                &users,
                &mut presence
            )
            .is_some()
    );
    assert!(
        !panel.roster().unwrap().contains("45"),
        "voice members are not list members"
    );

    let sent = show(&directory, &mut panel, "115", &mut clock).unwrap();
    assert!(sent["d"]["subscriptions"]["10000"]["channels"]["115"].is_array());
    assert!(panel.roster().unwrap().contains("49"));
    let sent = show(&directory, &mut panel, "112", &mut clock).unwrap();
    assert!(sent["d"]["subscriptions"]["10000"]["channels"]["112"].is_array());
    assert!(
        !panel.roster().unwrap().contains("49"),
        "restricted room clears the list"
    );

    // A rejoin rebuilds the directory; the same room starts from nothing.
    directory.apply("READY", &ready());
    show(&directory, &mut panel, "112", &mut clock);
    assert!(!panel.roster().unwrap().received());
}

#[test]
fn passive_updates_apply_members_and_voice_states() {
    let (mut directory, _) = started();
    let changes = directory.apply("PASSIVE_UPDATE_V2", &json!({
        "guild_id": "10000",
        "updated_members": [{"user": {"id": "72", "username": "fuzz", "global_name": "Blake"}, "nick": "Blakey", "roles": []}],
        "updated_voice_states": [{"channel_id": "113", "user_id": "72"}],
        "removed_voice_states": []
    }));
    assert_eq!(voice_names(&directory, "113"), ["Blakey"]);
    assert!(changes.contains(&Change::Members(id("10000"))));
    assert!(changes.contains(&Change::Voice(Some(id("10000")))));

    directory.apply(
        "PASSIVE_UPDATE_V2",
        &json!({"guild_id": "10000", "removed_voice_states": ["72"]}),
    );
    assert!(voice_names(&directory, "113").is_empty());

    directory.apply("PASSIVE_UPDATE_V1", &json!({
        "guild_id": "10000",
        "voice_states": [{"channel_id": "113", "user_id": "45"}, {"channel_id": "113", "user_id": "48"}],
        "members": [{"user": {"id": "48", "username": "bree", "global_name": "Bree"}, "roles": []}]
    }));
    assert_eq!(voice_names(&directory, "113").len(), 2);
    assert!(
        directory
            .apply("PASSIVE_UPDATE_V1", &json!({"guild_id": "404"}))
            .is_empty()
    );

    directory.apply(
        "GUILD_MEMBER_UPDATE",
        &json!({"guild_id": "10000", "user_id": "45", "nick": "Ollie"}),
    );
    assert!(voice_names(&directory, "113").contains(&"Ollie".to_owned()));
}

#[test]
fn voice_updates_move_members_between_channels() {
    let (mut directory, _) = started();
    let state = |channel: Value, deaf: bool| {
        json!({"guild_id": "10000", "user_id": "45", "channel_id": channel,
        "self_deaf": deaf, "member": {"user": {"id": "45", "username": "otto", "global_name": "Otto"}, "nick": "Oliver"}})
    };
    let changes = directory.apply("VOICE_STATE_UPDATE", &state(json!("113"), false));
    assert_eq!(changes, [Change::Voice(Some(id("10000")))]);
    assert_eq!(voice_names(&directory, "113"), ["Oliver"]);
    directory.apply("VOICE_STATE_UPDATE", &state(json!("113"), true));
    assert!(directory.voice_members(Some("10000"), "113", true)[0].deafened);
    directory.apply("VOICE_STATE_UPDATE", &state(Value::Null, false));
    assert!(voice_names(&directory, "113").is_empty());
    assert!(
        directory
            .apply("VOICE_STATE_UPDATE", &state(Value::Null, false))
            .is_empty()
    );
}

#[test]
fn guild_events_report_what_changed() {
    let mut directory = Directory::new("41");
    let changes = directory.apply("GUILD_CREATE", &guild_fixture("41", false, false));
    for expected in [
        Change::ServerAdded(id("10000")),
        Change::Channels(id("10000")),
        Change::Emojis(id("10000")),
        Change::Voice(Some(id("10000"))),
    ] {
        assert!(changes.contains(&expected), "{expected:?}");
    }
    assert_eq!(voice_names(&directory, "104"), ["Oliver"]);

    directory.apply("GUILD_UPDATE", &json!({"id": "10000", "icon": null}));
    assert_eq!(&*directory.server("10000").unwrap().icon, "");
    let add =
        json!({"guild_id": "10000", "user": {"id": "46", "username": "Nova"}, "roles": ["22"]});
    assert_eq!(
        directory.apply("GUILD_MEMBER_ADD", &add),
        [Change::Members(id("10000"))]
    );
    let remove = json!({"guild_id": "10000", "user": {"id": "46"}});
    assert_eq!(
        directory.apply("GUILD_MEMBER_REMOVE", &remove),
        [
            Change::MemberRemoved {
                guild: id("10000"),
                user: id("46")
            },
            Change::Members(id("10000")),
        ]
    );
    let me = json!({"guild_id": "10000", "user": {"id": "41", "username": "self"}, "roles": []});
    assert_eq!(
        directory.apply("GUILD_MEMBER_UPDATE", &me),
        [Change::Channels(id("10000"))]
    );
    assert!(
        directory
            .guild("10000")
            .unwrap()
            .access("104", now())
            .unwrap()
            .speak
    );

    directory.apply(
        "THREAD_UPDATE",
        &json!({"guild_id": "10000", "id": "201", "name": "Audio spec"}),
    );
    // Without the role the fixture's channel is hidden again.
    assert!(!visible(&directory, "10000").contains(&"Audio spec".to_owned()));
    let changes = directory.apply(
        "THREAD_MEMBERS_UPDATE",
        &json!({"id": "201", "added_members": [{"user_id": "41"}]}),
    );
    assert_eq!(
        changes,
        [Change::Channels(id("10000"))],
        "guild found from the thread"
    );
    directory.apply("CHANNEL_DELETE", &json!({"guild_id": "10000", "id": "102"}));
    let guild = directory.guild("10000").unwrap();
    assert!(!guild.contains_channel("102") && !guild.contains_channel("201"));

    directory.apply(
        "GUILD_ROLE_UPDATE",
        &json!({"guild_id": "10000", "role": {"id": "10000", "permissions": "0"}}),
    );
    assert!(visible(&directory, "10000").is_empty());
    directory.apply(
        "GUILD_ROLE_DELETE",
        &json!({"guild_id": "10000", "role_id": "22"}),
    );
    assert!(directory.guild("10000").unwrap().role("22").is_none());

    let changes = directory.apply(
        "GUILD_STICKERS_UPDATE",
        &json!({"guild_id": "10000", "stickers": []}),
    );
    assert_eq!(changes, [Change::Stickers(id("10000"))]);
    let changes = directory.apply(
        "GUILD_EMOJIS_UPDATE",
        &json!({"guild_id": "10000", "emojis": []}),
    );
    assert_eq!(changes, [Change::Emojis(id("10000"))]);

    let outage = directory.apply("GUILD_DELETE", &json!({"id": "10000", "unavailable": true}));
    assert_eq!(
        outage,
        [Change::ServerRemoved {
            guild: id("10000"),
            unavailable: true
        }]
    );
    assert!(directory.server("10000").is_some() && directory.guild("10000").is_none());
    assert!(directory.voice.states("104").is_empty());
    directory.apply("GUILD_DELETE", &json!({"id": "10000"}));
    assert!(directory.server("10000").is_none() && directory.servers().is_empty());
}

#[test]
fn private_channel_events_update_titles_and_order() {
    let (mut directory, _) = started();
    let changes = directory.apply(
        "CHANNEL_CREATE",
        &json!({"id": "222", "type": 3, "name": "Coffee",
        "recipients": [{"id": "45", "username": "Otto"}]}),
    );
    assert_eq!(
        changes,
        [Change::DirectRooms, Change::DirectPromoted(vec![id("222")])]
    );
    assert_eq!(
        &*directory.direct.all()[0].channel.id,
        "222",
        "new conversations go first"
    );

    directory.apply(
        "CHANNEL_RECIPIENT_ADD",
        &json!({"channel_id": "81", "user": {"id": "84", "username": "Pax"}, "nick": "Paxie"}),
    );
    directory.apply(
        "CHANNEL_RECIPIENT_REMOVE",
        &json!({"channel_id": "81", "user": {"id": "45"}}),
    );
    let room = directory.direct.get("81").unwrap();
    assert_eq!(
        (&*room.channel.name, &*room.channel.topic),
        ("Blake, Paxie", "3 members")
    );
    directory.apply("CHANNEL_UPDATE", &json!({"id": "81", "name": "Band"}));
    assert_eq!(&*directory.direct.get("81").unwrap().channel.name, "Band");

    let message = |author: &str| json!({"id": "900", "channel_id": "80", "author": {"id": author}});
    assert_eq!(
        directory.apply("MESSAGE_CREATE", &message("45")),
        [Change::DirectPromoted(vec![id("80")])]
    );
    assert!(directory.apply("MESSAGE_CREATE", &message("41")).is_empty());
    assert_eq!(
        directory
            .direct
            .get("80")
            .unwrap()
            .channel
            .last_id
            .as_deref(),
        Some("900")
    );

    directory.apply(
        "CALL_CREATE",
        &json!({"channel_id": "80", "voice_states": [{"user_id": "45"}]}),
    );
    assert_eq!(&*directory.voice_members(None, "80", true)[0].name, "Otto");
    directory.apply("CALL_DELETE", &json!({"channel_id": "80"}));
    assert!(directory.voice.states("80").is_empty());

    let changes = directory.apply(
        "CHANNEL_RECIPIENT_REMOVE",
        &json!({"channel_id": "81", "user": {"id": "41"}}),
    );
    assert_eq!(
        changes,
        [Change::DirectRemoved(id("81")), Change::DirectRooms]
    );
    assert!(directory.direct.get("81").is_none());
    directory.apply("CHANNEL_DELETE", &json!({"id": "222"}));
    assert!(directory.direct.get("222").is_none());
}

#[test]
fn a_second_ready_resets_presence_and_keeps_read_states_when_absent() {
    let (mut directory, _) = started();
    let mut again = ready();
    again.as_object_mut().unwrap().remove("read_state");
    again.as_object_mut().unwrap().remove("presences");
    let instance = directory.guild("10000").unwrap().instance();
    directory.apply("READY", &again);
    assert_eq!(directory.presence.status("45"), Status::Offline);
    assert_eq!(directory.read_state("111").unwrap().mention_count, 2);
    assert_ne!(directory.guild("10000").unwrap().instance(), instance);
    assert_eq!(directory.direct.all().len(), 2);
    assert_eq!(directory.servers().len(), 2);
}

#[test]
fn malformed_payloads_do_nothing_harmful() {
    let mut directory = Directory::new("41");
    for kind in [
        "READY",
        "READY_SUPPLEMENTAL",
        "GUILD_CREATE",
        "CHANNEL_UPDATE",
        "PRESENCE_UPDATE",
        "VOICE_STATE_UPDATE",
        "PASSIVE_UPDATE_V2",
        "RELATIONSHIP_ADD",
        "THREAD_LIST_SYNC",
    ] {
        for data in [
            Value::Null,
            json!([]),
            json!({"guilds": {}, "merged_members": 3, "id": 4}),
            json!({"guilds": [null, 1, "x"], "private_channels": [1], "users": [null]}),
        ] {
            directory.apply(kind, &data);
        }
    }
    assert!(directory.servers().is_empty() && directory.direct.all().is_empty());
}

#[test]
fn channels_loaded_over_rest_attach_to_a_known_server() {
    let mut directory = Directory::new("10");
    let data = guild_fixture("10", false, false);
    let guild = data["id"].as_str().unwrap().to_string();
    assert!(directory.set_channels(snapshot(&data, "10")).is_none());
    assert_eq!(
        directory.add_server(&guild, "Lab"),
        Some(Change::ServerAdded(guild.as_str().into()))
    );
    assert_eq!(directory.add_server(&guild, "Lab"), None);
    assert_eq!(
        directory.set_channels(snapshot(&data, "10")),
        Some(Change::Channels(guild.as_str().into()))
    );
    assert!(directory.guild(&guild).is_some());
}

#[test]
fn passive_update_v2_applies_deltas_even_with_empty_voice_states() {
    let (mut directory, _) = started();
    // Seed two users in voice channel 113.
    let seed = directory.apply(
        "PASSIVE_UPDATE_V2",
        &json!({
            "guild_id": "10000",
            "updated_voice_states": [
                {"channel_id": "113", "user_id": "45"},
                {"channel_id": "113", "user_id": "72"},
                {"channel_id": "113", "user_id": "48"}
            ]
        }),
    );
    assert!(seed.contains(&Change::Voice(Some(id("10000")))));
    assert_eq!(directory.voice.states("113").len(), 3);

    // V2 with empty voice_states alongside deltas must NOT wipe existing members.
    let delta = directory.apply(
        "PASSIVE_UPDATE_V2",
        &json!({
            "guild_id": "10000",
            "voice_states": [],
            "updated_voice_states": [
                {"channel_id": "113", "user_id": "49",
                 "member": {"user": {"id": "49", "username": "maple", "global_name": "Maple"}, "roles": []}}
            ],
            "removed_voice_states": ["72", {"user_id": "48"}]
        }),
    );
    assert!(delta.contains(&Change::Voice(Some(id("10000")))));
    let ids: Vec<_> = directory
        .voice
        .states("113")
        .iter()
        .map(|s| s.user_id.to_string())
        .collect();
    assert!(ids.contains(&"45".to_owned()), "kept untouched user 45");
    assert!(ids.contains(&"49".to_owned()), "added delta user 49");
    assert!(!ids.contains(&"72".to_owned()), "removed string user_id 72");
    assert!(!ids.contains(&"48".to_owned()), "removed object user_id 48");

    // V1 with only voice_states still replaces the guild snapshot.
    let replace = directory.apply(
        "PASSIVE_UPDATE_V1",
        &json!({
            "guild_id": "10000",
            "voice_states": [{"channel_id": "113", "user_id": "72"}]
        }),
    );
    assert!(replace.contains(&Change::Voice(Some(id("10000")))));
    let ids: Vec<_> = directory
        .voice
        .states("113")
        .iter()
        .map(|s| s.user_id.to_string())
        .collect();
    assert_eq!(ids, ["72"]);
}

#[test]
fn supplemental_aligns_sparse_guilds_and_positional_merged_members() {
    let mut directory = Directory::new("");
    directory.apply("READY", &ready());
    // READY.guilds order is ["10000", "20000" (unavailable), "30000"].
    // Send READY_SUPPLEMENTAL where `guilds` is sparse/reordered (only "30000" first,
    // plus "10000" via `guild_id`), while `merged_members` stays positional to READY.guilds.
    let changes = directory.apply(
        "READY_SUPPLEMENTAL",
        &json!({
            "users": [
                {"id": "51", "username": "first", "global_name": "First"},
                {"id": "52", "username": "third", "global_name": "Third"}
            ],
            "guilds": [
                {"id": "30000", "voice_states": [{"channel_id": "311", "user_id": "52"}]},
                {"guild_id": "10000", "voice_states": [{"channel_id": "113", "user_id": "51"}]}
            ],
            "merged_members": [
                [{"user_id": "51", "nick": "StudioNick", "roles": []}],
                [],
                [{"user_id": "52", "nick": "AnnexNick", "roles": []}]
            ]
        }),
    );
    assert!(changes.contains(&Change::Members(id("10000"))));
    assert!(changes.contains(&Change::Members(id("30000"))));
    assert!(changes.contains(&Change::Voice(Some(id("10000")))));
    assert!(changes.contains(&Change::Voice(Some(id("30000")))));

    // Each guild got its own positional member AND its own keyed voice state.
    assert_eq!(voice_names(&directory, "113"), ["StudioNick"]);
    let annex_names: Vec<_> = directory
        .voice_members(Some("30000"), "311", true)
        .iter()
        .map(|m| m.name.to_string())
        .collect();
    assert_eq!(annex_names, ["AnnexNick"]);
    assert!(
        directory
            .guild("30000")
            .unwrap()
            .find_member("51")
            .is_none(),
        "member from index 0 must not leak into guild 30000"
    );
}
