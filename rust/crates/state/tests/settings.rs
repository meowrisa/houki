//! Cases from `PreferenceChecks`, `SafetyPacingChecks`, `HistoryQueueChecks`,
//! `NotificationSettingsChecks`, `ServerGroupChecks` and `AccountMenuChecks`.

mod common;

use aaacord_state::alerts::{AlertContext, Ping, should_alert};
use aaacord_state::palette::ServerGroupPalette;
use aaacord_state::settings::{
    AccountTabs, Alerts, Corner, Layout, MessageLogRetention, MicMode, Palette, ServerGroup,
    Settings, ShareOptions, UserStatus, WindowOpacity, assign_server, create_group, delete_group,
    move_group, rename_group, set_group_color, set_group_letter, sound,
};
use aaacord_state::shortcuts::Key;
use aaacord_state::{IndexSet, Room};
use aaacord_types::{Channel, Id, Post, RoomKind};
use common::{Temp, now};

fn read(json: &str) -> Settings {
    Settings::from_json(json.as_bytes()).unwrap()
}

#[test]
fn transparent_backgrounds_require_opt_in() {
    let mut settings = read("{}");
    assert!(!settings.transparent_backgrounds.0);
    settings.transparent_backgrounds.0 = true;
    let saved = serde_json::to_vec(&settings).unwrap();
    assert!(
        Settings::from_json(&saved)
            .unwrap()
            .transparent_backgrounds
            .0
    );
}

fn ids(values: &[&str]) -> Vec<Id> {
    values.iter().map(|&v| v.into()).collect()
}

