//! Notification sounds: which one plays ([`resolve`]), short original chimes
//! synthesized on demand, and WAV scaling and parsing for custom files.

mod packs;
pub use aaacord_state::settings::SoundPack;
pub use packs::builtin_wave;

use std::borrow::Cow;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Cue {
    Ping,
    Mention,
    Join,
    Leave,
    Disconnect,
    Mute,
    Unmute,
    Deafen,
    Undeafen,
    Incoming,
    Outgoing,
}

impl Cue {
    pub const ALL: [Self; 11] = [
        Self::Ping,
        Self::Mention,
        Self::Join,
        Self::Leave,
        Self::Disconnect,
        Self::Mute,
        Self::Unmute,
        Self::Deafen,
        Self::Undeafen,
        Self::Incoming,
        Self::Outgoing,
    ];

    /// The name stored in settings.
    pub fn name(self) -> &'static str {
        match self {
            Self::Ping => "Ping",
            Self::Mention => "Mention",
            Self::Join => "Join",
            Self::Leave => "Leave",
            Self::Disconnect => "Disconnect",
            Self::Mute => "Mute",
            Self::Unmute => "Unmute",
            Self::Deafen => "Deafen",
            Self::Undeafen => "Undeafen",
            Self::Incoming => "Incoming",
            Self::Outgoing => "Outgoing",
        }
    }

    pub fn filename(self) -> String {
        format!("{}.wav", self.name().to_ascii_lowercase())
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Incoming => "Incoming call",
            Self::Outgoing => "Outgoing call",
            other => other.name(),
        }
    }
}

/// The stored choice for silence.
pub const NONE: &str = "none";

/// Parses `Ping` or `cue:Ping`, ignoring case.
pub fn parse_cue(value: &str) -> Option<Cue> {
    let text = value.trim();
    let name = match text.get(..4) {
        Some(prefix) if prefix.eq_ignore_ascii_case("cue:") => &text[4..],
        _ => text,
    }
    .trim();
    Cue::ALL
        .into_iter()
        .find(|c| c.name().eq_ignore_ascii_case(name))
}

/// A stored choice: empty (default), `none`, `cue:Name` or a local `.wav` path.
/// Network paths, control characters and other extensions become the default.
pub fn normalize_choice(value: &str) -> String {
    let text = value.trim();
    if text.is_empty() {
        return String::new();
    }
    if text.eq_ignore_ascii_case(NONE) {
        return NONE.into();
    }
    if let Some(cue) = parse_cue(text) {
        return format!("cue:{}", cue.name());
    }
    let wav = text
        .len()
        .checked_sub(4)
        .and_then(|at| text.get(at..))
        .is_some_and(|e| e.eq_ignore_ascii_case(".wav"));
    if !wav
        || text.encode_utf16().count() > 260
        || text.chars().any(|c| c.is_control() || c == '|')
        || text.starts_with(r"\\")
        || text.starts_with("//")
    {
        return String::new();
    }
    text.into()
}

pub fn choice_label(value: &str) -> String {
    let value = normalize_choice(value);
    if value.is_empty() {
        "Default (built-in)".into()
    } else if value == NONE {
        "None".into()
    } else if let Some(cue) = parse_cue(&value) {
        cue.label().into()
    } else {
        let name = value.rsplit(['\\', '/']).next().unwrap_or(&value);
        format!("Custom: {name}")
    }
}

/// The preference list: every built-in choice, plus the current custom file.
pub fn choices(current: &str) -> Vec<(String, String)> {
    let mut list = vec![(String::new(), "Default (built-in)".to_owned())];
    list.extend(
        Cue::ALL
            .iter()
            .map(|c| (format!("cue:{}", c.name()), c.label().to_owned())),
    );
    list.push((NONE.into(), "None".into()));
    let current = normalize_choice(current);
    if !current.is_empty() && list.iter().all(|(v, _)| *v != current) {
        let label = choice_label(&current);
        list.push((current, label));
    }
    list
}

/// Sound preferences, named after the 0.10.0 settings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CueSettings {
    pub notify_sound: bool,
    pub sound_volume: i32,
    pub notify_none: bool,
    pub message_pings: bool,
    pub ring_sounds: bool,
    pub voice_sounds: bool,
    pub disconnect_sounds: bool,
    pub ping_enabled: bool,
    pub mention_enabled: bool,
    pub join_enabled: bool,
    pub leave_enabled: bool,
    /// Mute, unmute, deafen and undeafen.
    pub mute_enabled: bool,
    pub call_enabled: bool,
    pub ping_sound: String,
    pub mention_sound: String,
    pub join_sound: String,
    pub leave_sound: String,
    pub disconnect_sound: String,
    pub call_sound: String,
}

