mod common;

use aaacord_state::settings::{ServerGroup, Settings};
use aaacord_types::Id;
use common::Temp;
use serde_json::json;
use std::fs;

fn group(id: &str, name: &str, servers: &[&str], order: i32) -> ServerGroup {
    ServerGroup {
        id: id.into(),
        name: name.into(),
        letter: String::new(),
        color: "blurple".into(),
        server_ids: servers.iter().map(|s| Id::from(*s)).collect(),
        order,
        extra: Default::default(),
    }
}

#[test]
fn merge_from_disk_preserves_active_server_groups_and_folds_other_accounts() {
    let temp = Temp::new();
    let path = temp.file("workspace.json");

    // Seed disk with account "1" and an unnormalized account "2" plus a blank key.
    let disk_json = json!({
        "ServerGroups": {
            "1": [
                {"Id": "old-1", "Name": "Disk One", "Letter": "D", "Color": "mint", "ServerIds": ["s1"], "Order": 0}
            ],
            "2": [
                {"Id": " b ", "Name": "  Second   Group  ", "Letter": "", "Color": "rose", "ServerIds": ["s2", "s2", "dm", "stars"], "Order": 5},
                {"Id": "a", "Name": "First Group", "Letter": "f", "Color": "invalid", "ServerIds": ["s3", "s2"], "Order": 1},
                {"Id": "a", "Name": "Duplicate", "ServerIds": ["s4"], "Order": 9},
                null
            ],
            "   ": [
                {"Id": "blank", "Name": "Ignored", "ServerIds": ["s9"], "Order": 0}
            ]
        }
    });
    fs::write(&path, serde_json::to_vec(&disk_json).unwrap()).unwrap();

    // Active account "1" reordered/replaced its own groups locally.
    let mut local = Settings {
        active_profile_id: Some("1".into()),
        ..Default::default()
    };
    local.server_groups.insert(
        "1".into(),
        vec![
            group("local-b", "B", &["s10"], 0),
            group("local-a", "A", &["s11"], 1),
        ],
    );

    local.merge_from_disk(&path);

    let one = &local.server_groups["1"];
    assert_eq!(one.len(), 2);
    assert_eq!(one[0].id.as_ref(), "local-b");
    assert_eq!(one[1].id.as_ref(), "local-a");

    let two = &local.server_groups["2"];
    assert_eq!(two.len(), 2, "duplicate and null entries dropped");
    assert_eq!(two[0].id.as_ref(), "a");
    assert_eq!(two[0].order, 0);
    assert_eq!(two[0].server_ids, vec![Id::from("s3"), Id::from("s2")]);
    assert_eq!(two[1].id.as_ref(), "b");
    assert_eq!(two[1].name, "Second Group");
    assert_eq!(two[1].order, 1);
    assert_eq!(
        two[1].server_ids,
        Vec::<Id>::new(),
        "s2 already claimed by group a; dm and stars are reserved"
    );
    assert!(!local.server_groups.contains_key("   "));
}

#[test]
fn merge_from_disk_preserves_empty_local_groups_for_active_account() {
    let temp = Temp::new();
    let path = temp.file("workspace.json");

    let mut disk = Settings::default();
    disk.server_groups
        .insert("1".into(), vec![group("g1", "Work", &["s1"], 0)]);
    disk.save(&path).unwrap();

    // Active account "1" intentionally deleted all of its groups (key exists, vec is empty).
    let mut active_deleted = Settings {
        active_profile_id: Some("1".into()),
        ..Default::default()
    };
    active_deleted.server_groups.insert("1".into(), Vec::new());
    active_deleted.save(&path).unwrap();

    assert_eq!(
        Settings::read(&path).unwrap().server_groups["1"],
        Vec::<ServerGroup>::new(),
        "empty local key means active account deleted all groups"
    );

    // An instance for active account "1" with NO local key inherits from disk.
    let mut fresh_seed = Settings {
        active_profile_id: Some("1".into()),
        ..Default::default()
    };
    fresh_seed
        .server_groups
        .insert("1".into(), vec![group("g2", "Home", &["s2"], 0)]);
    fresh_seed.save(&path).unwrap();

    let mut missing_local_key = Settings {
        active_profile_id: Some("1".into()),
        ..Default::default()
    };
    missing_local_key.merge_from_disk(&path);
    assert_eq!(missing_local_key.server_groups["1"].len(), 1);
    assert_eq!(missing_local_key.server_groups["1"][0].id.as_ref(), "g2");
}

#[test]
fn sequential_saves_from_two_instances_preserve_both_accounts_groups() {
    let temp = Temp::new();
    let path = temp.file("workspace.json");

    let mut first = Settings {
        active_profile_id: Some("1".into()),
        ..Default::default()
    };
    first
        .server_groups
        .insert("1".into(), vec![group("g1", "Alpha", &["101"], 0)]);
    first.save(&path).unwrap();

    let mut second = Settings::read(&path).unwrap();
    second.active_profile_id = Some("2".into());
    second
        .server_groups
        .insert("2".into(), vec![group("g2", "Beta", &["202"], 0)]);
    second.save(&path).unwrap();

    // First instance updates its own group (renaming/reordering) and saves again.
    first
        .server_groups
        .insert("1".into(), vec![group("g1b", "Alpha Two", &["102"], 0)]);
    first.save(&path).unwrap();

    let saved = Settings::read(&path).unwrap();
    assert_eq!(saved.server_groups["1"].len(), 1);
    assert_eq!(saved.server_groups["1"][0].id.as_ref(), "g1b");
    assert_eq!(saved.server_groups["2"].len(), 1);
    assert_eq!(saved.server_groups["2"][0].id.as_ref(), "g2");
}