#[test]
fn safety_defaults_survive_an_upgrade() {
    for settings in [
        Settings::default(),
        read(r#"{"Light":true,"ShowStatus":true}"#),
    ] {
        assert!(!settings.report_typing && !settings.connect_on_startup && settings.auto_reconnect);
        assert!(!settings.remote_images && !settings.message_log);
    }
}

#[test]
fn settings_revision_migrates_auto_history() {
    let upgraded = read(r#"{"Light":true}"#);
    assert!(upgraded.auto_history && upgraded.settings_revision == 2);
    let old = read(r#"{"AutoHistory":false,"SettingsRevision":1}"#);
    assert!(old.auto_history && old.settings_revision == 2);
    assert!(!read(r#"{"AutoHistory":false,"SettingsRevision":2}"#).auto_history);
}

#[test]
fn bounds_and_local_fonts() {
    let mut settings = Settings {
        size: 99,
        avatar_size: -5,
        chat_font: r"\\network\font".into(),
        sidebar: f64::NAN,
        tab_width: 10000,
        ..Default::default()
    };
    settings.normalize();
    assert_eq!(
        (
            settings.size,
            settings.avatar_size,
            settings.tab_width,
            settings.sidebar
        ),
        (24, 16, 260, 215.0)
    );
    assert_eq!(settings.chat_font, "Segoe UI");
    let mut font = Settings {
        chat_font: "Arial".into(),
        sound_volume: -5,
        ..Default::default()
    };
    font.normalize();
    assert_eq!((font.chat_font.as_str(), font.sound_volume), ("Arial", 0));
    let twice = {
        let mut copy = font.clone();
        copy.normalize();
        copy
    };
    assert_eq!(twice, font);
}

#[test]
fn null_and_missing_fields_take_their_defaults() {
    let settings = read(
        r#"{"Avatars":null,"Size":null,"LastAccountId":null,"Audio":null,"Profiles":{"demo":{"Tabs":null,
            "SplitFraction":null,"Current":null},"other":null},"EmojiFavorites":[null,"a"],"Shortcuts":{"Help":null},
            "AccountTabs":{"1":null,"":{"Tabs":[]}},"Gifs":null}"#,
    );
    assert!(
        settings.avatars && settings.audio.talk_key == Key::F8 && settings.shortcuts.is_empty()
    );
    assert_eq!(settings.size, 13);
    assert_eq!(settings.profiles["demo"], Layout::default());
    assert_eq!(settings.profiles["other"], Layout::default());
    assert_eq!(settings.emoji_favorites, ["a"]);
    assert!(settings.account_tabs.keys().all(String::is_empty));
    assert_eq!(read("null"), Settings::default());
    assert_eq!(read("\u{FEFF}{\"Size\":20}").size, 20);
}

#[test]
fn unknown_fields_survive_a_round_trip() {
    let json = r##"{"Future":{"nested":[1,null]},"size":3,"Profiles":{"demo":{"Panes":2}},
        "Audio":{"Echo":true},"Sharing":{"Hdr":1},"AccountTabs":{"1":{"Pinned":["x"]}},
        "ServerGroups":{"demo":[{"Id":"g","Name":"G","Emoji":"x"}]},"Gifs":{"ApiKey":"k","Later":1}}"##;
    let written = serde_json::to_value(read(json)).unwrap();
    assert_eq!(written["Future"]["nested"], serde_json::json!([1, null]));
    // Names are case sensitive, as in C#.
    assert_eq!(
        (&written["size"], &written["Size"]),
        (&3.into(), &13.into())
    );
    assert_eq!(written["Profiles"]["demo"]["Panes"], 2);
    assert_eq!(written["Audio"]["Echo"], true);
    assert_eq!(written["Sharing"]["Hdr"], 1);
    assert_eq!(written["AccountTabs"]["1"]["Pinned"][0], "x");
    assert_eq!(written["ServerGroups"]["demo"][0]["Emoji"], "x");
    assert_eq!(written["Gifs"]["Later"], 1);
}

#[test]
fn enums_are_numbers_and_undefined_ones_fall_back() {
    let settings = read(r#"{"Palette":99,"Follow":-1,"Presence":2,"Notify":7,"Audio":{"Mode":9}}"#);
    assert_eq!(settings.palette, Palette::Relay);
    assert_eq!(settings.presence, UserStatus::DoNotDisturb);
    assert_eq!(settings.notify, Alerts::Off);
    assert_eq!(settings.audio.mode, MicMode::PushToTalk);
    assert!(!settings.notify_direct_messages && !settings.notify_mentions);
    let written = serde_json::to_value(&settings).unwrap();
    assert_eq!(
        (
            &written["Palette"],
            &written["Presence"],
            &written["Notify"]
        ),
        (&0.into(), &2.into(), &2.into())
    );
}

#[test]
fn invalid_files_are_moved_aside() {
    for bad in [
        "",
        "{",
        "[]",
        r#"{"Size":"13"}"#,
        r#"{"Size":13.5}"#,
        r#"{"Light":1}"#,
        r#"{"Palette":"Nord"}"#,
    ] {
        let temp = Temp::new();
        let path = temp.file("workspace.json");
        std::fs::write(&path, bad).unwrap();
        assert_eq!(Settings::read(&path).unwrap(), Settings::default(), "{bad}");
        assert!(!path.exists(), "{bad}");
        let moved: Vec<_> = std::fs::read_dir(temp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        assert_eq!(moved.len(), 1);
        let name = moved[0].to_string_lossy().into_owned();
        let ticks = name.strip_prefix("workspace.json.invalid-").unwrap();
        // .NET ticks for any date in this century.
        assert!(
            ticks.len() == 18 && ticks.bytes().all(|b| b.is_ascii_digit()),
            "{name}"
        );
        assert_eq!(std::fs::read_to_string(temp.file(&name)).unwrap(), bad);
    }
}

#[test]
fn saving_is_atomic_and_round_trips() {
    let temp = Temp::new();
    let path = temp.file("nested").join("workspace.json");
    assert_eq!(Settings::read(&path).unwrap(), Settings::default());
    let mut settings = Settings {
        light: true,
        palette: Palette::Nord,
        last_account_id: "7".into(),
        ..Default::default()
    };
    settings.profile_mut("demo").tabs = ids(&["studio/general"]);
    settings.server_groups_mut("demo").push(ServerGroup {
        id: "g1".into(),
        name: "Creative".into(),
        letter: "CR".into(),
        color: "#112233".into(),
        server_ids: ids(&["studio", "fm"]),
        ..Default::default()
    });
    settings.save(&path).unwrap();
    settings.save(&path).unwrap();
    let files = std::fs::read_dir(path.parent().unwrap()).unwrap().count();
    assert_eq!(files, 1, "no temporary files left behind");
    let loaded = Settings::read(&path).unwrap();
    assert_eq!(loaded, settings);
    assert_eq!(
        loaded.server_groups_of("demo")[0].server_ids,
        ids(&["studio", "fm"])
    );
    assert!(loaded.server_groups_of("other").is_empty());
}

#[test]
fn an_unreadable_file_is_an_error_not_a_reset() {
    let temp = Temp::new();
    // A directory where the file should be cannot be read, and must not be moved aside.
    let path = temp.file("workspace.json");
    std::fs::create_dir(&path).unwrap();
    assert!(Settings::read(&path).is_err());
    assert!(path.is_dir());
}

#[test]
fn instances_merge_each_others_accounts() {
    let temp = Temp::new();
    let path = temp.file("workspace.json");
    let layout = |tab: &str| Layout {
        tabs: ids(&[tab]),
        current: Some(tab.into()),
        ..Default::default()
    };
    let tabs = |tab: &str| AccountTabs {
        tabs: ids(&[tab]),
        current: Some(tab.into()),
        ..Default::default()
    };
    let mut first = Settings {
        last_account_id: "1".into(),
        active_profile_id: Some("1".into()),
        ..Default::default()
    };
    for (id, tab) in [("1", "82"), ("2", "83")] {
        first.profiles.insert(id.into(), layout(tab));
        first.account_tabs.insert(id.into(), tabs(tab));
    }
    first.save(&path).unwrap();

    let mut second = Settings::read(&path).unwrap();
    second.active_profile_id = Some("2".into());
    second.last_account_id = "2".into();
    second.profiles.insert("2".into(), layout("84"));
    second.account_tabs.insert("2".into(), tabs("84"));
    second.profile_mut("1").tabs = ids(&["99"]);
    second.save(&path).unwrap();
    let disk = Settings::read(&path).unwrap();
    assert_eq!(
        disk.profiles["1"].tabs,
        ids(&["82"]),
        "another account comes from disk"
    );
    assert_eq!(disk.profiles["2"].tabs, ids(&["84"]));
    assert_eq!(disk.account_tabs["1"].tabs, ids(&["82"]));
    assert_eq!(disk.account_tabs["2"].tabs, ids(&["84"]));
    assert_eq!(disk.last_account_id, "2");

    let mut offline = Settings::read(&path).unwrap();
    offline.active_profile_id = Some("demo".into());
    offline.last_account_id.clear();
    offline.save(&path).unwrap();
    assert_eq!(Settings::read(&path).unwrap().last_account_id, "2");

    let mut fresh = Settings::read(&path).unwrap();
    fresh.active_profile_id = Some("2".into());
    fresh.fresh_account_id = Some("2".into());
    fresh.profile_mut("2").tabs = ids(&["82"]);
    fresh.profile_mut("2").current = Some("82".into());
    fresh.save(&path).unwrap();
    let after = Settings::read(&path).unwrap();
    assert_eq!(
        after.account_tabs["2"].tabs,
        ids(&["84"]),
        "a fresh session keeps the saved tabs"
    );
    assert_eq!(after.account_tabs["2"].current.as_deref(), Some("84"));
    assert_eq!(
        after.profiles["2"].tabs,
        ids(&["82"]),
        "but still writes its layout"
    );
}

#[test]
fn account_tabs_switching() {
    let mut settings = Settings::default();
    settings.profile_mut("5").tabs = ids(&["a"]);
    settings.prepare_fresh_account_tabs("5");
    assert!(settings.profile_mut("5").tabs.is_empty());
    assert_eq!(settings.account_tabs["5"].tabs, ids(&["a"]));
    settings.apply_saved_tabs("5");
    assert_eq!(settings.profile_mut("5").tabs, ids(&["a"]));
    settings.restore = false;
    settings.remember_account_tabs("5", &ids(&["b"]), None);
    assert!(settings.account_tabs["5"].tabs.is_empty());
    settings.remember_account_tabs("demo", &ids(&["b"]), None);
    assert!(!settings.account_tabs.contains_key("demo"));
}

#[test]
fn server_group_colors_and_names() {
    assert_eq!(
        ServerGroupPalette::try_normalize("#abc").as_deref(),
        Some("#AABBCC")
    );
    assert_eq!(
        ServerGroupPalette::try_normalize("mint").as_deref(),
        Some("#3BA55D")
    );
    assert_eq!(
        ServerGroupPalette::try_normalize("5865f2").as_deref(),
        Some("#5865F2")
    );
    for bad in ["nope", "#12345", "", "  ", "#ggg"] {
        assert_eq!(ServerGroupPalette::try_normalize(bad), None, "{bad}");
    }
    assert_eq!(
        ServerGroupPalette::normalize("bogus", 1),
        ServerGroupPalette::for_index(1)
    );
    assert_eq!(ServerGroupPalette::for_index(-1), "#7F8C8D");
    assert_eq!(ServerGroupPalette::color("#5865F2"), 0x5865F2);
    assert_eq!(ServerGroupPalette::contrast_color("#000000"), 0xFFFFFF);
    assert_eq!(ServerGroupPalette::contrast_color("#FFFFFF"), 0x1E1F22);
    assert_eq!(ServerGroup::clean_name("  a\n b  "), "a b");
    assert_eq!(
        ServerGroup::clean_name(&"x".repeat(60)).len(),
        ServerGroup::MAX_NAME_LENGTH
    );
    assert_eq!(ServerGroup::clean_name("   "), "");
    assert_eq!(
        ServerGroup::clean_name(&format!("{}🎮", "x".repeat(39))),
        "x".repeat(39)
    );
    assert_eq!(ServerGroup::clean_letter("", "night shift"), "N");
    assert_eq!(ServerGroup::clean_letter("abc", "x"), "ab");
    assert_eq!(ServerGroup::clean_letter("🎮🔥x", "x"), "🎮🔥");
    assert_eq!(ServerGroup::clean_letter("  ", "x"), "X");
}

#[test]
fn stored_server_groups_normalize() {
    let settings = read(
        r#"{"ServerGroups":{"demo":[
            {"Id":" b ","Name":"  Games   Night  ","Letter":"  abc  ","Color":"rose","ServerIds":["studio","studio","dm","stars","","  dev  "],"Order":2},
            {"Id":"a","Name":"","Letter":"","Color":"not-a-color","ServerIds":["dev","fm"],"Order":1},
            {"Id":"a","Name":"Duplicate","ServerIds":["studio"],"Order":3},
            {"Id":"  ","Name":"No id","ServerIds":["studio"],"Order":0},
            null,{"Id":"n","Name":"N","ServerIds":null,"Order":9}],"":[],"gone":null}}"#,
    );
    let groups = settings.server_groups_of("demo");
    assert_eq!(groups.len(), 3);
    assert_eq!(
        (
            &*groups[0].id,
            groups[0].name.as_str(),
            groups[0].letter.as_str(),
            groups[0].order
        ),
        ("a", "Group", "G", 0)
    );
    assert_eq!(groups[0].color, ServerGroupPalette::for_index(0));
    assert_eq!(groups[0].server_ids, ids(&["dev", "fm"]));
    assert_eq!(
        (
            &*groups[1].id,
            groups[1].name.as_str(),
            groups[1].letter.as_str()
        ),
        ("b", "Games Night", "ab")
    );
    assert_eq!((groups[1].color.as_str(), groups[1].order), ("#ED4245", 1));
    assert_eq!(groups[1].server_ids, ids(&["studio"]));
    assert!(groups[2].server_ids.is_empty());
    assert_eq!(settings.server_groups.keys().collect::<Vec<_>>(), ["demo"]);
}