impl Default for CueSettings {
    fn default() -> Self {
        Self {
            notify_sound: true,
            sound_volume: 100,
            notify_none: false,
            message_pings: true,
            ring_sounds: true,
            voice_sounds: true,
            disconnect_sounds: true,
            ping_enabled: true,
            mention_enabled: true,
            join_enabled: true,
            leave_enabled: true,
            mute_enabled: true,
            call_enabled: true,
            ping_sound: String::new(),
            mention_sound: String::new(),
            join_sound: String::new(),
            leave_sound: String::new(),
            disconnect_sound: String::new(),
            call_sound: String::new(),
        }
    }
}

/// Deafen silences everything but its own toggle. DND silences pings, mentions and
/// rings, not join, leave, disconnect or the mic buttons.
pub fn silenced(cue: Cue, dnd: bool, deafened: bool) -> bool {
    (deafened && !matches!(cue, Cue::Deafen | Cue::Undeafen))
        || (dnd
            && matches!(
                cue,
                Cue::Ping | Cue::Mention | Cue::Incoming | Cue::Outgoing
            ))
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Source {
    Builtin(Cue),
    /// A custom WAV file the caller reads.
    File(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Sound {
    pub source: Source,
    /// 1 to 100.
    pub volume: u8,
}

/// Applies the preferences. `disconnect` marks a leave caused by sign-out or an
/// account switch. Muted rooms are decided by the caller.
pub fn choose(cue: Cue, disconnect: bool, settings: &CueSettings) -> Option<Sound> {
    let s = settings;
    if s.notify_none {
        return None;
    }
    let mut fallback = cue;
    let (enabled, choice) = match cue {
        Cue::Ping => (
            s.notify_sound && s.message_pings && s.ping_enabled,
            &*s.ping_sound,
        ),
        Cue::Mention => (
            s.notify_sound && s.message_pings && s.mention_enabled,
            &*s.mention_sound,
        ),
        Cue::Join => (s.voice_sounds && s.join_enabled, &*s.join_sound),
        Cue::Leave if !disconnect => (s.voice_sounds && s.leave_enabled, &*s.leave_sound),
        Cue::Leave | Cue::Disconnect => {
            if s.disconnect_sound.is_empty() {
                fallback = Cue::Disconnect;
            }
            (s.voice_sounds && s.disconnect_sounds, &*s.disconnect_sound)
        }
        Cue::Mute | Cue::Unmute | Cue::Deafen | Cue::Undeafen => {
            (s.voice_sounds && s.mute_enabled, "")
        }
        Cue::Incoming | Cue::Outgoing => (s.ring_sounds && s.call_enabled, &*s.call_sound),
    };
    if !enabled {
        return None;
    }
    let choice = normalize_choice(choice);
    let volume = s.sound_volume.clamp(0, 100) as u8;
    if choice == NONE || volume == 0 {
        return None;
    }
    let source = if choice.is_empty() {
        Source::Builtin(fallback)
    } else {
        parse_cue(&choice).map_or(Source::File(choice), Source::Builtin)
    };
    Some(Sound { source, volume })
}

/// [`silenced`] then [`choose`].
pub fn resolve(
    cue: Cue,
    disconnect: bool,
    dnd: bool,
    deafened: bool,
    settings: &CueSettings,
) -> Option<Sound> {
    if silenced(cue, dnd, deafened) {
        None
    } else {
        choose(cue, disconnect, settings)
    }
}

const RATE: usize = 24_000;

/// Start and length in milliseconds, and pitch.
fn notes(cue: Cue) -> &'static [(usize, usize, f64)] {
    match cue {
        Cue::Ping => &[(0, 145, 880.0), (65, 210, 1318.51)],
        Cue::Mention => &[(0, 160, 987.77), (80, 180, 1318.51), (160, 220, 1567.98)],
        Cue::Join => &[(0, 140, 523.25), (85, 175, 783.99)],
        Cue::Leave => &[(0, 150, 659.25), (90, 205, 440.0)],
        Cue::Disconnect => &[(0, 150, 587.33), (95, 180, 493.88), (190, 240, 392.0)],
        Cue::Mute => &[(0, 75, 520.0), (50, 95, 390.0)],
        Cue::Unmute => &[(0, 75, 390.0), (50, 95, 520.0)],
        Cue::Deafen => &[(0, 85, 440.0), (60, 110, 293.66)],
        Cue::Undeafen => &[(0, 85, 293.66), (60, 110, 440.0)],
        Cue::Incoming => &[
            (0, 220, 659.25),
            (140, 220, 783.99),
            (280, 310, 987.77),
            (680, 220, 783.99),
            (820, 320, 987.77),
        ],
        Cue::Outgoing => &[
            (0, 370, 440.0),
            (0, 370, 523.25),
            (500, 370, 440.0),
            (500, 370, 523.25),
        ],
    }
}

/// A 24 kHz mono 16-bit WAV of the cue at `volume` percent. Each note fades in and
/// out to avoid clicks.
pub fn wave(cue: Cue, volume: i32) -> Vec<u8> {
    let gain = f64::from(volume.clamp(0, 100)) / 100.0;
    let notes = notes(cue);
    let length = notes.iter().map(|(at, len, _)| at + len).max().unwrap_or(0) * RATE / 1000;
    let mut samples = vec![0.0f64; length];
    for &(at, len, hz) in notes {
        let count = len * RATE / 1000;
        for i in 0..count {
            let t = i as f64 / RATE as f64;
            let envelope = (t * 90.0).min(1.0) * (1.0 - i as f64 / count as f64).powf(1.6);
            let phase = std::f64::consts::TAU * hz * t;
            samples[at * RATE / 1000 + i] += envelope * (phase.sin() + 0.12 * (2.0 * phase).sin());
        }
    }
    mono_wave(
        RATE,
        samples
            .into_iter()
            .map(|sample| (sample * 6900.0 * gain) as i16),
    )
}

fn mono_wave(rate: usize, samples: impl ExactSizeIterator<Item = i16>) -> Vec<u8> {
    let data = (samples.len() * 2) as u32;
    let mut file = Vec::with_capacity(44 + data as usize);
    file.extend_from_slice(b"RIFF");
    file.extend_from_slice(&(36 + data).to_le_bytes());
    file.extend_from_slice(b"WAVEfmt ");
    file.extend_from_slice(&16u32.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&1u16.to_le_bytes());
    file.extend_from_slice(&(rate as u32).to_le_bytes());
    file.extend_from_slice(&(rate as u32 * 2).to_le_bytes());
    file.extend_from_slice(&2u16.to_le_bytes());
    file.extend_from_slice(&16u16.to_le_bytes());
    file.extend_from_slice(b"data");
    file.extend_from_slice(&data.to_le_bytes());
    for sample in samples {
        file.extend_from_slice(&sample.to_le_bytes());
    }
    file
}

struct Layout {
    format: u16,
    channels: u16,
    rate: u32,
    bits: u16,
    data: std::ops::Range<usize>,
}

fn u16_at(bytes: &[u8], at: usize) -> u16 {
    u16::from_le_bytes([bytes[at], bytes[at + 1]])
}

fn u32_at(bytes: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]])
}

