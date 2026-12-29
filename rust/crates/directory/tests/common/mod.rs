//! Synthetic fixtures for directory tests. Nothing here talks to Discord.
#![allow(dead_code)]

use aaacord_directory::GuildDirectory;
use aaacord_directory::UserCache;
use aaacord_directory::guild::bits::*;
use aaacord_types::{Channel, Id};
use chrono::{DateTime, TimeZone, Utc};
use serde_json::{Value, json};

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 28, 12, 0, 0).unwrap()
}

pub fn snapshot(data: &Value, me: &str) -> GuildDirectory {
    GuildDirectory::snapshot(data, me, &UserCache::default(), &[])
}

pub fn channel<'a>(rooms: &'a [Channel], id: &str) -> &'a Channel {
    rooms
        .iter()
        .find(|r| &*r.id == id)
        .unwrap_or_else(|| panic!("channel {id} missing"))
}

pub fn ids(rooms: &[Channel]) -> Vec<&str> {
    rooms.iter().map(|r| &*r.id).collect()
}

pub fn texts(values: &[Id]) -> Vec<&str> {
    values.iter().map(|v| &**v).collect()
}

pub fn rule(id: &str, kind: i32, allow: u64, deny: u64) -> Value {
    json!({"id": id, "type": kind, "allow": allow.to_string(), "deny": deny.to_string()})
}

/// Standard guild fixture with roles and channels.
pub fn guild_fixture(actor: &str, admin: bool, restricted: bool) -> Value {
    let grants = VIEW_CHANNEL
        | SEND_MESSAGES
        | ATTACH_FILES
        | READ_HISTORY
        | CONNECT
        | SPEAK
        | SEND_IN_THREADS;
    let staff = if admin {
        "8".to_owned()
    } else {
        (ADD_REACTIONS | PIN_MESSAGES).to_string()
    };
    let timeout = restricted.then(|| (now() + chrono::Duration::minutes(5)).to_rfc3339());
    json!({
        "id": "10000", "name": "Sound Lab", "owner_id": "92", "icon": "serverhash",
        "emojis": [{"id": "555", "name": "party", "animated": false}],
        "roles": [
            {"id": "10000", "name": "@everyone", "position": 0, "permissions": grants.to_string(), "hoist": false},
            {"id": "22", "name": "Staff", "position": 2, "permissions": staff, "hoist": true},
            {"id": "23", "name": "Guest", "position": 3, "permissions": "0", "hoist": false}
        ],
        "members": [
            {"user": {"id": actor, "username": "self", "avatar": "selfhash"}, "roles": ["22", "23"],
             "communication_disabled_until": timeout},
            {"user": {"id": "45", "username": "Otto", "avatar": "avatarhash"}, "nick": "Oliver"}
        ],
        "channels": [
            {"id": "101", "name": "Team", "type": 4, "position": 0},
            {"id": "102", "name": "audio", "type": 0, "parent_id": "101", "position": 0, "last_message_id": "345",
             "permission_overwrites": [rule("10000", 0, 0, VIEW_CHANNEL), rule("22", 0, VIEW_CHANNEL, 0),
                 rule("23", 0, 0, VIEW_CHANNEL), rule(actor, 1, 0, SEND_MESSAGES)]},
            {"id": "103", "name": "secret", "type": 0, "parent_id": "101", "position": 1,
             "permission_overwrites": [rule(actor, 1, 0, VIEW_CHANNEL)]},
            {"id": "104", "name": "Green Room 2", "type": 2, "parent_id": "101",
             "permission_overwrites": [rule("22", 0, 0, SPEAK)]},
            {"id": "105", "name": "help", "type": 15},
            {"id": "106", "name": "announcements", "type": 5,
             "permission_overwrites": [rule("10000", 0, 0, READ_HISTORY)]}
        ],
        "threads": [
            {"id": "201", "name": "Audio thread", "type": 11, "parent_id": "102"},
            {"id": "202", "name": "Hidden", "type": 11, "parent_id": "103"},
            {"id": "203", "name": "Help post", "type": 11, "parent_id": "105"}
        ],
        "voice_states": [{"channel_id": "104", "user_id": "45", "self_mute": true}]
    })
}

pub fn thread_base() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 1, 0, 0, 0).unwrap()
}

