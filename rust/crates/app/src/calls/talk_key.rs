//! Capturing the push-to-talk key. Stored keys use Windows/legacy key codes. GPUI reports neither
//! which side a modifier is on nor that a digit came from the number pad, so the physical
//! state of the allowed keys is read from the system while a capture is open.

use aaacord_state::{
    settings::VoiceOptions,
    shortcuts::{Chord, Key},
};
use std::rc::Rc;

/// Which talk keys are held down right now.
pub type KeyProbe = Rc<dyn Fn() -> Vec<Key>>;

/// Every allowed push-to-talk key, in display order.
pub fn choices() -> Vec<Key> {
    (0..=Key::RIGHT_ALT.0 + 1)
        .chain(Key::OEM_1.0..=Key::OEM_QUOTES.0)
        .map(Key)
        .filter(|&key| VoiceOptions::allowed_key(key))
        .collect()
}

#[cfg(windows)]
fn down(virtual_key: u16) -> bool {
    #[link(name = "user32")]
    unsafe extern "system" {
        safe fn GetKeyState(key: i32) -> i16;
    }
    // The state as of the message being handled, on this thread only.
    GetKeyState(i32::from(virtual_key)) < 0
}

#[cfg(not(any(windows, target_os = "linux")))]
fn down(_: u16) -> bool {
    false
}

#[cfg(not(target_os = "linux"))]
fn pressed(keys: Vec<Key>) -> Vec<Key> {
    keys.into_iter()
        .filter(|key| key.talk_virtual_key().is_some_and(down))
        .collect()
}

#[cfg(target_os = "linux")]
fn pressed(keys: Vec<Key>) -> Vec<Key> {
    let codes: Vec<u16> = keys.iter().filter_map(|k| k.talk_virtual_key()).collect();
    let held = aaacord_session::calls::keyboard::held(&codes);
    keys.into_iter()
        .filter(|k| k.talk_virtual_key().is_some_and(|c| held.contains(&c)))
        .collect()
}

/// The keyboard as the system sees it. Right Alt comes first: with AltGr layouts Windows
/// also reports Ctrl.
pub fn physical() -> KeyProbe {
    Rc::new(|| {
        let mut keys = choices();
        keys.sort_by_key(|&key| key != Key::RIGHT_ALT);
        pressed(keys)
    })
}

/// What to say under "Push to talk in the background" on this desktop, if anything.
#[cfg(target_os = "linux")]
pub fn background_note(on: bool) -> Option<String> {
    use aaacord_session::calls::keyboard::{self, Background};
    if !keyboard::is_wayland() {
        // XWayland shows an X client only the keys of X windows.
        let xwayland = on && std::env::var_os("WAYLAND_DISPLAY").is_some();
        return xwayland.then(|| "Background push to talk works only in X11 apps.".into());
    }
    match &*keyboard::background().borrow() {
        Background::Unavailable(why) => Some(why.clone()),
        Background::Binding if on => Some("Waiting for the desktop…".into()),
        Background::Bound(trigger) if on && !trigger.is_empty() => {
            Some(format!("Desktop shortcut: {trigger}"))
        }
        _ => None,
    }
}

#[cfg(not(target_os = "linux"))]
pub fn background_note(_: bool) -> Option<String> {
    None
}

/// What to say under the voice keybinds on this desktop, if anything.
#[cfg(target_os = "linux")]
pub fn keybinds_note(mute: &Chord, deafen: &Chord) -> Option<String> {
    use aaacord_session::calls::keyboard::{self, VoiceBackground};
    let assigned = !mute.is_empty() || !deafen.is_empty();
    if !keyboard::is_wayland() {
        // XWayland shows an X client only the keys of X windows.
        let xwayland =
            assigned && keyboard::is_x11() && std::env::var_os("WAYLAND_DISPLAY").is_some();
        return xwayland.then(|| "Background shortcuts work only in X11 apps.".into());
    }
    match &*keyboard::voice_background().borrow() {
        VoiceBackground::Unavailable(why) => Some(why.clone()),
        VoiceBackground::Binding if assigned => Some("Waiting for the desktop…".into()),
        VoiceBackground::Bound {
            mute: muting,
            deafen: deafening,
        } => bound_note([("mute", mute, muting), ("deafen", deafen, deafening)]),
        _ => None,
    }
}