#[test]
fn server_group_operations() {
    let mut groups = Vec::new();
    let creative = create_group(&mut groups, "  Creative ", Some("studio"));
    let tools = create_group(&mut groups, "", None);
    assert!(creative != tools && creative.len() == 9 && creative.starts_with('g'));
    assert_eq!(
        (
            groups[1].name.as_str(),
            groups[1].letter.as_str(),
            groups[1].order
        ),
        ("Group", "G", 1)
    );
    assert!(assign_server(&mut groups, "studio", &tools));
    assert!(!assign_server(&mut groups, "studio", &tools));
    assert!(!assign_server(&mut groups, "studio", "missing"));
    assert!(groups[0].server_ids.is_empty() && groups[1].server_ids == ids(&["studio"]));
    assert!(!move_group(&mut groups, &creative, -1) && !move_group(&mut groups, &tools, 1));
    assert!(move_group(&mut groups, &tools, -1));
    assert_eq!(
        (&groups[0].id, groups[0].order, groups[1].order),
        (&tools, 0, 1)
    );
    assert!(!rename_group(&mut groups, &tools, "   "));
    assert!(rename_group(&mut groups, &tools, "Utilities"));
    assert_eq!(groups[0].letter, "U", "a default initial follows the name");
    assert!(set_group_letter(&mut groups, &tools, "abc").is_err());
    assert!(set_group_letter(&mut groups, &tools, "🎮").is_ok());
    assert!(rename_group(&mut groups, &tools, "Art"));
    assert_eq!(groups[0].letter, "🎮");
    assert!(set_group_letter(&mut groups, &tools, "").is_ok());
    assert_eq!(groups[0].letter, "A");
    assert!(set_group_color(&mut groups, &tools, "nope").is_err());
    assert!(set_group_color(&mut groups, &tools, "#12ab34").is_ok());
    assert_eq!(groups[0].color, "#12AB34");
    assert!(delete_group(&mut groups, &tools));
    assert!(!delete_group(&mut groups, &tools));
    assert_eq!(groups[0].order, 0);
}

