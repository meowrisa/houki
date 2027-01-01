//! The shortcut table, chords, conflict rules and a UI-neutral key type
//! that converts to and from the numeric key and modifier codes stored on disk.

use crate::settings::Settings;
use crate::settings::wire::plain_wire;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::borrow::Cow;
use std::collections::HashSet;
use std::hash::{Hash, Hasher};
use std::ops::{BitAnd, BitOr};

/// .NET 10 `Enum.ToString` of `System.Windows.Input.Key`, indexed by value.
const NAMES: [&str; 173] = [
    "None",
    "Cancel",
    "Back",
    "Tab",
    "LineFeed",
    "Clear",
    "Return",
    "Pause",
    "Capital",
    "KanaMode",
    "JunjaMode",
    "FinalMode",
    "HanjaMode",
    "Escape",
    "ImeConvert",
    "ImeNonConvert",
    "ImeAccept",
    "ImeModeChange",
    "Space",
    "PageUp",
    "Next",
    "End",
    "Home",
    "Left",
    "Up",
    "Right",
    "Down",
    "Select",
    "Print",
    "Execute",
    "Snapshot",
    "Insert",
    "Delete",
    "Help",
    "D0",
    "D1",
    "D2",
    "D3",
    "D4",
    "D5",
    "D6",
    "D7",
    "D8",
    "D9",
    "A",
    "B",
    "C",
    "D",
    "E",
    "F",
    "G",
    "H",
    "I",
    "J",
    "K",
    "L",
    "M",
    "N",
    "O",
    "P",
    "Q",
    "R",
    "S",
    "T",
    "U",
    "V",
    "W",
    "X",
    "Y",
    "Z",
    "LWin",
    "RWin",
    "Apps",
    "Sleep",
    "NumPad0",
    "NumPad1",
    "NumPad2",
    "NumPad3",
    "NumPad4",
    "NumPad5",
    "NumPad6",
    "NumPad7",
    "NumPad8",
    "NumPad9",
    "Multiply",
    "Add",
    "Separator",
    "Subtract",
    "Decimal",
    "Divide",
    "F1",
    "F2",
    "F3",
    "F4",
    "F5",
    "F6",
    "F7",
    "F8",
    "F9",
    "F10",
    "F11",
    "F12",
    "F13",
    "F14",
    "F15",
    "F16",
    "F17",
    "F18",
    "F19",
    "F20",
    "F21",
    "F22",
    "F23",
    "F24",
    "NumLock",
    "Scroll",
    "LeftShift",
    "RightShift",
    "LeftCtrl",
    "RightCtrl",
    "LeftAlt",
    "RightAlt",
    "BrowserBack",
    "BrowserForward",
    "BrowserRefresh",
    "BrowserStop",
    "BrowserSearch",
    "BrowserFavorites",
    "BrowserHome",
    "VolumeMute",
    "VolumeDown",
    "VolumeUp",
    "MediaNextTrack",
    "MediaPreviousTrack",
    "MediaStop",
    "MediaPlayPause",
    "LaunchMail",
    "SelectMedia",
    "LaunchApplication1",
    "LaunchApplication2",
    "Oem1",
    "OemPlus",
    "OemComma",
    "OemMinus",
    "OemPeriod",
    "OemQuestion",
    "Oem3",
    "AbntC1",
    "AbntC2",
    "OemOpenBrackets",
    "Oem5",
    "Oem6",
    "OemQuotes",
    "Oem8",
    "OemBackslash",
    "ImeProcessed",
    "System",
    "OemAttn",
    "OemFinish",
    "OemCopy",
    "DbeSbcsChar",
    "OemEnlw",
    "OemBackTab",
    "DbeNoRoman",
    "DbeEnterWordRegisterMode",
    "DbeEnterImeConfigureMode",
    "EraseEof",
    "Play",
    "DbeNoCodeInput",
    "NoName",
    "Pa1",
    "OemClear",
    "DeadCharProcessed",
];

