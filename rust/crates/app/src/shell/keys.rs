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
        if let Some((key, _)) = key_and_mods(stroke) {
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

    fn remember(&mut self, key: Key) {
        if !self.keys.contains(&key) {
            self.keys.push(key);
        }
    }

    /// The command for a press. `typing` means a text box has focus.
    pub fn press(
        &mut self,
        settings: &Settings,
        stroke: &Keystroke,
        typing: bool,
    ) -> Option<Command> {
        let (key, mods) = key_and_mods(stroke)?;
        self.remember(key);
        if stroke.modifiers.platform || (typing && belongs_to_text(stroke)) {
            return None;
        }
        if self.keys.len() > 1
            && let Some(action) = shortcuts::multi_command(settings, &self.keys, mods, &self.fired)
        {
            self.fired.push(action);
            return Some(Command::Run(action));
        }
        shortcuts::command(settings, &Chord::new(key, mods))
    }

    /// Mute and deafen shortcuts, matched ahead of a focused text box. When `typing` is true
    /// only a chord that would type into the box is left for it; every other binding works.
    pub fn press_voice(
        &mut self,
        settings: &Settings,
        stroke: &Keystroke,
        typing: bool,
    ) -> Option<Action> {
        let (key, mods) = key_and_mods(stroke)?;
        self.remember(key);
        if stroke.modifiers.platform {
            return None;
        }
        let multi = if self.keys.len() > 1 {
            [Action::MuteVoice, Action::DeafenVoice]
                .into_iter()
                .filter(|action| !self.fired.contains(action))
                .filter_map(|action| {
                    let chord = action.chord(settings);
                    let keys = chord.key_list();
                    (chord.is_multi()
                        && !keys.is_empty()
                        && mods.contains(chord.mods)
                        && keys.iter().all(|k| self.keys.contains(k)))
                    .then_some((action, keys.len(), chord))
                })
                .max_by_key(|(_, length, _)| *length)
        } else {
            None
        };
        let (action, chord) = if let Some((action, _, chord)) = multi {
            (action, chord)
        } else {
            [Action::MuteVoice, Action::DeafenVoice]
                .into_iter()
                .rev()
                .filter(|action| !self.fired.contains(action))
                .find_map(|action| {
                    let chord = action.chord(settings);
                    (!chord.is_multi()
                        && chord.key != Key::NONE
                        && chord.key == key
                        && chord.mods == mods)
                        .then_some((action, chord))
                })
                .or_else(|| {
                    if mods != Mods::CONTROL {
                        return None;
                    }
                    [Action::MuteVoice, Action::DeafenVoice]
                        .into_iter()
                        .rev()
                        .filter(|action| !self.fired.contains(action))
                        .find_map(|action| {
                            let chord = action.chord(settings);
                            (!chord.is_multi()
                                && chord.mods == mods
                                && matches!(
                                    (key, chord.key),
                                    (Key::ADD, Key::OEM_PLUS) | (Key::SUBTRACT, Key::OEM_MINUS)
                                ))
                            .then_some((action, chord))
                        })
                })?
        };
        if typing && is_plain_text_chord(&chord) {
            return None;
        }
        self.fired.push(action);
        Some(action)
    }
}

/// The stored key and modifiers of a stroke. Windows reports shifted punctuation and digits
/// as the shifted character with Shift cleared, so recover the unshifted key and Shift for
/// the US layout. Numpad and other named keys missing from `Key::from_token` are mapped too.
pub fn key_and_mods(stroke: &Keystroke) -> Option<(Key, Mods)> {
    let m = stroke.modifiers;
    let (key, shifted) = match stroke.key.as_str() {
        // Ctrl+= may arrive as Ctrl++ with no Shift; keep the old Ctrl++ meaning.
        "+" if m.control && !m.shift => (Key::OEM_PLUS, false),
        "!" => (Key(35), true),
        "@" => (Key(36), true),
        "#" => (Key(37), true),
        "$" => (Key(38), true),
        "%" => (Key(39), true),
        "^" => (Key(40), true),
        "&" => (Key(41), true),
        "*" => (Key(42), true),
        "(" => (Key(43), true),
        ")" => (Key::D0, true),
        "_" => (Key::OEM_MINUS, true),
        "+" => (Key::OEM_PLUS, true),
        "{" => (Key(149), true),
        "}" => (Key(151), true),
        "|" => (Key(150), true),
        ":" => (Key::OEM_1, true),
        "\"" => (Key::OEM_QUOTES, true),
        "<" => (Key::OEM_COMMA, true),
        ">" => (Key(144), true),
        "?" => (Key(145), true),
        "~" => (Key(146), true),
        name => (token_key(name)?, false),
    };
    let mut mods = mods(stroke);
    if shifted {
        mods = mods | Mods::SHIFT;
    }
    Some((key, mods))
}

