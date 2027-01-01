use super::wayland::Held;
use super::*;
use std::collections::HashMap;

const F8: u16 = 0x77;
const LEFT_CTRL: u16 = 0xA2;
const RIGHT_CTRL: u16 = 0xA3;
const RIGHT_ALT: u16 = 0xA5;
const NUM_PAD_0: u16 = 0x60;
/// Evdev codes and the keysyms a US keymap with AltGr gives them.
const KEYS: [(u32, &[u32]); 6] = [
    (29, &[0xffe3]),         // Left Ctrl
    (97, &[0xffe4]),         // Right Ctrl
    (100, &[0xfe03]),        // AltGr
    (66, &[0xffc5]),         // F8
    (82, &[0xff9e, 0xffb0]), // Number pad 0
    (187, &[0x1008ff81]),    // F17, a media keysym
];

fn keyboard() -> Held {
    let mut held = Held::default();
    held.map(1, KEYS.iter().map(|&(c, s)| (c, s.to_vec())).collect());
    held
}

#[test]
fn keysyms_tell_the_sides_and_the_number_pad_apart() {
    let mut held = keyboard();
    let all = [LEFT_CTRL, RIGHT_CTRL, RIGHT_ALT, F8, NUM_PAD_0, 0x80];
    for (code, expected) in [
        (29, LEFT_CTRL),
        (97, RIGHT_CTRL),
        (100, RIGHT_ALT),
        (66, F8),
        (82, NUM_PAD_0),
        (187, 0x80),
    ] {
        held.press(1, code, true);
        assert_eq!(held.held(&all), [expected], "code {code}");
        held.press(1, code, false);
        assert!(held.held(&all).is_empty(), "code {code}");
    }
    // The number row's 0 and an ordinary key are nobody's talk key.
    held.press(1, 11, true);
    assert!(held.held(&all).is_empty());
}

#[test]
fn losing_focus_or_the_keymap_releases_everything() {
    let mut held = keyboard();
    held.press(1, 66, true);
    held.release(1);
    assert!(held.held(&[F8]).is_empty());
    held.press(1, 66, true);
    held.map(1, HashMap::new());
    assert!(held.held(&[F8]).is_empty());
}

#[test]
fn a_repeated_press_needs_one_release_and_seats_are_separate() {
    let mut held = keyboard();
    held.map(2, HashMap::from([(66, vec![0xffc5])]));
    held.press(1, 66, true);
    held.press(1, 66, true);
    held.press(1, 66, false);
    assert!(held.held(&[F8]).is_empty());
    held.press(2, 66, true);
    held.release(1);
    assert_eq!(held.held(&[F8]), [F8]);
    // A release for a press never seen is harmless.
    held.press(1, 29, false);
    assert_eq!(held.held(&[F8, LEFT_CTRL]), [F8]);
}

#[test]
fn every_talk_key_has_keysyms_and_a_trigger() {
    for key in (0x70..=0x87).chain([
        0xA0, 0xA1, 0xA2, 0xA3, 0xA5, 0x14, 0x13, 0x91, 0x2D, 0x60, 0x6A, 0x6F,
    ]) {
        assert!(!keysyms(key).is_empty(), "{key:#x}");
        assert!(portal::trigger(key).is_some(), "{key:#x}");
    }
    assert_eq!(keysyms(0x77), [0xffc5]);
    assert!(keysyms(0x41).is_empty());
}

#[test]
fn without_a_display_nothing_is_held() {
    assert!(held(&[F8]).is_empty() && !down(F8));
}