/// Other spellings `Enum.TryParse` accepts.
const ALIASES: [(&str, i32); 36] = [
    ("Enter", 6),
    ("CapsLock", 8),
    ("HangulMode", 9),
    ("KanjiMode", 12),
    ("Prior", 19),
    ("PageDown", 20),
    ("PrintScreen", 30),
    ("OemSemicolon", 140),
    ("Oem2", 145),
    ("OemTilde", 146),
    ("Oem4", 149),
    ("OemPipe", 150),
    ("OemCloseBrackets", 151),
    ("Oem7", 152),
    ("Oem102", 154),
    ("DbeAlphanumeric", 157),
    ("DbeKatakana", 158),
    ("DbeHiragana", 159),
    ("OemAuto", 160),
    ("DbeDbcsChar", 161),
    ("DbeRoman", 162),
    ("Attn", 163),
    ("CrSel", 164),
    ("ExSel", 165),
    ("DbeFlushString", 166),
    ("DbeCodeInput", 167),
    ("Zoom", 168),
    ("DbeDetermineString", 169),
    ("DbeEnterDialogConversionMode", 170),
    ("DbeEnterWordRegisterMode", 164),
    ("DbeEnterImeConfigureMode", 165),
    ("DbeNoCodeInput", 168),
    ("DbeNoRoman", 163),
    ("DbeSbcsChar", 160),
    ("OemEnlw", 161),
    ("Snapshot", 30),
];

/// Neutral names for keys a UI toolkit reports, as `(token, stored key code)`.
/// Letters, digits and function keys follow from their ranges.
const TOKENS: [(&str, i32); 28] = [
    ("backspace", 2),
    ("tab", 3),
    ("enter", 6),
    ("pause", 7),
    ("capslock", 8),
    ("escape", 13),
    ("space", 18),
    ("pageup", 19),
    ("pagedown", 20),
    ("end", 21),
    ("home", 22),
    ("left", 23),
    ("up", 24),
    ("right", 25),
    ("down", 26),
    ("insert", 31),
    ("delete", 32),
    (";", 140),
    ("=", 141),
    (",", 142),
    ("-", 143),
    (".", 144),
    ("/", 145),
    ("`", 146),
    ("[", 149),
    ("\\", 150),
    ("]", 151),
    ("'", 152),
];

const LETTERS_AND_DIGITS: &str = "0123456789abcdefghijklmnopqrstuvwxyz";
const FUNCTION_TOKENS: [&str; 24] = [
    "f1", "f2", "f3", "f4", "f5", "f6", "f7", "f8", "f9", "f10", "f11", "f12", "f13", "f14", "f15",
    "f16", "f17", "f18", "f19", "f20", "f21", "f22", "f23", "f24",
];

/// A physical key using the legacy numeric encoding so stored settings read unchanged.
#[derive(
    Clone, Copy, Debug, Default, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize,
)]
#[serde(transparent)]
pub struct Key(pub i32);

plain_wire!(Key);