fn token_key(name: &str) -> Option<Key> {
    if let Some(key) = Key::from_token(name) {
        return Some(key);
    }
    let lower = name.to_ascii_lowercase();
    if let Some(digit) = lower
        .strip_prefix("numpad")
        .and_then(|rest| rest.parse::<i32>().ok())
        .filter(|digit| (0..=9).contains(digit))
    {
        return Some(Key(Key::NUM_PAD_0.0 + digit));
    }
    Some(match lower.as_str() {
        "break" => Key::PAUSE,
        "scroll" | "scroll_lock" | "scrolllock" => Key::SCROLL,
        "multiply" => Key::MULTIPLY,
        "add" => Key::ADD,
        "separator" => Key(86),
        "subtract" => Key::SUBTRACT,
        "decimal" => Key(88),
        "divide" => Key::DIVIDE,
        "numlock" | "num_lock" => Key(114),
        "printscreen" | "print_screen" | "snapshot" => Key(30),
        "menu" | "apps" => Key(72),
        _ => return None,
    })
}

fn mods(stroke: &Keystroke) -> Mods {
    let m = stroke.modifiers;
    Mods::new(m.control, m.shift, m.alt)
}

/// Whether a chord is ordinary typing that a focused text box should keep. Function keys,
/// Pause, Scroll Lock, Print Screen, media keys and any Ctrl or Alt chord are never typing.
pub fn is_plain_text_chord(chord: &Chord) -> bool {
    !chord.is_multi()
        && (chord.mods & (Mods::CONTROL | Mods::ALT | Mods::WINDOWS)).0 == 0
        && is_typing_key(chord.key)
}