/// Walks the chunks up to `data`. Oversized chunk lengths are clamped to the file.
fn layout(wav: &[u8]) -> Option<Layout> {
    if wav.len() < 12 || &wav[..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return None;
    }
    let (mut format, mut channels, mut rate, mut bits) = (1, 0, 0, 16);
    let mut position = 12;
    while position + 8 <= wav.len() {
        let body = position + 8;
        let size = (u32_at(wav, position + 4) as usize).min(wav.len() - body);
        match &wav[position..position + 4] {
            b"fmt " if size >= 16 => {
                format = u16_at(wav, body);
                channels = u16_at(wav, body + 2);
                rate = u32_at(wav, body + 4);
                bits = u16_at(wav, body + 14);
                // WAVE_FORMAT_EXTENSIBLE names the real format in its GUID.
                if format == 0xFFFE && size >= 26 {
                    format = u16_at(wav, body + 24);
                }
            }
            b"data" => {
                return (size > 0).then_some(Layout {
                    format,
                    channels,
                    rate,
                    bits,
                    data: body..body + size,
                });
            }
            _ => {}
        }
        position = body + size + (size & 1);
    }
    None
}

/// A copy of a WAV file at `volume` percent. Files that are not recognised 8, 16 or
/// 24-bit PCM or 32-bit float pass through unchanged.
pub fn scale_wave(wav: &[u8], volume: i32) -> Cow<'_, [u8]> {
    let volume = volume.clamp(0, 100);
    let layout = if volume >= 100 { None } else { layout(wav) };
    let Some(layout) = layout else {
        return Cow::Borrowed(wav);
    };
    let factor = f64::from(volume) / 100.0;
    let mut copy = wav.to_vec();
    let data = &mut copy[layout.data];
    match (layout.format, layout.bits) {
        (1, 16) => {
            for s in data.as_chunks_mut::<2>().0 {
                let value = f64::from(i16::from_le_bytes([s[0], s[1]])) * factor;
                s.copy_from_slice(&(value.round_ties_even() as i16).to_le_bytes());
            }
        }
        (1, 8) => {
            for s in data {
                let value = 128.0 + (f64::from(*s) - 128.0) * factor;
                *s = value.round_ties_even().clamp(0.0, 255.0) as u8;
            }
        }
        (1, 24) => {
            for s in data.as_chunks_mut::<3>().0 {
                let value = i32::from_le_bytes([0, s[0], s[1], s[2]]) >> 8;
                let scaled = (f64::from(value) * factor).round_ties_even() as i32;
                s.copy_from_slice(&scaled.to_le_bytes()[..3]);
            }
        }
        (3, 32) => {
            for s in data.as_chunks_mut::<4>().0 {
                let value = f32::from_le_bytes([s[0], s[1], s[2], s[3]]) * factor as f32;
                s.copy_from_slice(&value.to_le_bytes());
            }
        }
        _ => return Cow::Borrowed(wav),
    }
    Cow::Owned(copy)
}