impl Key {
    pub const NONE: Self = Self(0);
    pub const BACKSPACE: Self = Self(2);
    pub const TAB: Self = Self(3);
    pub const ENTER: Self = Self(6);
    pub const PAUSE: Self = Self(7);
    pub const CAPS_LOCK: Self = Self(8);
    pub const ESCAPE: Self = Self(13);
    pub const LEFT: Self = Self(23);
    pub const UP: Self = Self(24);
    pub const RIGHT: Self = Self(25);
    pub const DOWN: Self = Self(26);
    pub const INSERT: Self = Self(31);
    pub const D0: Self = Self(34);
    pub const D1: Self = Self(35);
    pub const D9: Self = Self(43);
    pub const A: Self = Self(44);
    pub const B: Self = Self(45);
    pub const D: Self = Self(47);
    pub const F: Self = Self(49);
    pub const I: Self = Self(52);
    pub const K: Self = Self(54);
    pub const L: Self = Self(55);
    pub const M: Self = Self(56);
    pub const P: Self = Self(59);
    pub const R: Self = Self(61);
    pub const S: Self = Self(62);
    pub const T: Self = Self(63);
    pub const U: Self = Self(64);
    pub const W: Self = Self(66);
    pub const NUM_PAD_0: Self = Self(74);
    pub const MULTIPLY: Self = Self(84);
    pub const ADD: Self = Self(85);
    pub const SUBTRACT: Self = Self(87);
    pub const DIVIDE: Self = Self(89);
    pub const F1: Self = Self(90);
    pub const F2: Self = Self(91);
    pub const F4: Self = Self(93);
    pub const F5: Self = Self(94);
    pub const F8: Self = Self(97);
    pub const F9: Self = Self(98);
    pub const F11: Self = Self(100);
    pub const F24: Self = Self(113);
    pub const SCROLL: Self = Self(115);
    pub const LEFT_SHIFT: Self = Self(116);
    pub const RIGHT_SHIFT: Self = Self(117);
    pub const LEFT_CTRL: Self = Self(118);
    pub const RIGHT_CTRL: Self = Self(119);
    pub const LEFT_ALT: Self = Self(120);
    pub const RIGHT_ALT: Self = Self(121);
    pub const OEM_1: Self = Self(140);
    pub const OEM_PLUS: Self = Self(141);
    pub const OEM_COMMA: Self = Self(142);
    pub const OEM_MINUS: Self = Self(143);
    pub const OEM_QUOTES: Self = Self(152);

    fn index(self) -> Option<usize> {
        usize::try_from(self.0).ok().filter(|&i| i < NAMES.len())
    }

