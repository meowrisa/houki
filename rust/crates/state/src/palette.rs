//! The seven palettes in light and dark as `0xRRGGBB`, their derived colors and the
//! contrast helpers. Also the server-group color choices.

use crate::settings::wire::numbered;

numbered! {
    pub enum Palette {
        Relay = 0,
        Catppuccin = 1,
        TokyoNight = 2,
        Nord = 3,
        RosePine = 4,
        Solarized = 5,
        Gruvbox = 6,
    }
    default = Relay, undefined = Relay
}

/// The resolved colors of one palette in one mode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Theme {
    pub panel: u32,
    /// Toolbar.
    pub bar: u32,
    /// Inset.
    pub base: u32,
    /// Edge.
    pub line: u32,
    pub hover: u32,
    /// Foreground.
    pub ink: u32,
    /// Secondary foreground.
    pub faint: u32,
    pub accent: u32,
    pub selection: u32,
    pub good: u32,
    pub danger: u32,
    pub idle: u32,
    pub accent_hover: u32,
    pub accent_pressed: u32,
    pub danger_hover: u32,
    pub danger_pressed: u32,
}

/// Panel, toolbar, inset, edge, hover, foreground, secondary, accent.
pub const fn base_colors(palette: Palette, light: bool) -> [u32; 8] {
    let (night, day) = match palette {
        Palette::Relay => (
            [
                0x22242B, 0x2E303A, 0x1C1E24, 0x13151A, 0x3D404E, 0xEAECF5, 0xA7ABBD, 0xA7B5FF,
            ],
            [
                0xECEEF4, 0xF9FAFD, 0xDFE2EB, 0xC6CAD6, 0xD8DDEA, 0x242635, 0x555D75, 0x4058B0,
            ],
        ),
        Palette::Catppuccin => (
            [
                0x1E1E2E, 0x313244, 0x181825, 0x11111B, 0x45475A, 0xCDD6F4, 0xA6ADC8, 0xCBA6F7,
            ],
            [
                0xEFF1F5, 0xF9FAFC, 0xE6E9EF, 0xBCC0CC, 0xCCD0DA, 0x4C4F69, 0x60637C, 0x8839EF,
            ],
        ),
        Palette::TokyoNight => (
            [
                0x1A1B26, 0x24283B, 0x16161E, 0x101018, 0x343B58, 0xC0CAF5, 0xA9B1D6, 0x7AA2F7,
            ],
            [
                0xE1E2E7, 0xF2F3F7, 0xD5D6DB, 0xBABBC5, 0xC7C9D4, 0x343B58, 0x535B78, 0x2E57AA,
            ],
        ),
        Palette::Nord => (
            [
                0x2E3440, 0x3B4252, 0x262C36, 0x20252D, 0x434C5E, 0xECEFF4, 0xB9C5D6, 0x88C0D0,
            ],
            [
                0xECEFF4, 0xF8FAFC, 0xE5E9F0, 0xC2CDDF, 0xD8DEE9, 0x2E3440, 0x4C566A, 0x315C84,
            ],
        ),
        Palette::RosePine => (
            [
                0x191724, 0x26233A, 0x151320, 0x0E0C16, 0x403D52, 0xE0DEF4, 0xA8A5C3, 0xEBA4AC,
            ],
            [
                0xFAF4ED, 0xFFFAF3, 0xF2E9E1, 0xDCD2CB, 0xE5DBD4, 0x575279, 0x716787, 0x98506B,
            ],
        ),
        Palette::Solarized => (
            [
                0x002B36, 0x073642, 0x00232C, 0x001A21, 0x134956, 0xE3E3CD, 0x93AAB0, 0x61C5BE,
            ],
            [
                0xFDF6E3, 0xFFFBF0, 0xEEE8D5, 0xD6CEB9, 0xE7DFC7, 0x334F57, 0x53686E, 0x006F76,
            ],
        ),
        Palette::Gruvbox => (
            [
                0x282828, 0x3C3836, 0x1D2021, 0x151817, 0x504945, 0xEBDBB2, 0xBDAE93, 0xFABD2F,
            ],
            [
                0xFBF1C7, 0xFFF8D9, 0xEEE2B7, 0xCEBF96, 0xE5D5A5, 0x3C3836, 0x625548, 0x9A410A,
            ],
        ),
    };
    if light { day } else { night }
}

pub fn theme(palette: Palette, light: bool) -> Theme {
    let [panel, bar, base, line, hover, ink, faint, accent] = base_colors(palette, light);
    let selection = match palette {
        Palette::Relay if light => 0xCCD8F7,
        Palette::Relay => 0x414966,
        // A quarter accent over the panel, with integer channels.
        _ => map_channels(accent, panel, |a, b| {
            ((u16::from(a) + 3 * u16::from(b)) / 4) as u8
        }),
    };
    let pick = |dark: u32, day: u32| if light { day } else { dark };
    let danger = pick(0xFF9E9E, 0xA12934);
    Theme {
        panel,
        bar,
        base,
        line,
        hover,
        ink,
        faint,
        accent,
        selection,
        good: pick(0x74D6B0, 0x177658),
        danger,
        idle: pick(0xE2B24C, 0x8A6100),
        accent_hover: blend(accent, ink, 0.14),
        accent_pressed: blend(accent, ink, 0.28),
        danger_hover: blend(danger, ink, 0.14),
        danger_pressed: blend(danger, ink, 0.28),
    }
}