/// The desktop's triggers, which it may have chosen itself and keeps when ours change.
#[cfg(target_os = "linux")]
fn bound_note(shortcuts: [(&str, &Chord, &Option<String>); 2]) -> Option<String> {
    let assigned: Vec<_> = shortcuts
        .iter()
        .filter(|(_, chord, _)| !chord.is_empty())
        .collect();
    if assigned.is_empty() {
        return None;
    }
    // Some desktops, Hyprland among them, never say what the trigger is.
    let triggers: Vec<String> = assigned
        .iter()
        .filter_map(|(name, _, trigger)| {
            let trigger = trigger.as_deref().filter(|t| !t.is_empty())?;
            Some(format!("{name} {trigger}"))
        })
        .collect();
    // A portal can only be offered one key with its modifiers.
    let several = assigned
        .iter()
        .filter(|(_, chord, _)| chord.is_multi())
        .count();
    let change = if several == 0 {
        "Change these in the desktop’s settings."
    } else if several == assigned.len() {
        "Set several-key shortcuts in the desktop’s settings."
    } else {
        "Set several-key shortcuts, and change others, in the desktop’s settings."
    };
    Some(if triggers.is_empty() {
        change.into()
    } else {
        format!("Desktop shortcuts: {}\n{change}", triggers.join(", "))
    })
}

#[cfg(not(target_os = "linux"))]
pub fn keybinds_note(_: &Chord, _: &Chord) -> Option<String> {
    None
}