    /// The .NET name, as stored in multi-key chords and shown in conflict messages.
    pub fn name(self) -> Cow<'static, str> {
        self.index()
            .map_or_else(|| self.0.to_string().into(), |i| NAMES[i].into())
    }

    /// Accepts any .NET spelling or a number, like `Enum.TryParse`.
    pub fn parse(name: &str) -> Option<Self> {
        let name = name.trim();
        if let Some(index) = NAMES.iter().position(|n| *n == name) {
            return Some(Self(index as i32));
        }
        if let Some((_, value)) = ALIASES.iter().find(|(n, _)| *n == name) {
            return Some(Self(*value));
        }
        name.parse().ok().map(Self)
    }

    /// Lowercase UI-neutral name (`"k"`, `"7"`, `"f5"`, `"pageup"`, `"="`), if the key has one.
    pub fn token(self) -> Option<&'static str> {
        let at = |i: i32| &LETTERS_AND_DIGITS[i as usize..=i as usize];
        match self.0 {
            34..=43 => Some(at(self.0 - 34)),
            44..=69 => Some(at(self.0 - 34)),
            90..=113 => Some(FUNCTION_TOKENS[(self.0 - 90) as usize]),
            value => TOKENS
                .iter()
                .find(|(_, v)| *v == value)
                .map(|(token, _)| *token),
        }
    }

    pub fn from_token(token: &str) -> Option<Self> {
        let lower = token.to_ascii_lowercase();
        if let [byte] = lower.as_bytes()
            && let Some(index) = LETTERS_AND_DIGITS.bytes().position(|b| b == *byte)
        {
            return Some(Self(34 + index as i32));
        }
        if let Some(index) = FUNCTION_TOKENS.iter().position(|t| *t == lower) {
            return Some(Self(90 + index as i32));
        }
        TOKENS
            .iter()
            .find(|(t, _)| *t == lower)
            .map(|(_, value)| Self(*value))
    }

    // Runs of consecutive stored codes and the virtual key at the start of each run.
    // Both directions use the same table, including the gaps for unmapped keys.
    const VK_RANGES: &[(i32, i32, u16)] = &[
        (2, 3, 0x08),
        (5, 6, 0x0C),
        (7, 8, 0x13),
        (13, 13, 0x1B),
        (18, 43, 0x20),  // Space through Help, then the number row
        (44, 72, 0x41),  // A-Z, Windows and Apps
        (73, 113, 0x5F), // Sleep, numpad and F1-F24
        (114, 115, 0x90),
        (116, 139, 0xA0), // sided modifiers, browser and media keys
        (140, 146, 0xBA),
        (149, 153, 0xDB),
        (154, 154, 0xE2),
    ];

    pub fn virtual_key(self) -> Option<u16> {
        Self::VK_RANGES.iter().find_map(|&(first, last, vk)| {
            (first..=last)
                .contains(&self.0)
                .then(|| vk + (self.0 - first) as u16)
        })
    }

    pub fn from_virtual_key(vk: u16) -> Option<Self> {
        Self::VK_RANGES.iter().find_map(|&(first, last, base)| {
            let offset = i32::from(vk.checked_sub(base)?);
            (offset <= last - first).then_some(Key(first + offset))
        })
    }

    /// The Windows virtual-key code of a push-to-talk key, for polling its state. Stored keys
    /// use the legacy numeric key encoding, which differs from virtual-key codes.
    pub fn talk_virtual_key(self) -> Option<u16> {
        Some(match self {
            Self(90..=113) => 0x70 + (self.0 - 90) as u16,
            Self::LEFT_SHIFT => 0xA0,
            Self::RIGHT_SHIFT => 0xA1,
            Self::LEFT_CTRL => 0xA2,
            Self::RIGHT_CTRL => 0xA3,
            Self::RIGHT_ALT => 0xA5,
            Self::CAPS_LOCK => 0x14,
            Self::PAUSE => 0x13,
            Self::SCROLL => 0x91,
            Self::INSERT => 0x2D,
            Self::NUM_PAD_0 => 0x60,
            Self::MULTIPLY => 0x6A,
            Self::DIVIDE => 0x6F,
            _ => return None,
        })
    }

    /// Modifier keys never make up a chord themselves.
    pub fn is_modifier(self) -> bool {
        matches!(self.0, 70 | 71 | 116..=121)
    }

    fn usable(self) -> bool {
        // None, Back, Enter, Escape, ImeProcessed, System and DeadCharProcessed.
        self.index().is_some()
            && !self.is_modifier()
            && !matches!(self.0, 0 | 2 | 6 | 13 | 155 | 156 | 172)
    }

    fn label(self) -> Cow<'static, str> {
        let fixed = match self.0 {
            142 => ",",
            141 | 85 => "+",
            143 => "−",
            144 | 88 => ".",
            145 | 89 => "/",
            149 => "[",
            151 => "]",
            140 => ";",
            152 => "'",
            146 => "`",
            150 | 154 => "\\",
            87 => "-",
            84 => "*",
            34..=43 => &LETTERS_AND_DIGITS[(self.0 - 34) as usize..=(self.0 - 34) as usize],
            _ => return self.name(),
        };
        fixed.into()
    }
}

/// `ModifierKeys` flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Mods(pub i32);

impl Mods {
    pub const NONE: Self = Self(0);
    pub const ALT: Self = Self(1);
    pub const CONTROL: Self = Self(2);
    pub const SHIFT: Self = Self(4);
    pub const WINDOWS: Self = Self(8);

    pub const fn new(control: bool, shift: bool, alt: bool) -> Self {
        Self((alt as i32) | (control as i32) << 1 | (shift as i32) << 2)
    }

    pub const fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }
}