pub fn snow(hours: i64) -> String {
    aaacord_directory::threads::new_snowflake(thread_base() + chrono::Duration::hours(hours), 0)
}

/// Guild fixture with threads and forum channels.
pub fn thread_fixture(can_send: bool, thread_send: bool, create_threads: bool) -> Value {
    let mut grants =
        ADD_REACTIONS | VIEW_CHANNEL | ATTACH_FILES | READ_HISTORY | CONNECT | SPEAK | PIN_MESSAGES;
    if can_send {
        grants |= SEND_MESSAGES;
    }
    if thread_send {
        grants |= SEND_IN_THREADS;
    }
    if create_threads {
        grants |= CREATE_PUBLIC_THREADS | CREATE_PRIVATE_THREADS;
    }
    let (welcome, old, general, hidden, media) = (snow(1), snow(2), snow(3), snow(4), snow(5));
    json!({
        "id": "10000", "name": "Sound Lab", "owner_id": "92",
        "roles": [{"id": "10000", "name": "@everyone", "position": 0, "permissions": grants.to_string()}],
        "members": [
            {"user": {"id": "41", "username": "self"}, "roles": []},
            {"user": {"id": "45", "username": "Otto"}, "nick": "Oliver"},
            {"user": {"id": "46", "username": "Mika"}}
        ],
        "channels": [
            {"id": "101", "name": "Community", "type": 4, "position": 0},
            {"id": "102", "name": "general", "type": 0, "parent_id": "101", "position": 0, "last_message_id": snow(2)},
            {"id": "105", "name": "help", "type": 15, "parent_id": "101", "position": 1, "topic": "Ask questions",
             "available_tags": [
                 {"id": "9001", "name": "Bug", "emoji_name": "🐛", "moderated": false},
                 {"id": "9002", "name": "Guide", "emoji_id": "555", "emoji_name": "", "moderated": true}
             ],
             "default_sort_order": 1, "default_forum_layout": 2},
            {"id": "106", "name": "showcase", "type": 16, "parent_id": "101", "position": 2, "topic": "Show your work",
             "available_tags": [{"id": "9101", "name": "Art", "emoji_name": "🎨"}]},
            {"id": "107", "name": "news", "type": 5, "parent_id": "101", "position": 3},
            {"id": "108", "name": "staff-forum", "type": 15, "parent_id": "101", "position": 4,
             "permission_overwrites": [rule("10000", 0, 0, VIEW_CHANNEL)]}
        ],
        "threads": [
            {"id": welcome, "name": "Welcome post", "type": 11, "parent_id": "105", "guild_id": "10000", "owner_id": "45",
             "message_count": 4, "member_count": 2, "applied_tags": ["9001"], "last_message_id": snow(5),
             "thread_metadata": {"archived": false, "locked": false, "auto_archive_duration": 4320,
                 "archive_timestamp": (thread_base() + chrono::Duration::hours(5)).to_rfc3339()},
             "member": {"id": welcome, "user_id": "41", "flags": 0}},
            {"id": old, "name": "Old post", "type": 11, "parent_id": "105", "guild_id": "10000", "owner_id": "46",
             "message_count": 5, "member_count": 1, "applied_tags": ["9002"], "last_message_id": snow(3),
             "thread_metadata": {"archived": true, "locked": true, "auto_archive_duration": 10080,
                 "archive_timestamp": "2026-12-01T03:00:00Z"}},
            {"id": general, "name": "General thread", "type": 11, "parent_id": "102", "guild_id": "10000", "owner_id": "45",
             "message_count": 1, "member_count": 1, "last_message_id": snow(4),
             "thread_metadata": {"archived": false, "locked": false, "auto_archive_duration": 1440}},
            {"id": hidden, "name": "Hidden post", "type": 11, "parent_id": "108", "guild_id": "10000", "owner_id": "45",
             "thread_metadata": {"archived": false, "locked": false}},
            {"id": media, "name": "Media post", "type": 11, "parent_id": "106", "guild_id": "10000", "owner_id": "45",
             "message_count": 1, "member_count": 1, "applied_tags": ["9101"], "last_message_id": snow(6),
             "thread_metadata": {"archived": false, "locked": false, "auto_archive_duration": 1440}}
        ]
    })
}