/// What the Linux names for keys mean, going by what is held: GPUI calls the number pad's
/// keys differently there, and F13 and up arrive as media keys.
fn linux_key(token: &str, held: &[Key]) -> Option<Key> {
    held.iter().copied().find(|&k| {
        matches!(
            (token, k),
            ("0" | "insert", Key::NUM_PAD_0)
                | ("multiply", Key::MULTIPLY)
                | ("divide", Key::DIVIDE)
                | ("pause" | "break", Key::PAUSE)
                | ("scroll_lock", Key::SCROLL)
        ) || (token.starts_with("xf86") || token == "nosymbol")
            && (Key::F1.0 + 12..=Key::F24.0).contains(&k.0)
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Captured {
    Key(Key),
    Cancel,
    /// Not usable for push to talk; keep waiting.
    Refused,
    /// A release, or nothing to judge.
    Ignore,
}

/// What a key press means while capturing. `token` is GPUI's key name, `None` for a change
/// of modifiers or Caps Lock.
pub fn judge(token: Option<&str>, held: &[Key]) -> Captured {
    let Some(token) = token else {
        return held.first().map_or(Captured::Ignore, |&k| Captured::Key(k));
    };
    if token == "escape" {
        return Captured::Cancel;
    }
    if cfg!(target_os = "linux")
        && let Some(key) = linux_key(token, held)
    {
        return Captured::Key(key);
    }
    let named = Key::from_token(token).filter(|&k| VoiceOptions::allowed_key(k));
    // A digit, `*` or `/` is the number pad only when the probe says so.
    let pad = held.iter().copied().find(|&k| {
        matches!(
            (token, k),
            ("0", Key::NUM_PAD_0) | ("*", Key::MULTIPLY) | ("/", Key::DIVIDE)
        )
    });
    named.or(pad).map_or(Captured::Refused, Captured::Key)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_list_is_every_allowed_key() {
        let keys = choices();
        assert!(keys.contains(&Key::F2) && keys.contains(&Key::F24));
        assert!(!keys.contains(&Key::F1) && !keys.contains(&Key::A));
        // F2..F24 and the twelve named keys.
        assert_eq!(keys.len(), 23 + 12);
        assert!(keys.iter().all(|k| k.talk_virtual_key().is_some()));
    }

    #[test]
    fn capture_takes_only_allowed_keys() {
        assert_eq!(judge(Some("f8"), &[]), Captured::Key(Key::F8));
        assert_eq!(judge(Some("insert"), &[]), Captured::Key(Key::INSERT));
        assert_eq!(judge(Some("escape"), &[]), Captured::Cancel);
        for token in ["f1", "a", "0", "enter", "space", "tab", "*", "/", "delete"] {
            assert_eq!(judge(Some(token), &[]), Captured::Refused, "{token}");
        }
        assert_eq!(
            judge(Some("0"), &[Key::NUM_PAD_0]),
            Captured::Key(Key::NUM_PAD_0)
        );
        assert_eq!(
            judge(Some("*"), &[Key::MULTIPLY]),
            Captured::Key(Key::MULTIPLY)
        );
        // Holding Ctrl does not turn a typed letter into a talk key.
        assert_eq!(judge(Some("a"), &[Key::LEFT_CTRL]), Captured::Refused);
        assert_eq!(
            judge(None, &[Key::RIGHT_CTRL]),
            Captured::Key(Key::RIGHT_CTRL)
        );
        assert_eq!(judge(None, &[]), Captured::Ignore);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn the_keybinds_note_sends_changes_to_the_desktop() {
        use aaacord_state::shortcuts::Mods;
        let one = Chord::new(Key::M, Mods::CONTROL);
        let two = Chord::from_keys(&[Key::K, Key::D], Mods::CONTROL);
        let none = Chord::default();
        let said = |trigger: &str| Some(trigger.to_owned());
        let note = |mute: (&Chord, Option<String>), deafen: (&Chord, Option<String>)| {
            bound_note([("mute", mute.0, &mute.1), ("deafen", deafen.0, &deafen.1)])
        };
        assert_eq!(
            note((&one, said("F9")), (&one, said("F10"))).as_deref(),
            Some(
                "Desktop shortcuts: mute F9, deafen F10\n\
                 Change these in the desktop’s settings."
            )
        );
        // Bound without saying to what.
        assert_eq!(
            note((&one, said("")), (&one, said(""))).as_deref(),
            Some("Change these in the desktop’s settings.")
        );
        assert_eq!(
            note((&one, None), (&one, said("F10"))).as_deref(),
            Some("Desktop shortcuts: deafen F10\nChange these in the desktop’s settings.")
        );
        assert_eq!(
            note((&two, said("")), (&none, None)).as_deref(),
            Some("Set several-key shortcuts in the desktop’s settings.")
        );
        assert_eq!(
            note((&one, said("F9")), (&two, said(""))).as_deref(),
            Some(
                "Desktop shortcuts: mute F9\n\
                 Set several-key shortcuts, and change others, in the desktop’s settings."
            )
        );
        assert_eq!(note((&none, None), (&none, None)), None);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_names_are_read_with_the_held_keys() {
        let f13 = Key(Key::F2.0 + 11);
        assert_eq!(f13.talk_virtual_key(), Some(0x7C));
        for (token, key) in [
            ("insert", Key::NUM_PAD_0),
            ("0", Key::NUM_PAD_0),
            ("multiply", Key::MULTIPLY),
            ("divide", Key::DIVIDE),
            ("scroll_lock", Key::SCROLL),
            ("xf86tools", f13),
        ] {
            assert_eq!(judge(Some(token), &[key]), Captured::Key(key), "{token}");
        }
        // Insert itself is still Insert, and a letter stays refused.
        assert_eq!(
            judge(Some("insert"), &[Key::INSERT]),
            Captured::Key(Key::INSERT)
        );
        assert_eq!(judge(Some("a"), &[f13]), Captured::Refused);
    }
}