impl BitOr for Mods {
    type Output = Self;
    fn bitor(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

impl BitAnd for Mods {
    type Output = Self;
    fn bitand(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }
}

/// One key with modifiers, or (when `keys` is set) two to four keys held together.
#[derive(Clone, Debug, Default)]
pub struct Chord {
    pub key: Key,
    pub mods: Mods,
    /// Comma-separated key names of a multi-key chord.
    pub keys: String,
}

#[derive(Deserialize)]
#[serde(rename_all = "PascalCase", default)]
#[derive(Default)]
struct StoredChord {
    key: Option<Key>,
    mods: Option<Mods>,
    keys: Option<String>,
}

impl<'de> Deserialize<'de> for Chord {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let stored = StoredChord::deserialize(deserializer)?;
        Ok(Self {
            key: stored.key.unwrap_or_default(),
            mods: stored.mods.unwrap_or_default(),
            keys: stored.keys.unwrap_or_default(),
        })
    }
}

impl Serialize for Chord {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut chord = serializer.serialize_struct("Chord", 3)?;
        chord.serialize_field("Keys", &self.keys)?;
        chord.serialize_field("Key", &self.key)?;
        chord.serialize_field("Mods", &self.mods)?;
        chord.end()
    }
}

impl Chord {
    pub const fn new(key: Key, mods: Mods) -> Self {
        Self {
            key,
            mods,
            keys: String::new(),
        }
    }

    /// What a captured press stores: one key directly, several as a sorted name list.
    pub fn from_keys(keys: &[Key], mods: Mods) -> Self {
        if let [key] = keys {
            return Self::new(*key, mods);
        }
        let mut keys = keys.to_vec();
        keys.sort_unstable();
        keys.dedup();
        let names: Vec<_> = keys.into_iter().map(Key::name).collect();
        Self {
            key: Key::NONE,
            mods,
            keys: names.join(","),
        }
    }

    pub fn is_multi(&self) -> bool {
        !self.keys.is_empty()
    }

    pub fn key_list(&self) -> Vec<Key> {
        if self.is_multi() {
            self.keys
                .split(',')
                .filter_map(Key::parse)
                .filter(|k| *k != Key::NONE)
                .collect()
        } else if self.key == Key::NONE {
            Vec::new()
        } else {
            vec![self.key]
        }
    }

    /// Unbound, which every action may be.
    pub fn is_empty(&self) -> bool {
        !self.is_multi() && self.key == Key::NONE && self.mods == Mods::NONE
    }

    /// Whether the chord may be bound without capturing ordinary typing.
    pub fn allowed(&self) -> bool {
        const PERMITTED: i32 = Mods::SHIFT.0 | Mods::CONTROL.0 | Mods::ALT.0;
        let plain_mods = self.mods.0 & !PERMITTED == 0;
        if self.is_multi() {
            let keys = self.key_list();
            return (2..=4).contains(&keys.len()) && keys.iter().all(|k| k.usable()) && plain_mods;
        }
        self.is_empty()
            || self.key.usable()
                && plain_mods
                && (self.mods.0 & (Mods::CONTROL.0 | Mods::ALT.0) != 0
                    || (Key::F1.0..=Key::F24.0).contains(&self.key.0))
                && !(self.key == Key::F4 && self.mods.contains(Mods::ALT))
    }

    fn sorted_keys(&self) -> Vec<Key> {
        let mut keys = self.key_list();
        keys.sort_unstable();
        keys
    }
}

impl PartialEq for Chord {
    fn eq(&self, other: &Self) -> bool {
        self.mods == other.mods
            && self.key == other.key
            && self.is_multi() == other.is_multi()
            && (!self.is_multi() || self.sorted_keys() == other.sorted_keys())
    }
}

impl Eq for Chord {}

impl Hash for Chord {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.mods.hash(state);
        if self.is_multi() {
            self.sorted_keys().hash(state);
        } else {
            self.key.hash(state);
        }
    }
}

impl std::fmt::Display for Chord {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut prefix = String::new();
        for (flag, name) in [
            (Mods::CONTROL, "Ctrl+"),
            (Mods::SHIFT, "Shift+"),
            (Mods::ALT, "Alt+"),
        ] {
            if self.mods.contains(flag) {
                prefix.push_str(name);
            }
        }
        if self.is_multi() {
            let keys: Vec<_> = self.sorted_keys().into_iter().map(Key::label).collect();
            write!(f, "{prefix}{}", keys.join(" + "))
        } else if self.key == Key::NONE {
            Ok(())
        } else {
            write!(f, "{prefix}{}", self.key.label())
        }
    }
}

