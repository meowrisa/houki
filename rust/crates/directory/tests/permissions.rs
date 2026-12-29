//! Channel and server permission checks.

mod common;

use aaacord_directory::guild::bits::*;
use aaacord_directory::roster::list_id;
use aaacord_types::{Access, RoomKind};
use common::*;
use serde_json::{Value, json};

#[test]
fn visible_channels_follow_overwrites_in_order() {
    let directory = snapshot(&guild_fixture("41", false, false), "41");
    assert!(directory.includes("45") && !directory.includes("99"));
    let rooms = directory.visible(now());
    // No category first, then the category: text before voice, threads after parents.
    assert_eq!(ids(&rooms), ["105", "106", "203", "102", "201", "104"]);

    let forum = channel(&rooms, "105");
    assert_eq!(forum.kind, RoomKind::Forum);
    assert!(forum.category.is_none() && forum.category_id.is_none());
    assert!(!forum.access.send && !forum.access.history);

    let audio = channel(&rooms, "102");
    assert!(!audio.access.send && !audio.access.attach);
    assert!(audio.access.pin && audio.access.react && audio.access.history);
    assert_eq!(audio.category.as_deref(), Some("Team"));
    assert_eq!(audio.last_id.as_deref(), Some("345"));
    assert!(audio.parent_id.is_none(), "parent_id is for threads");

    let thread = channel(&rooms, "201");
    assert!(thread.access.send && thread.kind == RoomKind::Thread);
    assert_eq!(thread.category_id.as_deref(), Some("101"));
    assert_eq!(thread.parent_id.as_deref(), Some("102"));
    assert_eq!(&*thread.topic, "Thread in #audio");

    let post = channel(&rooms, "203");
    assert_eq!(post.category.as_deref(), Some("help"));
    assert_eq!(post.category_id.as_deref(), Some("105"));
    assert_eq!(&*post.topic, "Post in #help");

    let voice = channel(&rooms, "104");
    assert!(voice.kind == RoomKind::Voice);
    assert!(voice.access.join && !voice.access.speak && !voice.access.stream);
    assert!(!channel(&rooms, "106").access.history);
}

#[test]
fn administrators_and_owners_bypass_overwrites_and_timeouts() {
    let admin = snapshot(&guild_fixture("41", true, false), "41").visible(now());
    assert_eq!(admin.len(), 8);
    let voice = channel(&admin, "104");
    assert!(voice.access.stream && voice.access.mention_everyone);

    assert_eq!(
        snapshot(&guild_fixture("41", false, false), "92")
            .visible(now())
            .len(),
        8
    );
    // A timed-out administrator keeps everything, as in Discord.
    let timed_out = snapshot(&guild_fixture("41", true, true), "41").visible(now());
    assert!(channel(&timed_out, "102").access.send);
}

#[test]
fn a_timeout_leaves_only_view_and_history_until_it_expires() {
    let directory = snapshot(&guild_fixture("41", false, true), "41");
    for room in directory.visible(now()) {
        let a = room.access;
        assert!(
            !a.join && !a.send && !a.react && !a.pin && !a.attach,
            "{}",
            room.id
        );
    }
    assert!(directory.access("201", now()).unwrap().history);
    let later = now() + chrono::Duration::minutes(6);
    assert!(directory.access("201", later).unwrap().send);
}

#[test]
fn unknown_member_keeps_text_usable_but_grants_nothing_provable() {
    let mut data = guild_fixture("41", false, false);
    data["members"] = json!([]);
    let rooms = snapshot(&data, "41").visible(now());
    assert_eq!(rooms.len(), 8, "nothing can be hidden yet");
    let audio = channel(&rooms, "102").access;
    assert_eq!(
        audio,
        Access {
            history: true,
            send: true,
            ..Access::NONE
        }
    );
}

#[test]
fn member_overwrite_beats_role_which_beats_everyone() {
    let data = json!({
        "id": "1", "roles": [{"id": "1", "permissions": (VIEW_CHANNEL | SEND_MESSAGES).to_string()},
            {"id": "2", "permissions": "0"}, {"id": "3", "permissions": "0"}],
        "members": [{"user": {"id": "41", "username": "a"}, "roles": ["2", "3"]}],
        "channels": [{"id": "10", "name": "c", "type": 0, "permission_overwrites": [
            rule("41", 1, ATTACH_FILES, SEND_MESSAGES),
            rule("2", 0, SEND_MESSAGES, ADD_REACTIONS),
            rule("3", 0, ADD_REACTIONS, SEND_MESSAGES),
            rule("1", 0, 0, SEND_MESSAGES)
        ]}]
    });
    let access = snapshot(&data, "41").access("10", now()).unwrap();
    // Any role allow wins over role denies; the member deny wins over both.
    assert!(!access.send && access.react);
}

#[test]
fn voice_text_history_does_not_require_connect_and_stages_are_voice() {
    let base = |permissions: u64, channels: Value| {
        snapshot(
            &json!({
                "id": "10000",
                "roles": [{"id": "10000", "name": "@everyone", "permissions": permissions.to_string()}],
                "members": [{"user": {"id": "41", "username": "self"}, "roles": []}],
                "channels": channels
            }),
            "41",
        )
        .visible(now())
    };
    let rooms = base(
        VIEW_CHANNEL | READ_HISTORY,
        json!([{"id": "104", "name": "Voice", "type": 2,
            "permission_overwrites": [rule("10000", 0, 0, CONNECT)]}]),
    );
    assert!(rooms[0].access.history && !rooms[0].access.join);
    let stage = base(
        VIEW_CHANNEL | CONNECT | SPEAK | READ_HISTORY,
        json!([{"id": "107", "name": "Stage", "type": 13}]),
    );
    assert!(stage[0].kind == RoomKind::Stage && stage[0].kind.is_voice());
    assert!(stage[0].access.join && stage[0].access.speak && stage[0].access.history);
    // A channel payload's own `permissions` field is ignored.
    let computed = base(
        VIEW_CHANNEL | SEND_MESSAGES,
        json!([{"id": "111", "name": "general", "type": 0, "permissions": "1024"}]),
    );
    assert!(computed[0].access.send);
}

