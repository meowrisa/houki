//! Capturing the push-to-talk key. Stored keys use Windows/legacy key codes. GPUI reports neither
//! which side a modifier is on nor that a digit came from the number pad, so the physical
//! state of the allowed keys is read from Windows while a capture is open.

use aaacord_state::{settings::VoiceOptions, shortcuts::Key};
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

#[cfg(not(windows))]
fn down(_: u16) -> bool {
    false
}

/// The keyboard as Windows sees it. Right Alt comes first: with AltGr layouts it also
/// reports Ctrl.
pub fn physical() -> KeyProbe {
    Rc::new(|| {
        let mut keys = choices();
        keys.sort_by_key(|&key| key != Key::RIGHT_ALT);
        keys.into_iter()
            .filter(|key| key.talk_virtual_key().is_some_and(down))
            .collect()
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
}