pub const fn rgb(red: u8, green: u8, blue: u8) -> u32 {
    (red as u32) << 16 | (green as u32) << 8 | blue as u32
}

pub const fn channels(color: u32) -> [u8; 3] {
    [(color >> 16) as u8, (color >> 8) as u8, color as u8]
}

fn map_channels(a: u32, b: u32, f: impl Fn(u8, u8) -> u8) -> u32 {
    let ([ar, ag, ab], [br, bg, bb]) = (channels(a), channels(b));
    rgb(f(ar, br), f(ag, bg), f(ab, bb))
}

/// Linear blend in sRGB, rounding halves to even as the C# client does.
pub fn blend(from: u32, to: u32, amount: f64) -> u32 {
    map_channels(from, to, |a, b| {
        (f64::from(a) + (f64::from(b) - f64::from(a)) * amount).round_ties_even() as u8
    })
}

fn linear(channel: u8) -> f64 {
    let srgb = f64::from(channel) / 255.0;
    if srgb <= 0.04045 {
        srgb / 12.92
    } else {
        ((srgb + 0.055) / 1.055).powf(2.4)
    }
}

/// WCAG relative luminance plus the 0.05 flare term.
pub fn luminance(color: u32) -> f64 {
    let [r, g, b] = channels(color);
    0.2126 * linear(r) + 0.7152 * linear(g) + 0.0722 * linear(b) + 0.05
}

pub fn contrast(a: u32, b: u32) -> f64 {
    let (first, second) = (luminance(a), luminance(b));
    first.max(second) / first.min(second)
}

/// Pulls `color` toward `ink` until it reads against `background` (at most eight steps).
pub fn readable(mut color: u32, background: u32, ink: u32, ratio: f64) -> u32 {
    for _ in 0..8 {
        if contrast(color, background) >= ratio {
            break;
        }
        color = map_channels(color, ink, |a, b| {
            ((u16::from(a) * 3 + u16::from(b)) / 4) as u8
        });
    }
    color
}

/// Colors a server group can take.
pub struct ServerGroupPalette;

impl ServerGroupPalette {
    pub const CHOICES: [(&'static str, &'static str); 10] = [
        ("Indigo", "#5865F2"),
        ("Mint", "#3BA55D"),
        ("Amber", "#FAA61A"),
        ("Rose", "#ED4245"),
        ("Sky", "#00A8FC"),
        ("Violet", "#9B59B6"),
        ("Teal", "#1ABC9C"),
        ("Coral", "#E67E22"),
        ("Pink", "#EB459E"),
        ("Slate", "#7F8C8D"),
    ];
    pub const DEFAULT_COLOR: &'static str = "#5865F2";

    /// The palette color for a group's position, wrapping in both directions.
    pub fn for_index(index: i32) -> &'static str {
        Self::CHOICES[index.rem_euclid(Self::CHOICES.len() as i32) as usize].1
    }

    /// A choice name or 3/6-digit hex as `#RRGGBB`.
    pub fn try_normalize(value: &str) -> Option<String> {
        let text = value.trim();
        if let Some((_, hex)) = Self::CHOICES
            .iter()
            .find(|(name, _)| name.eq_ignore_ascii_case(text))
        {
            return Some((*hex).into());
        }
        let digits = text.strip_prefix('#').unwrap_or(text);
        if !digits.bytes().all(|b| b.is_ascii_hexdigit()) {
            return None;
        }
        let digits = digits.to_ascii_uppercase();
        match digits.len() {
            3 => Some(digits.chars().fold(String::from("#"), |mut hex, c| {
                hex.extend([c, c]);
                hex
            })),
            6 => Some(format!("#{digits}")),
            _ => None,
        }
    }

    pub fn normalize(value: &str, index: i32) -> String {
        Self::try_normalize(value).unwrap_or_else(|| Self::for_index(index).into())
    }

    /// `0xRRGGBB` of a stored color; unusable values read as the default.
    pub fn color(value: &str) -> u32 {
        let hex = Self::normalize(value, 0);
        u32::from_str_radix(&hex[1..], 16).unwrap_or(0x5865F2)
    }

    /// Text color to draw on a group's color.
    pub fn contrast_color(value: &str) -> u32 {
        let [r, g, b] = channels(Self::color(value)).map(f64::from);
        if 0.299 * r + 0.587 * g + 0.114 * b > 150.0 {
            0x1E1F22
        } else {
            0xFFFFFF
        }
    }
}