#[test]
fn deleting_a_role_clears_grants_and_overwrites() {
    let mut directory = snapshot(&guild_fixture("41", false, false), "41");
    let before = directory.visible(now());
    assert!(channel(&before, "106").access.react && channel(&before, "106").access.pin);
    directory.delete_role("22");
    let after = directory.visible(now());
    assert!(!channel(&after, "106").access.react && !channel(&after, "106").access.pin);
    assert_eq!(
        directory.member_list_id("102"),
        Some(list_id(["deny:10000", "deny:23"]))
    );
    assert!(after.iter().all(|r| &*r.id != "102"));
    assert!(directory.role("22").is_none());
}

#[test]
fn partial_role_and_channel_updates_keep_other_fields() {
    let mut directory = snapshot(&guild_fixture("41", false, false), "41");
    directory.update_role(&json!({"id": "22", "colors": {"primary_color": 0x72bedc}}));
    directory.update_role(&json!({"id": "10000", "name": "Everyone"}));
    let staff = directory.role("22").unwrap();
    assert!(staff.hoist && &*staff.name == "Staff" && staff.color == 0x72bedc);
    assert_eq!(directory.member_list_id("104").as_deref(), Some("everyone"));
    assert!(directory.access("102", now()).unwrap().react);
    let me = directory.find_member("41").unwrap();
    assert_eq!(directory.name_color(me), 0x72bedc);

    directory.put(&json!({"id": "102", "name": "sound"}));
    let room = directory.channel("102", now()).unwrap();
    assert!(&*room.name == "sound" && !room.access.send);
    assert_eq!(room.category.as_deref(), Some("Team"));
}

#[test]
fn partial_member_updates_clear_explicit_nulls_only() {
    let mut directory = aaacord_directory::GuildDirectory::new("10000", "41");
    let users = Default::default();
    directory.member(
        &json!({"user": {"id": "45", "username": "alice", "global_name": "Al", "avatar": "a", "bot": true},
            "roles": ["22"], "nick": "Alex", "avatar": "local"}),
        &users,
    );
    directory.member(&json!({"user_id": "45", "nick": null}), &users);
    let member = directory.find_member("45").unwrap();
    assert_eq!(&**member.display(), "Al");
    assert_eq!(
        (&*member.handle, &*member.avatar, &*member.guild_avatar),
        ("alice", "a", "local")
    );
    assert!(member.bot);
    assert_eq!(texts(&member.roles), ["22"]);
    directory.member(&json!({"user_id": "45", "avatar": null}), &users);
    let member = directory.find_member("45").unwrap();
    assert_eq!((&*member.avatar, &*member.guild_avatar), ("a", ""));
}

#[test]
fn partial_members_fall_back_to_the_presence_user() {
    let mut directory = aaacord_directory::GuildDirectory::new("10000", "41");
    let users = Default::default();
    directory.member(
        &json!({"user_id": "45", "member": {"nick": "Fox"},
            "presence": {"user": {"id": "45", "username": "alice", "global_name": "Al", "avatar": "a"}}}),
        &users,
    );
    directory.member(
        &json!({"user_id": "46", "member": {"nick": "Fox",
            "presence": {"user": {"id": "46", "username": "bob", "global_name": "Bob", "avatar": "b"}}}}),
        &users,
    );
    let alice = directory.find_member("45").unwrap();
    assert_eq!(
        (&*alice.name, &*alice.handle, &*alice.nick),
        ("Al", "alice", "Fox")
    );
    let bob = directory.find_member("46").unwrap();
    assert_eq!((&*bob.name, &*bob.avatar), ("Bob", "b"));
}

#[test]
fn invite_checks_observe_overwrites_and_ownership() {
    let directory_for = |permissions: u64| {
        snapshot(
            &json!({
                "id": "81001", "owner_id": "888",
                "roles": [{"id": "81001", "name": "@everyone", "permissions": permissions.to_string()}],
                "members": [{"user": {"id": "41", "username": "self"}, "roles": []}],
                "channels": [{"id": "81002", "name": "general", "type": 0},
                    {"id": "81003", "name": "locked", "type": 0,
                     "permission_overwrites": [rule("81001", 0, 0, CREATE_INVITE)]}]
            }),
            "41",
        )
    };
    let member = directory_for(1024);
    assert!(!member.can_invite("81002", now()) && !member.can_manage_invites(now()));
    let mut inviter = directory_for(1025);
    assert!(inviter.can_invite("81002", now()));
    assert!(!inviter.can_manage_invites(now()) && !inviter.can_invite("81003", now()));
    assert!(!inviter.is_owner());
    inviter.update_owner("41");
    inviter.update_owner("");
    assert!(inviter.is_owner() && inviter.can_invite("81003", now()));
    assert!(directory_for(1057).can_manage_invites(now()));
}

#[test]
fn channel_ids_must_be_snowflakes() {
    let mut directory = aaacord_directory::GuildDirectory::new("1", "41");
    directory.put(&json!({"id": "demo/x", "name": "x", "type": 0}));
    directory.put(&json!({"name": "x", "type": 0}));
    assert!(directory.visible(now()).is_empty());
}