fn is_typing_key(key: Key) -> bool {
    matches!(
        key.0,
        2 | 3 | 6 | 18 | 19..=26 | 32 | 34..=69 | 74..=89 | 140..=154
    )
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

    fn voice(mute: Chord, deafen: Chord) -> Settings {
        let mut settings = Settings::default();
        settings
            .shortcuts
            .insert(Action::MuteVoice.id().into(), mute);
        settings
            .shortcuts
            .insert(Action::DeafenVoice.id().into(), deafen);
        settings
    }

    fn press_voice(settings: &Settings, text: &'static str, typing: bool) -> Option<Action> {
        let stroke = Keystroke::parse(text).expect("a key");
        Held::default().press_voice(settings, &stroke, typing)
    }

    #[test]
    fn ctrl_plus_still_means_the_larger_text_key() {
        let stroke = Keystroke::parse("ctrl-+").expect("a key");
        assert_eq!(key_and_mods(&stroke), Some((Key::OEM_PLUS, Mods::CONTROL)));
        assert_eq!(
            Held::default().press(&Settings::default(), &stroke, true),
            Some(Command::Run(Action::Bigger))
        );
    }

    #[test]
    fn key_and_mods_recovers_shifted_symbols_and_named_tokens() {
        let stroke = Keystroke::parse("ctrl-!").expect("a key");
        assert!(!stroke.modifiers.shift);
        assert_eq!(
            key_and_mods(&stroke),
            Some((Key::D1, Mods::new(true, true, false)))
        );
        for (text, key) in [
            ("!", Key(35)),
            ("@", Key(36)),
            ("#", Key(37)),
            ("$", Key(38)),
            ("%", Key(39)),
            ("^", Key(40)),
            ("&", Key(41)),
            ("*", Key(42)),
            ("(", Key(43)),
            (")", Key::D0),
            ("_", Key::OEM_MINUS),
            ("+", Key::OEM_PLUS),
            ("{", Key(149)),
            ("}", Key(151)),
            ("|", Key(150)),
            (":", Key::OEM_1),
            ("\"", Key::OEM_QUOTES),
            ("<", Key::OEM_COMMA),
            (">", Key(144)),
            ("?", Key(145)),
            ("~", Key(146)),
        ] {
            let stroke = Keystroke::parse(text).expect("a key");
            let (got, mods) = key_and_mods(&stroke).expect("mapped");
            assert_eq!(got, key, "{text}");
            assert!(mods.contains(Mods::SHIFT), "{text}");
        }
        for (text, key) in [
            ("pause", Key::PAUSE),
            ("break", Key::PAUSE),
            ("scroll_lock", Key::SCROLL),
            ("scrolllock", Key::SCROLL),
            ("numpad0", Key(74)),
            ("numpad9", Key(83)),
            ("multiply", Key::MULTIPLY),
            ("add", Key::ADD),
            ("subtract", Key::SUBTRACT),
            ("decimal", Key(88)),
            ("divide", Key::DIVIDE),
            ("printscreen", Key(30)),
        ] {
            let stroke = Keystroke::parse(text).expect("a key");
            assert_eq!(
                key_and_mods(&stroke).map(|(key, _)| key),
                Some(key),
                "{text}"
            );
        }
    }

    #[test]
    fn voice_shortcuts_with_modifiers_work_while_typing() {
        let defaults = Settings::default();
        for (text, action) in [
            ("ctrl-shift-m", Action::MuteVoice),
            ("ctrl-shift-d", Action::DeafenVoice),
        ] {
            assert_eq!(press_voice(&defaults, text, true), Some(action), "{text}");
        }

        let ctrl_alt = voice(
            Chord::new(Key::M, Mods::new(true, false, true)),
            Chord::default(),
        );
        assert_eq!(
            press_voice(&ctrl_alt, "ctrl-alt-m", true),
            Some(Action::MuteVoice)
        );

        let alt = voice(Chord::new(Key::M, Mods::ALT), Chord::default());
        assert_eq!(press_voice(&alt, "alt-m", true), Some(Action::MuteVoice));

        let function = voice(Chord::new(Key::F9, Mods::NONE), Chord::default());
        assert_eq!(press_voice(&function, "f9", true), Some(Action::MuteVoice));

        let shifted_function = voice(Chord::new(Key::F1, Mods::SHIFT), Chord::default());
        assert_eq!(
            press_voice(&shifted_function, "shift-f1", true),
            Some(Action::MuteVoice)
        );

        let pause = voice(Chord::new(Key::PAUSE, Mods::NONE), Chord::default());
        assert_eq!(press_voice(&pause, "pause", true), Some(Action::MuteVoice));

        let shifted_digit = voice(
            Chord::new(Key::D1, Mods::new(true, true, false)),
            Chord::default(),
        );
        let stroke = Keystroke::parse("ctrl-!").expect("a key");
        assert!(!stroke.modifiers.shift);
        assert_eq!(
            Held::default().press_voice(&shifted_digit, &stroke, true),
            Some(Action::MuteVoice)
        );
    }

    #[test]
    fn voice_multi_key_chords_work_while_typing() {
        let settings = voice(
            Chord::from_keys(&[Key::K, Key::M], Mods::CONTROL),
            Chord::default(),
        );
        let mut held = Held::default();
        let first = Keystroke::parse("ctrl-k").expect("a key");
        let second = Keystroke::parse("ctrl-m").expect("a key");
        assert_eq!(held.press_voice(&settings, &first, true), None);
        assert_eq!(
            held.press_voice(&settings, &second, true),
            Some(Action::MuteVoice)
        );
        assert_eq!(held.press_voice(&settings, &second, true), None);
    }

    #[test]
    fn bare_voice_key_waits_for_typing_to_end() {
        let settings = voice(Chord::new(Key::M, Mods::NONE), Chord::default());
        assert_eq!(press_voice(&settings, "m", true), None);
        assert_eq!(press_voice(&settings, "m", false), Some(Action::MuteVoice));
        let shifted = voice(Chord::new(Key::M, Mods::SHIFT), Chord::default());
        assert_eq!(press_voice(&shifted, "shift-m", true), None);
        assert_eq!(
            press_voice(&shifted, "shift-m", false),
            Some(Action::MuteVoice)
        );
    }

    #[test]
    fn voice_chord_fires_once_per_hold_until_released() {
        let settings = Settings::default();
        let stroke = Keystroke::parse("ctrl-shift-m").expect("a key");
        let mut held = Held::default();
        assert_eq!(
            held.press_voice(&settings, &stroke, true),
            Some(Action::MuteVoice)
        );
        assert_eq!(held.press_voice(&settings, &stroke, true), None);
        held.release(&stroke);
        assert_eq!(
            held.press_voice(&settings, &stroke, true),
            Some(Action::MuteVoice)
        );
    }

    #[test]
    fn plain_text_chords_are_only_typing_keys_without_control_or_alt() {
        for chord in [
            Chord::new(Key::A, Mods::NONE),
            Chord::new(Key::A, Mods::SHIFT),
            Chord::new(Key::D1, Mods::NONE),
            Chord::new(Key::OEM_1, Mods::NONE),
            Chord::new(Key::OEM_PLUS, Mods::SHIFT),
            Chord::new(Key::from_token("space").expect("space"), Mods::NONE),
            Chord::new(Key::ENTER, Mods::NONE),
            Chord::new(Key::BACKSPACE, Mods::NONE),
            Chord::new(Key::LEFT, Mods::NONE),
            Chord::new(Key::from_token("pageup").expect("pageup"), Mods::NONE),
            Chord::new(Key::NUM_PAD_0, Mods::NONE),
            Chord::new(Key::MULTIPLY, Mods::NONE),
        ] {
            assert!(is_plain_text_chord(&chord), "{chord:?}");
        }
        for chord in [
            Chord::new(Key::A, Mods::CONTROL),
            Chord::new(Key::A, Mods::ALT),
            Chord::new(Key::M, Mods::new(true, true, false)),
            Chord::new(Key::M, Mods::new(true, false, true)),
            Chord::new(Key::PAUSE, Mods::NONE),
            Chord::new(Key::SCROLL, Mods::NONE),
            Chord::new(Key(30), Mods::NONE),
            Chord::new(Key(132), Mods::NONE),
            Chord::from_keys(&[Key::K, Key::M], Mods::CONTROL),
            Chord::from_keys(&[Key::K, Key::M], Mods::NONE),
        ] {
            assert!(!is_plain_text_chord(&chord), "{chord:?}");
        }
        for index in 0..24 {
            let chord = Chord::new(Key(Key::F1.0 + index), Mods::NONE);
            assert!(!is_plain_text_chord(&chord), "{chord:?}");
        }
    }
}