/// Largest custom file decoded.
const MAX_DATA: usize = 32 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("Unsupported WAV file.")]
pub struct WaveError;

/// Interleaved 16-bit audio.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Pcm {
    pub rate: u32,
    pub channels: u16,
    pub samples: Vec<i16>,
}

/// Reads 8, 16, 24 or 32-bit PCM and 32-bit float WAV.
pub fn parse_wave(wav: &[u8]) -> Result<Pcm, WaveError> {
    let layout = layout(wav).ok_or(WaveError)?;
    if !(1..=8).contains(&layout.channels)
        || !(8_000..=192_000).contains(&layout.rate)
        || layout.data.len() > MAX_DATA
    {
        return Err(WaveError);
    }
    let data = &wav[layout.data];
    let mut samples: Vec<i16> = match (layout.format, layout.bits) {
        (1, 8) => data.iter().map(|&s| (i16::from(s) - 128) << 8).collect(),
        (1, 16) => data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes([s[0], s[1]]))
            .collect(),
        (1, 24) => data
            .as_chunks::<3>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes([s[1], s[2]]))
            .collect(),
        (1, 32) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|s| i16::from_le_bytes([s[2], s[3]]))
            .collect(),
        (3, 32) => data
            .as_chunks::<4>()
            .0
            .iter()
            .map(|s| (f32::from_le_bytes([s[0], s[1], s[2], s[3]]) * 32_767.0) as i16)
            .collect(),
        _ => return Err(WaveError),
    };
    let channels = usize::from(layout.channels);
    samples.truncate(samples.len() / channels * channels);
    if samples.is_empty() {
        return Err(WaveError);
    }
    Ok(Pcm {
        rate: layout.rate,
        channels: layout.channels,
        samples,
    })
}

impl Pcm {
    /// Converts to the render format: 48 kHz stereo, linearly resampled. Extra
    /// channels are dropped.
    pub fn to_render(&self) -> Vec<i16> {
        let channels = usize::from(self.channels.max(1));
        let frames = self.samples.len() / channels;
        let rate = self.rate.max(1) as u64;
        let count = (frames as u64 * 48_000 / rate) as usize;
        let mut out = Vec::with_capacity(count * 2);
        for i in 0..count {
            let position = i as u64 * rate;
            let index = (position / 48_000) as usize;
            let fraction = (position % 48_000) as i64;
            for channel in [0, 1.min(channels - 1)] {
                let a = i64::from(self.samples[index * channels + channel]);
                let b = i64::from(self.samples[(index + 1).min(frames - 1) * channels + channel]);
                out.push((a + (b - a) * fraction / 48_000) as i16);
            }
        }
        out
    }
}

/// A cue being played through a render callback.
#[derive(Clone)]
pub struct Clip {
    samples: Arc<[i16]>,
    position: usize,
}

impl Clip {
    /// From a WAV file, such as [`wave`] or a custom one passed through
    /// [`scale_wave`].
    pub fn from_wave(wav: &[u8]) -> Result<Self, WaveError> {
        Ok(Self {
            samples: parse_wave(wav)?.to_render().into(),
            position: 0,
        })
    }

    /// Fills `out` with the next samples, padding with silence. `false` when done.
    pub fn fill(&mut self, out: &mut [i16]) -> bool {
        let rest = &self.samples[self.position..];
        let count = rest.len().min(out.len());
        out[..count].copy_from_slice(&rest[..count]);
        out[count..].fill(0);
        self.position += count;
        self.position < self.samples.len()
    }
}
