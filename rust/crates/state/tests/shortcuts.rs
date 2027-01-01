//! Shortcut cases from `PreferenceChecks`.

use aaacord_state::Settings;
use aaacord_state::settings::{MicMode, VoiceOptions};
use aaacord_state::shortcuts::{
    Action, Chord, Command, Key, Mods, command, conflict, multi_command,
};

fn bound(pairs: &[(&str, Chord)]) -> Settings {
    let mut settings = Settings::default();
    for (id, chord) in pairs {
        settings.shortcuts.insert((*id).into(), chord.clone());
    }
    settings
}

fn keys(names: &str) -> Chord {
    Chord {
        keys: names.into(),
        ..Default::default()
    }
}

fn error(settings: &Settings) -> String {
    conflict(settings).expect("a conflict")
}

#[test]
fn defaults_do_not_conflict() {
    assert_eq!(conflict(&Settings::default()), None);
    assert_eq!(Action::ALL.len(), 28);
    for &action in Action::ALL {
        assert!(action.default_chord().allowed(), "{action:?}");
        assert_eq!(Action::from_id(action.id()), Some(action));
    }
}

#[test]
fn multi_key_chords() {
    let multi = keys("D1,D2,D3");
    assert!(multi.is_multi() && multi.allowed());
    assert_eq!(multi.key_list(), [Key(35), Key(36), Key(37)]);
    assert_eq!(multi.to_string(), "1 + 2 + 3");
    assert_eq!(conflict(&bound(&[("Help", multi.clone())])), None);
    assert!(error(&bound(&[("Help", multi.clone()), ("Refresh", multi)])).contains("already uses"));
    let (forward, reversed) = (keys("D1,D2"), keys("D2,D1"));
    assert_eq!(forward, reversed);
    assert_eq!(reversed.to_string(), "1 + 2");
    assert!(error(&bound(&[("Help", forward), ("Refresh", reversed)])).contains("already uses"));
    assert!(
        !keys("D1").allowed() && !keys("D1,D2,D3,D4,D5").allowed() && !keys("D1,Escape").allowed()
    );
    assert_eq!(
        Chord::from_keys(&[Key(36), Key(35)], Mods::NONE).keys,
        "D1,D2"
    );
    assert_eq!(
        Chord::from_keys(&[Key::K], Mods::CONTROL),
        Chord::new(Key::K, Mods::CONTROL)
    );
}

#[test]
fn conflicts_are_explained() {
    let chord = |key, mods| bound(&[("Help", Chord::new(key, mods))]);
    assert_eq!(
        error(&chord(Key::F8, Mods::NONE)),
        "F8 conflicts with the push-to-talk key (F8)."
    );
    assert_eq!(
        error(&chord(Key::K, Mods::CONTROL)),
        "Find channel or DM already uses Ctrl+K."
    );
    assert!(error(&chord(Key::A, Mods::NONE)).contains("multiple keys"));
    assert_eq!(
        error(&chord(Key::D1, Mods::CONTROL)),
        "Ctrl+1 through Ctrl+9 select tabs."
    );
    assert_eq!(conflict(&chord(Key::F11, Mods::NONE)), None);
    assert!(!Chord::new(Key::F4, Mods::ALT).allowed());
    assert!(!Chord::new(Key::K, Mods::CONTROL | Mods::WINDOWS).allowed());
    let mut ptt = chord(Key::INSERT, Mods::CONTROL);
    ptt.audio = VoiceOptions {
        mode: MicMode::PushToTalk,
        talk_key: Key::INSERT,
        ..Default::default()
    };
    assert!(error(&ptt).contains("talk"), "covers every talk key");
    ptt.audio.mode = MicMode::VoiceActivity;
    assert_eq!(conflict(&ptt), None);
}

#[test]
fn normalization_keeps_good_custom_bindings_and_drops_bad_ones() {
    let mut custom = bound(&[
        ("Help", Chord::new(Key::F9, Mods::NONE)),
        ("Refresh", keys("D1,D2,D3")),
    ]);
    custom.normalize();
    assert_eq!(custom.shortcuts["Help"], Chord::new(Key::F9, Mods::NONE));
    assert_eq!(custom.shortcuts["Refresh"], keys("D1,D2,D3"));

    let mut clash = bound(&[("Help", Chord::new(Key::K, Mods::CONTROL))]);
    clash.normalize();
    assert!(clash.shortcuts.is_empty() && conflict(&clash).is_none());

    // A custom binding that takes a later action's default loses to that default.
    let mut shadow = bound(&[("Switch", Chord::new(Key::L, Mods::CONTROL))]);
    shadow.normalize();
    assert!(shadow.shortcuts.is_empty());

    let mut talk = bound(&[("Help", Chord::new(Key::F9, Mods::NONE))]);
    talk.audio.talk_key = Key::F9;
    talk.normalize();
    assert!(talk.shortcuts.is_empty());

    let mut unbound = bound(&[("Theme", Chord::default())]);
    unbound.normalize();
    assert_eq!(Action::Theme.chord(&unbound), Chord::default());
}

#[test]
fn labels() {
    let label = |key| Chord::new(key, Mods::CONTROL).to_string();
    assert_eq!(label(Key::OEM_COMMA), "Ctrl+,");
    assert_eq!(label(Key::OEM_1), "Ctrl+;");
    assert_eq!(label(Key::OEM_QUOTES), "Ctrl+'");
    assert_eq!(label(Key::OEM_MINUS), "Ctrl+−");
    assert_eq!(
        Chord::new(Key::TAB, Mods::new(true, true, true)).to_string(),
        "Ctrl+Shift+Alt+Tab"
    );
    assert_eq!(Chord::new(Key::NONE, Mods::CONTROL).to_string(), "");
}