#[test]
fn notification_sound_choices() {
    for (input, expected) in [
        ("", ""),
        ("  ", ""),
        ("none", "none"),
        ("Ping", "cue:Ping"),
        ("Mention", "cue:Mention"),
        ("cue:Disconnect", "cue:Disconnect"),
        (r"C:\sounds\a.wav", r"C:\sounds\a.wav"),
        (r"C:\sounds\a.mp3", ""),
        ("bad\u{1}.wav", ""),
        (r"\\host\share\a.wav", ""),
        ("//host/a.wav", ""),
    ] {
        assert_eq!(sound::normalize(input), expected, "{input:?}");
    }
    assert!(
        sound::is_custom(r"C:\a.wav") && !sound::is_custom("cue:Ping") && !sound::is_custom("none")
    );
    assert_eq!(Settings::default().sound_volume, 100);
    assert_eq!(read(r#"{"SoundVolume":150}"#).sound_volume, 100);
}

#[test]
fn which_messages_alert() {
    let layout = Layout::default();
    let mut settings = Settings {
        notify: Alerts::All,
        ..Default::default()
    };
    let mut channel = Channel::new("999", "general", RoomKind::Text);
    channel.guild_id = Some("1".into());
    let room = Room::new(channel);
    let dm = Room::new(Channel::new("998", "Mika", RoomKind::Dm));
    let ping = Post::new("1", "102", "Mika", "hello", now());
    let mut everyone = Post::new("2", "102", "Mika", "hey", now());
    everyone.mentioned_everyone = true;
    let context = AlertContext {
        self_id: "demo",
        ..Default::default()
    };
    let pinged = |ping| AlertContext {
        ping: Some(ping),
        ..context
    };
    let direct = pinged(Ping::You);
    let role = pinged(Ping::Role);
    let broad = pinged(Ping::Everyone);
    let alert = |s: &Settings, r: &Room, p: &Post, c| should_alert(s, &layout, r, p, c);

    assert!(
        !alert(&settings, &room, &ping, context),
        "server messages stay quiet by default"
    );
    assert!(alert(&settings, &room, &everyone, broad));
    assert!(!alert(&settings, &room, &ping, role), "roles are opt-in");
    settings.notify_roles.0 = true;
    assert!(alert(&settings, &room, &ping, role));
    settings.notify_roles.0 = false;
    assert!(alert(&settings, &dm, &ping, context));
    settings.notify_direct_messages = false;
    assert!(!alert(&settings, &dm, &ping, context));
    settings.notify_everyone = false;
    assert!(!alert(&settings, &room, &everyone, broad));
    assert!(
        alert(&settings, &room, &everyone, direct),
        "one that also names the reader is theirs"
    );
    assert!(alert(&settings, &room, &ping, direct));
    settings.notify_mentions = false;
    assert!(!alert(&settings, &room, &ping, direct));
    settings.notify_server_messages = true;
    assert!(alert(&settings, &room, &ping, context));
    assert!(
        !alert(&settings, &room, &everyone, broad),
        "each kind has its own switch"
    );
    assert!(!alert(
        &settings,
        &room,
        &ping,
        AlertContext {
            self_id: "102",
            ..context
        }
    ));
    assert!(!alert(
        &settings,
        &room,
        &ping,
        AlertContext {
            app_focused: true,
            ..context
        }
    ));
    settings.notify_when_focused = true;
    assert!(alert(
        &settings,
        &room,
        &ping,
        AlertContext {
            app_focused: true,
            ..context
        }
    ));
    assert!(!alert(
        &settings,
        &room,
        &ping,
        AlertContext {
            app_focused: true,
            room_active: true,
            ..context
        }
    ));
    let muted = Layout {
        muted: IndexSet::from_iter(["1".into()]),
        ..Default::default()
    };
    assert!(!should_alert(&settings, &muted, &room, &ping, context));

    // Servers that are no favorite can be kept quiet; direct messages are not servers.
    let mut chosen = settings.clone();
    chosen.notify_favorites_only.0 = true;
    let saved = serde_json::to_vec(&chosen).unwrap();
    assert!(Settings::from_json(&saved).unwrap().notify_favorites_only.0);
    chosen.notify_direct_messages = true;
    assert!(!alert(&chosen, &room, &ping, context));
    assert!(alert(&chosen, &dm, &ping, context));
    let guild = room
        .channel
        .guild_id
        .clone()
        .unwrap_or(room.group_id.clone());
    let favorite = Layout {
        favorite_servers: std::iter::once(guild).collect(),
        ..Default::default()
    };
    assert!(should_alert(&chosen, &favorite, &room, &ping, context));
    for silenced in [
        Settings {
            notify_none: true,
            ..settings.clone()
        },
        Settings {
            notify: Alerts::Off,
            ..settings.clone()
        },
        Settings {
            presence: UserStatus::DoNotDisturb,
            ..settings.clone()
        },
    ] {
        assert!(!alert(&silenced, &room, &ping, context));
    }
}

#[test]
fn share_options() {
    assert_eq!(
        ShareOptions::live(1080, true, 24),
        ShareOptions {
            height: 1080,
            fps: 30,
            ..Default::default()
        }
    );
    assert_eq!(ShareOptions::live(720, true, 60).live_bitrate(), 3_750_000);
    assert_eq!(ShareOptions::default().preset(), 0);
    assert_eq!(ShareOptions::default().with_preset(2).preset(), 2);
    assert_eq!(
        ShareOptions {
            quality: 41,
            ..Default::default()
        }
        .preset(),
        4
    );
}

#[test]
fn development_data_stays_out_of_the_installed_client() {
    let dev = aaacord_state::settings::default_dir().unwrap();
    #[cfg(not(target_os = "linux"))]
    assert!(dev.ends_with("aaacord-rust-dev"));
    #[cfg(target_os = "linux")]
    assert!(dev.is_absolute() && dev.ends_with("houki"));
}

#[test]
fn mute_sounds_are_on_unless_turned_off_and_stored_only_then() {
    assert!(read("{}").mute_sounds.0);
    let untouched = serde_json::to_value(Settings::default()).unwrap();
    assert!(untouched.get("MuteSounds").is_none());
    let off = read(r#"{"MuteSounds":false,"Future":1}"#);
    assert!(!off.mute_sounds.0);
    let written = serde_json::to_value(&off).unwrap();
    assert_eq!(written["MuteSounds"], false);
    assert_eq!(written["Future"], 1);
    for odd in [r#"{"MuteSounds":null}"#, r#"{"MuteSounds":"no"}"#] {
        assert!(read(odd).mute_sounds.0, "{odd}");
    }
}

#[test]
fn reads_are_reported_unless_turned_off() {
    assert!(read("{}").report_read.0);
    let off = read(r#"{"ReportRead":false}"#);
    assert_eq!(serde_json::to_value(&off).unwrap()["ReportRead"], false);
}

#[test]
fn automatic_updates_default_on_and_round_trip() {
    for mut settings in [Settings::default(), read("{}")] {
        assert!(settings.check_for_updates.0);
        assert!(
            serde_json::to_value(&settings)
                .unwrap()
                .get("CheckForUpdates")
                .is_none()
        );
        settings.check_for_updates.0 = false;
        let saved = serde_json::to_string(&settings).unwrap();
        assert_eq!(
            serde_json::to_value(&settings).unwrap()["CheckForUpdates"],
            false
        );
        let restored = read(&saved);
        assert!(!restored.check_for_updates.0);
        assert_eq!(read(&serde_json::to_string(&restored).unwrap()), restored);
    }
}

#[test]
fn a_byte_order_mark_is_skipped() {
    let settings = Settings::from_json(b"\xEF\xBB\xBF{\"Light\":true}").unwrap();
    assert!(settings.light);
}

#[test]
fn the_popup_corner_defaults_to_bottom_right_and_round_trips() {
    for json in [
        "{}",
        r#"{"PopupCorner":null}"#,
        r#"{"PopupCorner":99}"#,
        r#"{"PopupCorner":"top"}"#,
    ] {
        assert_eq!(read(json).popup_corner, Corner::BottomRight, "{json}");
    }
    let saved = serde_json::to_value(Settings::default()).unwrap();
    assert!(saved.get("PopupCorner").is_none());
    for corner in [Corner::BottomLeft, Corner::TopRight, Corner::TopLeft] {
        let settings = Settings {
            popup_corner: corner,
            ..Default::default()
        };
        let saved = serde_json::to_vec(&settings).unwrap();
        assert_eq!(Settings::from_json(&saved).unwrap().popup_corner, corner);
    }
}

#[test]
fn window_opacity_clamps_and_honors_legacy_transparency() {
    assert_eq!(read("{}").window_opacity, WindowOpacity(100));
    assert!(
        serde_json::to_value(Settings::default())
            .unwrap()
            .get("WindowOpacity")
            .is_none()
    );
    assert_eq!(Settings::default().effective_window_opacity(), 100);
    assert!(!Settings::default().is_window_transparent());

    let legacy = read(r#"{"TransparentBackgrounds":true}"#);
    assert_eq!(legacy.effective_window_opacity(), 82);
    assert!(legacy.is_window_transparent());

    let explicit = read(r#"{"WindowOpacity":65}"#);
    assert_eq!(explicit.window_opacity, WindowOpacity(65));
    assert_eq!(explicit.effective_window_opacity(), 65);
    assert!(explicit.is_window_transparent());
    assert_eq!(
        serde_json::to_value(&explicit).unwrap()["WindowOpacity"],
        serde_json::json!(65)
    );

    let opaque = read(r#"{"WindowOpacity":100,"TransparentBackgrounds":false}"#);
    assert_eq!(opaque.effective_window_opacity(), 100);
    assert!(!opaque.is_window_transparent());

    assert_eq!(read(r#"{"WindowOpacity":5}"#).window_opacity.0, 20);
    assert_eq!(read(r#"{"WindowOpacity":150}"#).window_opacity.0, 100);
    let mut direct = Settings {
        window_opacity: WindowOpacity(-10),
        ..Default::default()
    };
    direct.normalize();
    assert_eq!(direct.window_opacity.0, 20);
    direct.set_window_opacity(70);
    assert_eq!(direct.window_opacity.0, 70);
    assert!(direct.transparent_backgrounds.0);
    direct.set_window_opacity(100);
    assert_eq!(direct.window_opacity.0, 100);
    assert!(!direct.transparent_backgrounds.0);
}

#[test]
fn message_log_retention_round_trips_and_reads_strings() {
    assert_eq!(
        Settings::default().message_log_retention,
        MessageLogRetention::OnClose
    );
    let untouched = serde_json::to_value(Settings::default()).unwrap();
    assert!(untouched.get("MessageLogRetention").is_none());
    for retention in MessageLogRetention::ALL {
        let settings = Settings {
            message_log_retention: retention,
            ..Default::default()
        };
        let written = serde_json::to_value(&settings).unwrap();
        if retention == MessageLogRetention::OnClose {
            assert!(written.get("MessageLogRetention").is_none());
        } else {
            assert_eq!(
                written["MessageLogRetention"],
                serde_json::json!(retention as i32)
            );
        }
        let saved = serde_json::to_vec(&settings).unwrap();
        let restored = Settings::from_json(&saved).unwrap();
        assert_eq!(restored.message_log_retention, retention);
    }
    assert_eq!(
        read(r#"{"MessageLogRetention":"Days7"}"#).message_log_retention,
        MessageLogRetention::Days7
    );
    for json in [
        r#"{"MessageLogRetention":99}"#,
        r#"{"MessageLogRetention":"bogus"}"#,
    ] {
        assert_eq!(
            read(json).message_log_retention,
            MessageLogRetention::OnClose,
            "{json}"
        );
    }
}

#[test]
fn message_log_retention_labels_ages_and_persistence() {
    assert_eq!(
        MessageLogRetention::ALL.map(MessageLogRetention::label),
        ["Clear on close", "3 days", "7 days", "1 month", "Never"]
    );
    assert_eq!(MessageLogRetention::OnClose.max_age_secs(), None);
    assert_eq!(MessageLogRetention::Days3.max_age_secs(), Some(3 * 86_400));
    assert_eq!(MessageLogRetention::Days7.max_age_secs(), Some(7 * 86_400));
    assert_eq!(
        MessageLogRetention::Month1.max_age_secs(),
        Some(30 * 86_400)
    );
    assert_eq!(MessageLogRetention::Never.max_age_secs(), None);
    assert!(!MessageLogRetention::OnClose.persists());
    assert!(MessageLogRetention::Days3.persists());
    assert!(MessageLogRetention::Days7.persists());
    assert!(MessageLogRetention::Month1.persists());
    assert!(MessageLogRetention::Never.persists());
}