macro_rules! actions {
    ($($variant:ident, $label:literal, $key:ident, $mods:expr;)*) => {
        /// Everything that can be bound.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
        pub enum Action { $($variant,)* }

        impl Action {
            /// In the order of the preferences list.
            pub const ALL: &'static [Action] = &[$(Self::$variant,)*];

            /// The name used in `workspace.json`.
            pub fn id(self) -> &'static str {
                match self { $(Self::$variant => stringify!($variant),)* }
            }

            pub fn label(self) -> &'static str {
                match self { $(Self::$variant => $label,)* }
            }

            pub fn default_chord(self) -> Chord {
                match self { $(Self::$variant => Chord::new(Key::$key, $mods),)* }
            }
        }
    };
}

const CTRL: Mods = Mods::CONTROL;
const CTRL_SHIFT: Mods = Mods::new(true, true, false);

actions! {
    Switch, "Find channel or DM", K, CTRL;
    NewTab, "Open channel in a tab", T, CTRL;
    NextTab, "Next tab", TAB, CTRL;
    PrevTab, "Previous tab", TAB, CTRL_SHIFT;
    CloseTab, "Close tab", W, CTRL;
    Reopen, "Reopen closed tab", T, CTRL_SHIFT;
    Back, "Go back", LEFT, Mods::ALT;
    Forward, "Go forward", RIGHT, Mods::ALT;
    Find, "Find in this channel", F, CTRL;
    Star, "Toggle favorite", D, CTRL;
    Attach, "Attach files", U, CTRL;
    ToggleMembers, "Toggle members", U, CTRL_SHIFT;
    Explore, "Search conversations", F, CTRL_SHIFT;
    Bookmarks, "Bookmarks", P, CTRL_SHIFT;
    Inbox, "Activity", I, CTRL_SHIFT;
    MarkChannel, "Mark read locally", R, CTRL_SHIFT;
    Refresh, "Refresh messages", F5, Mods::NONE;
    ToggleSidebar, "Toggle sidebar", B, CTRL;
    ToggleStatus, "Toggle status bar", B, CTRL_SHIFT;
    Theme, "Choose theme", L, CTRL;
    Bigger, "Larger text", OEM_PLUS, CTRL;
    Smaller, "Smaller text", OEM_MINUS, CTRL;
    Preferences, "Preferences", OEM_COMMA, CTRL;
    MuteVoice, "Toggle microphone", M, CTRL_SHIFT;
    DeafenVoice, "Toggle deafen", D, CTRL_SHIFT;
    ShareScreen, "Go Live", S, CTRL_SHIFT;
    CallDetails, "Voice mixer", M, Mods::ALT;
    Help, "Keyboard shortcuts", F1, Mods::NONE;
}

impl Action {
    pub fn from_id(id: &str) -> Option<Self> {
        Self::ALL.iter().copied().find(|a| a.id() == id)
    }

    /// The user's chord, or the default.
    pub fn chord(self, settings: &Settings) -> Chord {
        settings
            .shortcuts
            .get(self.id())
            .cloned()
            .unwrap_or_else(|| self.default_chord())
    }
}