#[test]
fn key_numbers_names_and_tokens() {
    assert_eq!(
        (
            Key::A.0,
            Key::D0.0,
            Key::F1.0,
            Key::F24.0,
            Key::OEM_PLUS.0,
            Key::LEFT.0
        ),
        (44, 34, 90, 113, 141, 23)
    );
    for value in 0..=172 {
        let key = Key(value);
        assert_eq!(Key::parse(&key.name()), Some(key), "{value}");
        if let Some(token) = key.token() {
            assert_eq!(Key::from_token(token), Some(key), "{token}");
        }
    }
    assert_eq!(Key::parse(" Enter "), Some(Key::ENTER));
    assert_eq!(Key::parse("Return"), Some(Key::ENTER));
    assert_eq!(Key::parse("44"), Some(Key::A));
    assert_eq!(Key::parse("nope"), None);
    assert_eq!(Key::from_token("K"), Some(Key::K));
    assert_eq!(Key::from_token("f5"), Some(Key::F5));
    assert_eq!((Key::K.token(), Key(35).token()), (Some("k"), Some("1")));
}

#[test]
fn stored_chords_use_wpf_numbers() {
    let chord = Chord::new(Key::B, Mods::CONTROL | Mods::SHIFT);
    assert_eq!(
        serde_json::to_string(&chord).unwrap(),
        r#"{"Keys":"","Key":45,"Mods":6}"#
    );
    let stored: Chord = serde_json::from_str(
        r#"{"Keys":null,"Multi":false,"KeyList":[45],"Allowed":true,"Key":45,"Mods":6}"#,
    )
    .unwrap();
    assert_eq!(stored, chord);
}

#[test]
fn key_presses_resolve_to_commands() {
    let settings = Settings::default();
    let run = |key, mods| command(&settings, &Chord::new(key, mods));
    assert_eq!(
        run(Key::K, Mods::CONTROL),
        Some(Command::Run(Action::Switch))
    );
    assert_eq!(run(Key::D1, Mods::CONTROL), Some(Command::SelectTab(0)));
    assert_eq!(run(Key::D9, Mods::CONTROL), Some(Command::SelectTab(8)));
    assert_eq!(
        run(Key::ADD, Mods::CONTROL),
        Some(Command::Run(Action::Bigger))
    );
    assert_eq!(
        run(Key::SUBTRACT, Mods::CONTROL),
        Some(Command::Run(Action::Smaller))
    );
    assert_eq!(
        run(Key::B, Mods::CONTROL | Mods::SHIFT),
        Some(Command::Run(Action::ToggleStatus))
    );
    assert_eq!(run(Key::A, Mods::CONTROL), None);
    assert_eq!(run(Key::NONE, Mods::NONE), None);
}

#[test]
fn longest_held_combination_wins() {
    let settings = bound(&[("Help", keys("D1,D2")), ("Refresh", keys("D1,D2,D3"))]);
    let held = [Key(35), Key(36), Key(37)];
    let found = |held: &[Key], fired: &[Action]| multi_command(&settings, held, Mods::NONE, fired);
    assert_eq!(found(&held, &[]), Some(Action::Refresh));
    assert_eq!(found(&held, &[Action::Refresh]), Some(Action::Help));
    assert_eq!(found(&held[..2], &[]), Some(Action::Help));
    assert_eq!(found(&held[..1], &[]), None);
}

#[test]
fn every_talk_key_has_its_virtual_key_code() {
    use aaacord_state::shortcuts::Key;
    let mut codes: Vec<u16> = (0..200)
        .map(Key)
        .filter(|&key| VoiceOptions::allowed_key(key))
        .map(|key| key.talk_virtual_key().expect("allowed keys can be polled"))
        .collect();
    assert_eq!(codes.len(), 35);
    codes.sort_unstable();
    codes.dedup();
    assert_eq!(codes.len(), 35, "no two keys share a code");
    assert_eq!(Key::F8.talk_virtual_key(), Some(0x77));
    assert_eq!(Key::F24.talk_virtual_key(), Some(0x87));
    assert_eq!(Key::ESCAPE.talk_virtual_key(), None);
}

#[test]
fn virtual_keys_are_bijective_and_agree_with_talk_keys() {
    for key in (0..=172).map(Key) {
        let vk = key.virtual_key();
        if key.token().is_some()
            || key.is_modifier()
            || VoiceOptions::allowed_key(key)
            || matches!(key.0, 5 | 18..=146 | 149..=154)
        {
            assert_eq!(Key::from_virtual_key(vk.unwrap()), Some(key));
        }
        if VoiceOptions::allowed_key(key) {
            assert_eq!(key.talk_virtual_key(), vk, "{key:?}");
        }
    }
    for vk in 0..=u16::MAX {
        if let Some(key) = Key::from_virtual_key(vk) {
            assert_eq!(key.virtual_key(), Some(vk));
        }
    }
    for (key, vk) in [
        (Key::ESCAPE, 0x1B),
        (Key::D9, 0x39),
        (Key(71), 0x5C),
        (Key(83), 0x69),
        (Key::F24, 0x87),
        (Key::LEFT_ALT, 0xA4),
        (Key(135), 0xB3),
        (Key::OEM_QUOTES, 0xDE),
        (Key(154), 0xE2),
    ] {
        assert_eq!(key.virtual_key(), Some(vk));
    }
    assert_eq!(Key::NONE.virtual_key(), None);
    assert_eq!(Key::from_virtual_key(0x10), None);
}