/// `XQueryKeymap` against a private Xvfb, with keys made by `xdotool`. Run with `DISPLAY`
/// pointing at it and `AAACORD_ALLOW_REAL_CAPTURE=1`.
#[test]
#[ignore = "needs a private Xvfb and xdotool"]
fn real_x11() {
    assert_eq!(
        std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref(),
        Ok("1"),
        "only against a private X server"
    );
    let run = |program: &str, args: &[&str]| {
        let status = std::process::Command::new(program).args(args).status();
        assert!(status.unwrap().success(), "{program} {args:?}");
    };
    let mut keyboard = x11::Keyboard::default();
    let all = [
        F8, LEFT_CTRL, RIGHT_CTRL, RIGHT_ALT, NUM_PAD_0, 0xA0, 0xA1, 0x14, 0x2D, 0x13, 0x91, 0x6A,
        0x6F, 0x7C, 0x87,
    ];
    assert!(keyboard.held(&all).is_empty());
    // By keycode: given a name, `xdotool` presses other modifiers along with it.
    for (code, expected) in [
        ("74", F8),
        ("37", LEFT_CTRL),
        ("105", RIGHT_CTRL),
        ("108", RIGHT_ALT),
        ("90", NUM_PAD_0),
        ("50", 0xA0),
        ("62", 0xA1),
        ("66", 0x14),
        ("118", 0x2D),
        ("127", 0x13),
        ("78", 0x91),
        ("63", 0x6A),
        ("106", 0x6F),
    ] {
        run("xdotool", &["keydown", code]);
        assert_eq!(keyboard.held(&all), [expected], "{code} down");
        run("xdotool", &["keyup", code]);
        assert!(keyboard.held(&all).is_empty(), "{code} up");
    }
    // F13 is evdev 183 whatever the keymap calls it.
    run("xdotool", &["keydown", "191"]);
    assert_eq!(keyboard.held(&all), [0x7C], "F13 by position");
    run("xdotool", &["keyup", "191"]);
    // A layout where Right Alt is AltGr, switched while connected.
    run("setxkbmap", &["de"]);
    run("xdotool", &["keydown", "108"]);
    assert_eq!(keyboard.held(&all), [RIGHT_ALT], "AltGr");
    run("xdotool", &["keyup", "108"]);
    run("setxkbmap", &["us"]);
    // A remapped key is followed: physical Caps Lock (66) becomes Left Ctrl.
    run("setxkbmap", &["us", "-option", "ctrl:swapcaps"]);
    run("xdotool", &["keydown", "66"]);
    assert_eq!(keyboard.held(&all), [LEFT_CTRL], "swapped Caps Lock");
    run("xdotool", &["keyup", "66"]);
    run("setxkbmap", &["us", "-option", ""]);
    assert!(keyboard.held(&all).is_empty());
}

/// The Wayland listener on a real window, with keys made by `xdotool` in an Xvfb that hosts a
/// nested weston. Run with `WAYLAND_DISPLAY` and `DISPLAY` pointing at those and
/// `AAACORD_ALLOW_REAL_CAPTURE=1`.
#[test]
#[ignore = "needs a private weston inside Xvfb"]
fn real_wayland() {
    assert_eq!(
        std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref(),
        Ok("1"),
        "only against a private compositor"
    );
    window::run();
}

mod window;

#[test]
fn desktop_chords_use_xkb_names() {
    use aaacord_state::shortcuts::{Chord, Key, Mods};
    use xkbcommon::xkb;
    let ctrl = Mods::CONTROL;
    let shift = Mods::SHIFT;
    for (key, mods, expected) in [
        (Key::M, ctrl | shift, "CTRL+SHIFT+m"),
        (Key::D, ctrl | shift, "CTRL+SHIFT+d"),
        (Key::F9, Mods::NONE, "F9"),
        (Key::OEM_COMMA, ctrl, "CTRL+comma"),
        (Key(19), Mods::ALT, "ALT+Page_Up"),
        (Key::NUM_PAD_0, ctrl, "CTRL+KP_0"),
        (Key::D9, ctrl | shift | Mods::ALT, "CTRL+SHIFT+ALT+9"),
    ] {
        assert_eq!(
            portal::chord_trigger(&Chord::new(key, mods)).as_deref(),
            Some(expected)
        );
    }
    assert_eq!(portal::chord_trigger(&Chord::default()), None);
    assert_eq!(
        portal::chord_trigger(&Chord::from_keys(&[Key::M, Key::D], ctrl)),
        None
    );
    for vk in 0..=0xFF {
        if let Some(key) = Key::from_virtual_key(vk) {
            let name = portal::trigger(vk).unwrap();
            let sym = xkb::keysym_from_name(&name, xkb::KEYSYM_NO_FLAGS);
            assert_ne!(sym.raw(), 0, "{name}");
            assert_eq!(key_for_keysym(sym.raw()), Some(key), "{name}");
        }
    }
}
