mod common;

use aaacord_state::settings::{Palette, ServerGroup, Settings, SoundPack};
use aaacord_types::Id;
use common::Temp;
use serde_json::json;
use std::fs;
use std::io;

#[test]
fn importing_legacy_appearance_keeps_the_local_wallpaper() {
    let temp = Temp::new();
    let path = temp.file("workspace.json");
    let mut settings = Settings::default();
    settings.background.enabled = true;
    settings.background.path = "C:/art/dusk.webp".into();
    let before = settings.background.clone();
    fs::write(&path, br#"{"Light":true,"Palette":3}"#).unwrap();
    settings.import_from(&path).unwrap();
    assert!(settings.light && settings.palette == Palette::Nord);
    assert_eq!(settings.background, before);

    fs::write(
        &path,
        br#"{"Background":{"Enabled":true,"Path":"C:/lake.jpg","Opacity":200}}"#,
    )
    .unwrap();
    settings.import_from(&path).unwrap();
    assert_eq!(settings.background.path, "C:/lake.jpg");
    assert_eq!(settings.background.opacity, 100);
}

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

#[test]
fn import_from_copies_preferences_merges_collections_and_preserves_runtime_state() {
    let temp = Temp::new();
    let source = temp.file("legacy-workspace.json");

    let fixture = json!({
        "Light": true,
        "Palette": 3,
        "ChatFont": "Inter",
        "Sidebar": 260.0,
        "Size": 15,
        "Compact": false,
        "SettingsRevision": 1,
        "AutoHistory": false,
        "LastAccountId": "42",
        "EmojiFavorites": ["🔥", "🎮", "🔥"],
        "EmojiUsage": {"🔥": 10, "🎮": 2},
        "Gifs": {"recent": ["gif-2"], "favorites": ["fav-1"]},
        "Profiles": {
            "42": {"Tabs": ["10", "11"], "Current": "10", "Stars": ["10"]}
        },
        "AccountTabs": {
            "42": {"Tabs": ["10", "11"], "Current": "10"},
            "": {"Tabs": ["ignored"]}
        },
        "ServerGroups": {
            "42": [
                {"Id": " g2 ", "Name": "  Friends   Hub ", "Letter": "", "Color": "mint", "ServerIds": ["s1", "dm"], "Order": 2},
                {"Id": "g1", "Name": "Dev", "Letter": "D", "Color": "blurple", "ServerIds": ["s1", "s2"], "Order": 0}
            ]
        },
        "Shortcuts": {
            "Find": {"Keys": "D1,D2", "Key": 0, "Mods": 0},
            "Theme": {"Keys": "", "Key": 98, "Mods": 0}
        }
    });
    let mut raw = vec![0xEF, 0xBB, 0xBF];
    raw.extend_from_slice(&serde_json::to_vec(&fixture).unwrap());
    fs::write(&source, &raw).unwrap();

    let mut current = Settings {
        active_profile_id: Some("99".into()),
        fresh_account_id: Some("99".into()),
        last_account_id: "existing".into(),
        emoji_favorites: vec!["✨".into(), "🔥".into()],
        gifs: Some(json!({"recent": ["gif-1"]})),
        ..Default::default()
    };
    current.emoji_usage.insert("🔥".into(), 12);
    current.emoji_usage.insert("✨".into(), 4);
    current
        .server_groups
        .insert("99".into(), vec![group("keep", "Keep", &["s99"], 0)]);

    let report = current.import_from(&source).unwrap();

    assert_eq!(report.profiles, 1);
    assert_eq!(report.account_tabs, 1);
    assert_eq!(report.server_groups, 2);
    assert_eq!(report.shortcuts, 2);
    assert_eq!(
        report.emoji_favorites, 1,
        "only 🎮 is new after deduplication"
    );

    // Runtime fields preserved.
    assert_eq!(current.active_profile_id.as_deref(), Some("99"));
    assert_eq!(current.fresh_account_id.as_deref(), Some("99"));

    // Preferences copied and normalized.
    assert!(current.light);
    assert_eq!(current.palette, Palette::from_number(3));
    assert_eq!(current.chat_font, "Inter");
    assert_eq!(current.sidebar, 260.0);
    assert_eq!(current.size, 15);
    assert!(!current.compact);
    assert_eq!(current.settings_revision, 2);
    assert!(current.auto_history);
    assert_eq!(current.last_account_id, "42");
    assert_eq!(current.shortcuts.len(), 2);

    // Merged collections.
    assert!(current.profiles.contains_key("42"));
    assert!(current.account_tabs.contains_key("42"));
    assert!(!current.account_tabs.contains_key(""));
    assert!(current.server_groups.contains_key("99"));
    let imported_groups = &current.server_groups["42"];
    assert_eq!(imported_groups.len(), 2);
    assert_eq!(imported_groups[0].id.as_ref(), "g1");
    assert_eq!(imported_groups[1].id.as_ref(), "g2");
    assert_eq!(imported_groups[1].name, "Friends Hub");
    assert_eq!(
        imported_groups[1].server_ids,
        Vec::<Id>::new(),
        "s1 deduplicated across groups and dm is reserved"
    );

    assert_eq!(current.emoji_favorites, vec!["✨", "🔥", "🎮"]);
    assert_eq!(current.emoji_usage["🔥"], 12);
    assert_eq!(current.emoji_usage["🎮"], 2);
    assert_eq!(current.emoji_usage["✨"], 4);
    assert_eq!(
        current.gifs,
        Some(json!({"recent": ["gif-1"], "favorites": ["fav-1"]}))
    );

    // Source file remains completely untouched.
    assert_eq!(fs::read(&source).unwrap(), raw);
}

#[test]
fn import_from_is_read_only_on_invalid_json_and_errors_on_missing_file() {
    let temp = Temp::new();
    let invalid = temp.file("bad.json");
    let bad_bytes = b"{not valid json".to_vec();
    fs::write(&invalid, &bad_bytes).unwrap();

    let mut settings = Settings::default();
    let err = settings.import_from(&invalid).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::InvalidData);
    assert!(invalid.exists(), "invalid source file must not be renamed");
    assert_eq!(fs::read(&invalid).unwrap(), bad_bytes);
    let entries: Vec<_> = fs::read_dir(temp.path()).unwrap().collect();
    assert_eq!(entries.len(), 1, "no backup/renamed file may be created");

    let missing = temp.file("does-not-exist.json");
    let err = settings.import_from(&missing).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::NotFound);
}

#[test]
fn import_from_keeps_the_sound_pack_unless_the_file_names_one() {
    let temp = Temp::new();
    let source = temp.file("legacy-workspace.json");
    let mut settings = Settings {
        sound_pack: SoundPack::Wood,
        ..Default::default()
    };
    fs::write(&source, br#"{"Light":true}"#).unwrap();
    settings.import_from(&source).unwrap();
    assert_eq!(settings.sound_pack, SoundPack::Wood);
    fs::write(&source, br#"{"SoundPack":"radio"}"#).unwrap();
    settings.import_from(&source).unwrap();
    assert_eq!(settings.sound_pack, SoundPack::Radio);
}
