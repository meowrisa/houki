//! Voice, screen-share and notification-sound options stored inside the settings.

use super::wire::{numbered, stored};
use crate::shortcuts::Key;
use aaacord_types::MAX_VOLUME;

numbered! {
    pub enum MicMode {
        PushToTalk = 0,
        VoiceActivity = 1,
        Open = 2,
    }
    default = PushToTalk, undefined = PushToTalk
}

stored! {
    /// `Voice.VoiceOptions`. Device fields hold device ids, never list positions.
    #[derive(Clone, Debug, PartialEq)]
    pub struct VoiceOptions {
        "Input" => pub input: String = String::new(),
        "Output" => pub output: String = String::new(),
        "Gain" => pub gain: i32 = 100,
        "Volume" => pub volume: i32 = 90,
        "Threshold" => pub threshold: i32 = 3,
        "Mode" => pub mode: MicMode = MicMode::PushToTalk,
        "TalkKey" => pub talk_key: Key = Key::F8,
        "BackgroundPtt" => pub background_ptt: bool = false,
        "NoiseReduction" => pub noise_reduction: i32 = 0,
        "BitrateKbps" => pub bitrate_kbps: i32 = 64,
        "ReleaseMs" => pub release_ms: i32 = 240,
    }
}

impl VoiceOptions {
    pub fn normalize(&mut self) {
        self.gain = self.gain.clamp(0, 200);
        self.volume = self.volume.clamp(0, MAX_VOLUME);
        self.threshold = self.threshold.clamp(0, 60);
        self.noise_reduction = self.noise_reduction.clamp(0, 100);
        self.bitrate_kbps = self.bitrate_kbps.clamp(16, 128);
        self.release_ms = self.release_ms.clamp(0, 1000);
        if !Self::allowed_key(self.talk_key) {
            self.talk_key = Key::F8;
        }
    }

    /// Keys usable for push to talk.
    pub fn allowed_key(key: Key) -> bool {
        (Key::F2.0..=Key::F24.0).contains(&key.0)
            || matches!(
                key,
                Key::LEFT_CTRL
                    | Key::RIGHT_CTRL
                    | Key::RIGHT_ALT
                    | Key::CAPS_LOCK
                    | Key::PAUSE
                    | Key::SCROLL
                    | Key::INSERT
                    | Key::LEFT_SHIFT
                    | Key::RIGHT_SHIFT
                    | Key::NUM_PAD_0
                    | Key::MULTIPLY
                    | Key::DIVIDE
            )
    }

    /// The push-to-talk key, when push to talk is the mode and the key is usable.
    pub fn active_talk_key(&self) -> Option<Key> {
        (self.mode == MicMode::PushToTalk && Self::allowed_key(self.talk_key))
            .then_some(self.talk_key)
    }
}

stored! {
    /// `Sharing.ShareOptions`.
    #[derive(Clone, Debug, PartialEq)]
    pub struct ShareOptions {
        "Height" => pub height: i32 = 720,
        "Fps" => pub fps: i32 = 12,
        "Quality" => pub quality: i32 = 76,
        "Cursor" => pub cursor: bool = true,
    }
}

impl ShareOptions {
    pub const LIVE_HEIGHTS: [i32; 6] = [1440, 1080, 720, 540, 480, 360];
    pub const LIVE_RATES: [i32; 3] = [15, 30, 60];
    pub const HEIGHTS: [i32; 5] = [360, 540, 720, 1080, 1440];
    pub const RATES: [i32; 8] = [5, 10, 12, 15, 20, 24, 30, 60];
    pub const PRESETS: [&'static str; 5] =
        ["Balanced", "Gaming", "Clear text", "Low data", "Custom"];

    /// Go Live quality; unsupported values read as 720p30.
    pub fn live(height: i32, cursor: bool, fps: i32) -> Self {
        Self {
            height: if Self::LIVE_HEIGHTS.contains(&height) {
                height
            } else {
                720
            },
            fps: if Self::LIVE_RATES.contains(&fps) {
                fps
            } else {
                30
            },
            cursor,
            ..Self::default()
        }
    }

    pub fn live_bitrate(&self) -> u32 {
        let base: u32 = match self.height {
            ..=360 => 700_000,
            361..=540 => 1_400_000,
            541..=720 => 2_500_000,
            721..=1080 => 5_000_000,
            _ => 9_000_000,
        };
        base * if self.fps == 60 { 3 } else { 2 } / 2
    }

    pub fn with_preset(&self, index: usize) -> Self {
        let (height, fps, quality) = match index {
            0 => (720, 12, 76),
            1 => (720, 60, 70),
            2 => (1440, 15, 89),
            3 => (360, 5, 55),
            _ => return self.clone(),
        };
        Self {
            height,
            fps,
            quality,
            ..self.clone()
        }
    }

    /// Index into [`Self::PRESETS`]; the last one is "Custom".
    pub fn preset(&self) -> usize {
        (0..Self::PRESETS.len())
            .find(|&i| *self == self.with_preset(i))
            .unwrap_or(Self::PRESETS.len() - 1)
    }

    pub fn normalize(&mut self) {
        if !Self::HEIGHTS.contains(&self.height) {
            self.height = 720;
        }
        if !Self::RATES.contains(&self.fps) {
            self.fps = 12;
        }
        self.quality = self.quality.clamp(40, 90);
    }
}

/// Stored notification sound choices: `""` default, `"none"`, `"cue:Name"` or a local `.wav` path.
pub mod sound {
    pub const NONE: &str = "none";
    /// Built-in cues in their C# numeric order.
    pub const CUES: [&str; 11] = [
        "Ping",
        "Mention",
        "Join",
        "Leave",
        "Disconnect",
        "Mute",
        "Unmute",
        "Deafen",
        "Undeafen",
        "Incoming",
        "Outgoing",
    ];

    /// The cue named by `value`, with or without the `cue:` prefix.
    pub fn cue(value: &str) -> Option<&'static str> {
        let mut text = value.trim();
        if text
            .get(..4)
            .is_some_and(|p| p.eq_ignore_ascii_case("cue:"))
        {
            text = text[4..].trim();
        }
        if let Some(name) = CUES.iter().find(|name| name.eq_ignore_ascii_case(text)) {
            return Some(name);
        }
        CUES.get(text.parse::<usize>().ok()?).copied()
    }

    pub fn normalize(value: &str) -> String {
        let text = value.trim();
        if text.is_empty() {
            return String::new();
        }
        if text.eq_ignore_ascii_case(NONE) {
            return NONE.into();
        }
        if let Some(name) = cue(text) {
            return format!("cue:{name}");
        }
        let file = text.rsplit(['\\', '/', ':']).next().unwrap_or("");
        let wav = file
            .rsplit_once('.')
            .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("wav"));
        if text.encode_utf16().count() > 260
            || text.chars().any(|c| c.is_control() || c == '|')
            || text.starts_with(r"\\")
            || text.starts_with("//")
            || !wav
        {
            return String::new();
        }
        text.into()
    }

    pub fn is_custom(value: &str) -> bool {
        !value.is_empty()
            && value != NONE
            && !value
                .get(..4)
                .is_some_and(|p| p.eq_ignore_ascii_case("cue:"))
    }
}