/// Why the current bindings cannot be applied, if they cannot.
pub fn conflict(settings: &Settings) -> Option<String> {
    let mut used: Vec<(Chord, &'static str)> = Vec::with_capacity(Action::ALL.len());
    for &action in Action::ALL {
        let chord = action.chord(settings);
        if !chord.allowed() {
            return Some("Use Ctrl, Alt, a function key, or a multi-key chord.".into());
        }
        if !chord.is_multi() && chord.key == Key::NONE {
            continue;
        }
        if tab_number(&chord).is_some() {
            return Some("Ctrl+1 through Ctrl+9 select tabs.".into());
        }
        if let Some(talk) = settings.audio.active_talk_key()
            && chord.key == talk
        {
            return Some(format!(
                "{chord} conflicts with the push-to-talk key ({}).",
                talk.name()
            ));
        }
        if let Some((_, other)) = used.iter().find(|(c, _)| *c == chord) {
            return Some(format!("{chord} is also used by {other}."));
        }
        used.push((chord, action.label()));
    }
    None
}

/// Drops custom bindings that are unusable or clash, as settings normalization does.
pub(crate) fn normalize(settings: &mut Settings) {
    let mut used = HashSet::new();
    for &action in Action::ALL {
        let mut chord = action.chord(settings);
        if chord.is_empty() {
            continue;
        }
        let custom = settings.shortcuts.contains_key(action.id());
        let mut valid = chord.allowed() && (chord.is_multi() || chord.key != Key::NONE);
        if custom && (!valid || !used.insert(chord.clone())) {
            settings.shortcuts.shift_remove(action.id());
            chord = action.default_chord();
            valid = chord.allowed();
        }
        if !valid || !used.insert(chord.clone()) {
            let owner = settings
                .shortcuts
                .iter()
                .find(|(id, value)| **value == chord && id.as_str() != action.id())
                .map(|(id, _)| id.clone());
            if let Some(owner) = owner {
                settings.shortcuts.shift_remove(&owner);
                used.remove(&chord);
            }
            used.insert(chord);
        }
    }
    if let Some(talk) = settings.audio.active_talk_key() {
        for &action in Action::ALL {
            if settings.shortcuts.contains_key(action.id()) && action.chord(settings).key == talk {
                settings.shortcuts.shift_remove(action.id());
            }
        }
    }
    if conflict(settings).is_some() {
        settings.shortcuts.clear();
    }
}

/// Zero-based tab selected by `Ctrl+1` to `Ctrl+9`.
fn tab_number(chord: &Chord) -> Option<usize> {
    (!chord.is_multi()
        && chord.mods == Mods::CONTROL
        && (Key::D1.0..=Key::D9.0).contains(&chord.key.0))
    .then(|| (chord.key.0 - Key::D1.0) as usize)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Command {
    SelectTab(usize),
    Run(Action),
}

/// Looks up a single-key press. Numpad plus and minus stand in for the text-size keys.
pub fn command(settings: &Settings, chord: &Chord) -> Option<Command> {
    if let Some(tab) = tab_number(chord) {
        return Some(Command::SelectTab(tab));
    }
    let find = |chord: &Chord| {
        // As in the C# command table, a later action replaces an earlier one.
        Action::ALL.iter().rev().copied().find(|a| {
            let bound = a.chord(settings);
            (bound.is_multi() || bound.key != Key::NONE) && bound == *chord
        })
    };
    let numpad = match chord.key {
        Key::ADD => Some(Key::OEM_PLUS),
        Key::SUBTRACT => Some(Key::OEM_MINUS),
        _ => None,
    };
    find(chord)
        .or_else(|| {
            find(&Chord::new(
                numpad.filter(|_| chord.mods == Mods::CONTROL)?,
                chord.mods,
            ))
        })
        .map(Command::Run)
}

/// The multi-key binding completed by the held keys, longest first. `fired` holds
/// actions already run during this hold.
pub fn multi_command(
    settings: &Settings,
    held: &[Key],
    mods: Mods,
    fired: &[Action],
) -> Option<Action> {
    Action::ALL
        .iter()
        .copied()
        .filter(|a| !fired.contains(a))
        .filter_map(|a| {
            let chord = a.chord(settings);
            let keys = chord.key_list();
            (chord.is_multi() && mods.contains(chord.mods) && keys.iter().all(|k| held.contains(k)))
                .then_some((a, keys.len()))
        })
        .max_by_key(|(_, length)| *length)
        .map(|(action, _)| action)
}
