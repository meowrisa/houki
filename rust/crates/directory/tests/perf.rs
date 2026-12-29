//! Large READY performance check: 100 guilds x 50 channels x 200 members.
//! The bound is generous so a loaded machine does not fail; run with
//! `--nocapture` for the measured times.

mod common;

use aaacord_directory::Directory;
use common::now;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn large_ready(guilds: usize, channels: usize, members: usize) -> Value {
    let users: Vec<Value> = (0..members)
        .map(|m| json!({"id": (5000 + m).to_string(), "username": format!("user{m}"), "global_name": format!("User {m}")}))
        .collect();
    let mut rows = Vec::new();
    let mut merged = Vec::new();
    for g in 0..guilds {
        let guild = (1_000_000 + g).to_string();
        let list: Vec<Value> = (0..channels)
            .map(|c| json!({"id": (10_000_000 + g * 1000 + c).to_string(), "type": 0, "name": format!("channel-{c}"),
                "position": c, "permission_overwrites": [{"id": guild, "type": 0, "allow": "0", "deny": "0"}]}))
            .collect();
        rows.push(
            json!({"id": guild, "properties": {"name": format!("Guild {g}")},
            "roles": [{"id": guild, "name": "@everyone", "permissions": "68608"},
                {"id": "22", "name": "Mods", "permissions": "0", "hoist": true}],
            "channels": list}),
        );
        let mut people: Vec<Value> = vec![json!({"user_id": "1", "roles": []})];
        people.extend(
            (0..members).map(|m| json!({"user_id": (5000 + m).to_string(), "roles": ["22"]})),
        );
        merged.push(Value::Array(people));
    }
    json!({"user": {"id": "1", "username": "Mika"}, "users": users, "guilds": rows,
        "merged_members": merged, "private_channels": []})
}

#[test]
fn large_ready_stays_quick() {
    let ready = large_ready(100, 50, 200);
    let timer = Instant::now();
    let mut directory = Directory::new("1");
    directory.apply("READY", &ready);
    let parsed = timer.elapsed();

    let timer = Instant::now();
    let rows: usize = directory
        .servers()
        .iter()
        .filter_map(|s| s.channels.as_ref())
        .map(|d| d.visible(now()).len())
        .sum();
    let listed = timer.elapsed();

    println!("perf READY 100x50x200: {parsed:?}; visible channels of all guilds: {listed:?}");
    assert_eq!(rows, 5000);
    let guild = directory.guild("1000000").unwrap();
    assert_eq!(guild.members().count(), 201);
    assert!(parsed < Duration::from_secs(2), "{parsed:?}");
    assert!(listed < Duration::from_secs(1), "{listed:?}");
}
