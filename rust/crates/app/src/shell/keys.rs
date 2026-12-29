//! Turns key presses into the user's configured shortcuts, leaving text editing keys to a
//! focused text box.

use aaacord_state::{
    Settings,
    shortcuts::{self, Action, Chord, Command, Key, Mods},
};
use gpui::Keystroke;

/// Keys held right now, for bindings made of several keys.
#[derive(Debug, Default)]
pub struct Held {
    keys: Vec<Key>,
    fired: Vec<Action>,
}

impl Held {
    pub fn release(&mut self, stroke: &Keystroke) {
        if let Some(key) = key(&stroke.key) {
            self.keys.retain(|held| *held != key);
        }
        if self.keys.is_empty() {
            self.fired.clear();
        }
    }

    /// Forgets everything, for a window that lost focus and will not see the releases.
    pub fn clear(&mut self) {
        self.keys.clear();
        self.fired.clear();
    }

    /// The command for a press. `typing` means a text box has focus.
    pub fn press(
        &mut self,
        settings: &Settings,
        stroke: &Keystroke,
        typing: bool,
    ) -> Option<Command> {
        let key = key(&stroke.key)?;
        if !self.keys.contains(&key) {
            self.keys.push(key);
        }
        if stroke.modifiers.platform || (typing && belongs_to_text(stroke)) {
            return None;
        }
        let mods = mods(stroke);
        if self.keys.len() > 1
            && let Some(action) = shortcuts::multi_command(settings, &self.keys, mods, &self.fired)
        {
            self.fired.push(action);
            return Some(Command::Run(action));
        }
        shortcuts::command(settings, &Chord::new(key, mods))
    }
}

fn key(name: &str) -> Option<Key> {
    match name {
        "+" => Some(Key::OEM_PLUS),
        name => Key::from_token(name),
    }
}

fn mods(stroke: &Keystroke) -> Mods {
    let m = stroke.modifiers;
    Mods::new(m.control, m.shift, m.alt)
}

/// Whether a focused text box should keep this press for itself.
pub fn belongs_to_text(stroke: &Keystroke) -> bool {
    let m = stroke.modifiers;
    let name = stroke.key.as_str();
    let printable = name == "space" || name.chars().count() == 1;
    let function =
        name.len() > 1 && name.starts_with('f') && name[1..].chars().all(|c| c.is_ascii_digit());
    // Without Ctrl or Alt, everything but a function key types or moves the caret.
    if !m.control && !m.alt {
        return !function;
    }
    // Ctrl+Alt is AltGr on many keyboards.
    if m.control && m.alt {
        return printable;
    }
    let editing = matches!(
        name,
        "left" | "right" | "up" | "down" | "home" | "end" | "backspace" | "delete" | "insert"
    ) || (!m.shift && matches!(name, "a" | "c" | "v" | "x" | "y" | "z"))
        || (m.shift && name == "z");
    m.control && editing
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_state::shortcuts::Action;

    fn press(text: &'static str, typing: bool) -> Option<Command> {
        let stroke = Keystroke::parse(text).expect("a key");
        Held::default().press(&Settings::default(), &stroke, typing)
    }

    #[test]
    fn default_chords_reach_their_actions_even_while_typing() {
        for (text, action) in [
            ("ctrl-k", Action::Switch),
            ("ctrl-t", Action::NewTab),
            ("ctrl-tab", Action::NextTab),
            ("ctrl-shift-tab", Action::PrevTab),
            ("ctrl-w", Action::CloseTab),
            ("ctrl-shift-t", Action::Reopen),
            ("alt-left", Action::Back),
            ("ctrl-b", Action::ToggleSidebar),
            ("ctrl-,", Action::Preferences),
            ("ctrl-=", Action::Bigger),
            ("f5", Action::Refresh),
        ] {
            assert_eq!(press(text, true), Some(Command::Run(action)), "{text}");
            assert_eq!(press(text, false), Some(Command::Run(action)), "{text}");
        }
        assert_eq!(press("ctrl-3", true), Some(Command::SelectTab(2)));
    }

    #[test]
    fn text_keys_stay_with_a_focused_box() {
        for text in [
            "a",
            "shift-k",
            "space",
            "enter",
            "backspace",
            "left",
            "ctrl-a",
            "ctrl-c",
            "ctrl-v",
            "ctrl-x",
            "ctrl-z",
            "ctrl-shift-z",
            "ctrl-left",
            "ctrl-shift-home",
            "ctrl-alt-q",
        ] {
            let stroke = Keystroke::parse(text).expect("a key");
            assert!(belongs_to_text(&stroke), "{text}");
        }
        for text in [
            "f1",
            "f12",
            "ctrl-k",
            "ctrl-shift-m",
            "alt-m",
            "ctrl-shift-c",
        ] {
            let stroke = Keystroke::parse(text).expect("a key");
            assert!(!belongs_to_text(&stroke), "{text}");
        }
    }

    #[test]
    fn a_rebound_single_key_never_eats_typing() {
        let mut settings = Settings::default();
        settings
            .shortcuts
            .insert(Action::Star.id().into(), Chord::new(Key::K, Mods::NONE));
        let stroke = Keystroke::parse("k").expect("a key");
        assert_eq!(Held::default().press(&settings, &stroke, true), None);
        assert_eq!(
            Held::default().press(&settings, &stroke, false),
            Some(Command::Run(Action::Star))
        );
    }

    #[test]
    fn several_held_keys_fire_once_per_hold() {
        let mut settings = Settings::default();
        settings.shortcuts.insert(
            Action::Help.id().into(),
            Chord::from_keys(&[Key::K, Key::L], Mods::CONTROL),
        );
        let mut held = Held::default();
        let first = Keystroke::parse("ctrl-k").expect("a key");
        let second = Keystroke::parse("ctrl-l").expect("a key");
        held.press(&settings, &first, false);
        assert_eq!(
            held.press(&settings, &second, false),
            Some(Command::Run(Action::Help))
        );
        assert_ne!(
            held.press(&settings, &second, false),
            Some(Command::Run(Action::Help))
        );
        held.release(&first);
        held.release(&second);
        held.press(&settings, &first, false);
        assert_eq!(
            held.press(&settings, &second, false),
            Some(Command::Run(Action::Help))
        );
    }
}
