//! Brushes, fonts and sizes shared by every view, alongside
//! `ConfigureView`. The palette values themselves live in `aaacord_state::palette`.

mod background;

use std::sync::Arc;

pub use aaacord_state::palette::Palette;
use aaacord_state::{Settings, palette};
pub(crate) use background::Sample;
use background::Scheme;
use gpui::{App, Global, Hsla, Pixels, Rgba, SharedString, Window, font, px, rgb};

/// The name stored in settings and accepted by `--palette`.
pub fn palette_name(value: Palette) -> &'static str {
    match value {
        Palette::Relay => "Relay",
        Palette::Catppuccin => "Catppuccin",
        Palette::TokyoNight => "TokyoNight",
        Palette::Nord => "Nord",
        Palette::RosePine => "RosePine",
        Palette::Solarized => "Solarized",
        Palette::Gruvbox => "Gruvbox",
    }
}

pub fn palette_from_name(name: &str) -> Option<Palette> {
    let wanted: String = name.chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    Palette::ALL
        .iter()
        .copied()
        .find(|p| palette_name(*p).eq_ignore_ascii_case(&wanted))
}

/// The named color brushes shared across views.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Colors {
    pub panel: Hsla,
    pub bar: Hsla,
    pub base: Hsla,
    pub line: Hsla,
    pub hover: Hsla,
    pub ink: Hsla,
    pub faint: Hsla,
    pub accent: Hsla,
    pub selection: Hsla,
    pub good: Hsla,
    pub danger: Hsla,
    pub idle: Hsla,
    pub accent_hover: Hsla,
    pub accent_pressed: Hsla,
    pub danger_hover: Hsla,
    pub danger_pressed: Hsla,
}

/// Chat author colors, chosen by `Artwork.Index`.
const DARK_NAMES: [u32; 7] = [
    0x9CCBFF, 0xFFB394, 0xC9B3FF, 0x7AD7BC, 0xF6CD82, 0x9DAFFF, 0xF6A8CA,
];
const LIGHT_NAMES: [u32; 7] = [
    0x265A9F, 0x9D421E, 0x723B9E, 0x137460, 0x865913, 0x3849A2, 0x9E3864,
];

/// A `0xRRGGBB` value as a GPUI color.
pub fn color(value: u32) -> Hsla {
    rgb(value).into()
}

fn packed(value: Hsla) -> u32 {
    let c: Rgba = value.into();
    let channel = |v: f32| (v * 255.).round().clamp(0., 255.) as u8;
    palette::rgb(channel(c.r), channel(c.g), channel(c.b))
}

impl Colors {
    pub fn new(value: Palette, light: bool) -> Self {
        let t = palette::theme(value, light);
        Self {
            panel: color(t.panel),
            bar: color(t.bar),
            base: color(t.base),
            line: color(t.line),
            hover: color(t.hover),
            ink: color(t.ink),
            faint: color(t.faint),
            accent: color(t.accent),
            selection: color(t.selection),
            good: color(t.good),
            danger: color(t.danger),
            idle: color(t.idle),
            accent_hover: color(t.accent_hover),
            accent_pressed: color(t.accent_pressed),
            danger_hover: color(t.danger_hover),
            danger_pressed: color(t.danger_pressed),
        }
    }
}

/// `amount` of the way from `from` to `to`, in sRGB.
pub(crate) fn mix(from: Hsla, to: Hsla, amount: f64) -> Hsla {
    color(palette::blend(packed(from), packed(to), amount))
}

pub fn contrast(a: Hsla, b: Hsla) -> f32 {
    palette::contrast(packed(a), packed(b)) as f32
}

/// High-contrast foreground text color for solid `c.accent` surfaces (badges, filled pills).
pub fn on_accent(c: Colors) -> Hsla {
    let best_theme = [c.base, c.bar, c.ink]
        .into_iter()
        .max_by(|&a, &b| contrast(a, c.accent).total_cmp(&contrast(b, c.accent)))
        .unwrap_or(c.base);
    if contrast(best_theme, c.accent) >= 4.5 {
        best_theme
    } else if contrast(color(0xFFFFFF), c.accent) >= contrast(color(0), c.accent) {
        color(0xFFFFFF)
    } else {
        color(0)
    }
}

/// Walks `color` toward `ink` until it reads against `background`, as `App.Readable` does.
pub fn readable(value: Hsla, background: Hsla, ink: Hsla) -> Hsla {
    color(palette::readable(
        packed(value),
        packed(background),
        packed(ink),
        4.5,
    ))
}

#[derive(Clone, Debug, PartialEq)]
pub struct Fonts {
    pub ui: SharedString,
    pub chat: SharedString,
    pub code: SharedString,
    pub sidebar: SharedString,
    pub symbols: SharedString,
}

#[cfg(target_os = "linux")]
impl Default for Fonts {
    fn default() -> Self {
        Self {
            ui: "sans-serif".into(),
            chat: "sans-serif".into(),
            sidebar: "sans-serif".into(),
            code: "monospace".into(),
            symbols: "sans-serif".into(),
        }
    }
}

#[cfg(not(target_os = "linux"))]
impl Default for Fonts {
    fn default() -> Self {
        // Segoe Fluent Icons ships with Windows 11; Windows 10 has MDL2 with the same code points.
        // A file probe is far cheaper than enumerating every installed font.
        let fluent = std::env::var_os("WINDIR")
            .map(|dir| std::path::Path::new(&dir).join("Fonts/SegoeIcons.ttf"))
            .is_some_and(|path| path.exists());
        Self {
            ui: "Segoe UI".into(),
            chat: "Segoe UI".into(),
            code: "Consolas".into(),
            sidebar: "Segoe UI".into(),
            symbols: if fluent {
                "Segoe Fluent Icons"
            } else {
                "Segoe MDL2 Assets"
            }
            .into(),
        }
    }
}

/// Sizes in logical pixels. Defaults match the 0.10.0 settings defaults.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Metrics {
    pub chat_text: Pixels,
    pub ui_text: Pixels,
    pub sidebar_text: Pixels,
    pub sidebar_row: Pixels,
    pub avatar: Pixels,
    pub round_avatars: bool,
    pub tab_width: Pixels,
    /// Vertical padding above a message: compact mode uses 3, otherwise 8, plus half of the
    /// extra spacing so a row is as tall as in 0.10.0.
    pub message_pad: Pixels,
    pub image_width: Pixels,
    pub emoji_jumbo: Pixels,
}

impl Default for Metrics {
    fn default() -> Self {
        Self {
            chat_text: px(13.),
            ui_text: px(13.),
            sidebar_text: px(12.5),
            sidebar_row: px(24.),
            avatar: px(29.),
            round_avatars: false,
            tab_width: px(163.),
            message_pad: px(3.),
            image_width: px(320.),
            emoji_jumbo: px(26.),
        }
    }
}

/// `SidebarRowHeight`: the chosen height, grown when the text would not fit.
pub fn sidebar_row_height(chosen: i32, text: f64, line_spacing: f64) -> f32 {
    let fitted = (text * line_spacing.max(1.45)).ceil() as i32 + 3;
    chosen.max(fitted) as f32
}

impl Metrics {
    fn from_settings(settings: &Settings, line_spacing: f64) -> Self {
        let pad = if settings.compact { 3. } else { 8. };
        Self {
            chat_text: px(settings.size as f32),
            ui_text: px(13.),
            sidebar_text: px(settings.sidebar_size as f32),
            sidebar_row: px(sidebar_row_height(
                settings.sidebar_height,
                settings.sidebar_size,
                line_spacing,
            )),
            avatar: px(settings.avatar_size as f32),
            round_avatars: settings.round_avatars,
            tab_width: px(settings.tab_width as f32),
            message_pad: px(pad + settings.extra_spacing as f32 / 2.),
            image_width: px(settings.image_width as f32),
            emoji_jumbo: px(settings.emoji_size as f32),
        }
    }

    /// Segoe UI line spacing is 1.33 em, rounded to whole pixels.
    pub fn line_height(&self, size: Pixels) -> Pixels {
        px((size.as_f32() * 1.33).round())
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Theme {
    pub palette: Palette,
    pub light: bool,
    pub colors: Colors,
    pub fonts: Fonts,
    pub metrics: Metrics,
    /// Color author names, as the Messages setting asks.
    pub name_colors: bool,
    /// Window opacity in `0.20..=1.0`; `1.0` is fully opaque.
    pub(crate) window_opacity: f32,
    /// Kept in sync with `window_opacity < 1.0` for callers still reading it.
    pub(crate) transparent_backgrounds: bool,
    // No image in this global: other windows and cached rows can only hold colors.
    background: Option<Arc<Scheme>>,
}

impl Global for Theme {}

impl Theme {
    pub fn new(palette: Palette, light: bool) -> Self {
        Self {
            palette,
            light,
            colors: Colors::new(palette, light),
            fonts: Fonts::default(),
            metrics: Metrics::default(),
            name_colors: true,
            window_opacity: 1.,
            transparent_backgrounds: false,
            background: None,
        }
    }

    pub(crate) fn window_transparent(&self) -> bool {
        self.window_opacity < 1.
    }

    /// The author color for `Artwork::index`.
    pub fn name_color(&self, index: usize) -> Hsla {
        if !self.name_colors {
            return self.colors.ink;
        }
        if let Some(bg) = &self.background {
            return bg.names[index % bg.names.len()];
        }
        let names = if self.light { LIGHT_NAMES } else { DARK_NAMES };
        color(names[index % names.len()])
    }

    pub(crate) fn role_color(&self, value: Hsla) -> Hsla {
        match &self.background {
            Some(bg) => bg.readable(value),
            None => readable(value, self.colors.panel, self.colors.ink),
        }
    }

    /// Use the exact chosen accent for fills, and its contrast-corrected
    /// counterpart (colors.accent) for links and text.
    pub(crate) fn accent_colors(&self) -> Colors {
        match &self.background {
            Some(bg) => Colors {
                accent: bg.fill,
                ..self.colors
            },
            None => self.colors,
        }
    }

    pub(crate) fn on_fill(&self) -> Hsla {
        self.background
            .as_ref()
            .map_or(self.colors.base, |bg| bg.on_fill)
    }

    pub(crate) fn matched(&self) -> bool {
        self.background.is_some()
    }

    /// Strong accent color for slider fills, accented names and links. With a
    /// matched picture it stays saturated instead of the near-black `colors.accent`.
    pub(crate) fn vivid_accent(&self) -> Hsla {
        self.background
            .as_ref()
            .map_or(self.colors.accent, |bg| bg.vivid)
    }

    /// Brushes of the settings windows, which are opaque. A matched scheme darkens its
    /// ink for the see-through main window; here it softens back toward the palette's.
    pub(crate) fn settings_colors(&self) -> Colors {
        let c = self.colors;
        if !self.matched() {
            return c;
        }
        Colors {
            ink: mix(c.ink, c.faint, 0.5),
            accent: self.vivid_accent(),
            ..c
        }
    }

    /// The outline of an unchecked box or switch.
    pub(crate) fn box_edge(&self) -> Hsla {
        if self.matched() {
            mix(self.colors.faint, self.colors.base, 0.3)
        } else {
            self.colors.faint
        }
    }

    /// A whisper of the accent behind `surface`, for favorite servers.
    pub(crate) fn accent_tint(&self, surface: Hsla) -> Hsla {
        mix(
            surface,
            self.vivid_accent(),
            if self.light { 0.09 } else { 0.11 },
        )
    }

    pub(crate) fn has_wallpaper(&self) -> bool {
        self.background.as_ref().is_some_and(|b| b.opacity > 0.)
    }

    pub(crate) fn translucent(&self) -> bool {
        self.window_transparent() || self.has_wallpaper()
    }

    // The window's own opacity dims the pane over the desktop. The wallpaper sits
    // behind the pane, so its alpha is relative to what the pane leaves clear.
    fn pane_opacity(&self) -> f32 {
        self.window_opacity * (1. - self.background.as_ref().map_or(0., |bg| bg.opacity))
    }

    pub(crate) fn wallpaper_alpha(&self) -> f32 {
        if self.window_transparent() {
            let desktop_opacity = 1. - self.window_opacity;
            let clear = 1. - self.pane_opacity();
            if clear <= f32::EPSILON {
                0.
            } else {
                (1. - desktop_opacity / clear).clamp(0., 1.)
            }
        } else {
            1.
        }
    }

    /// Main-window leaf brushes only. Containers around these panes must be
    /// clear so no pixel is dimmed twice. Menus and fields use colors directly.
    pub(crate) fn surface(&self, brush: Hsla) -> Hsla {
        brush.opacity(self.pane_opacity())
    }

    /// Forums and the tools dock traditionally cover the wallpaper.
    pub(crate) fn dock_panel(&self) -> Hsla {
        if self.window_transparent() {
            self.surface(self.colors.panel)
        } else {
            self.colors.panel
        }
    }

    pub(crate) fn backing(&self, brush: Hsla) -> Hsla {
        if self.translucent() {
            Hsla::transparent_black()
        } else {
            brush
        }
    }

    pub(crate) fn sample(&self, path: &str) -> Option<Sample> {
        self.background
            .as_ref()
            .filter(|bg| bg.options.path == path)
            .map(|bg| bg.sample)
    }

    fn match_picture(&mut self, options: &aaacord_state::settings::Background, sample: Sample) {
        let (colors, bg) = Scheme::derive(options, sample, self.palette, self.light);
        self.colors = colors;
        self.background = Some(Arc::new(bg));
    }
}

/// Derive swatches for a preferences draft, without changing any window.
pub(crate) fn preview(settings: &Settings, sample: Option<Sample>) -> Colors {
    match sample {
        Some(sample) => {
            let (c, bg) = Scheme::derive(
                &settings.background,
                sample,
                settings.palette,
                settings.light,
            );
            Colors {
                accent: bg.fill,
                ..c
            }
        }
        None => Colors::new(settings.palette, settings.light),
    }
}

/// The current theme. `install` must have run.
pub fn theme(cx: &App) -> &Theme {
    cx.global::<Theme>()
}

/// Sets the theme global and mirrors it into `gpui-component`, so its inputs never show a
/// default white field. Call once after `gpui_component::init`.
pub fn install(cx: &mut App, palette: Palette, light: bool) {
    cx.set_global(Theme::new(palette, light));
    apply_component_theme(cx);
}

fn replace(cx: &mut App, next: Theme) -> bool {
    if cx.try_global::<Theme>() == Some(&next) {
        return false;
    }
    cx.set_global(next);
    apply_component_theme(cx);
    cx.refresh_windows();
    true
}

/// Line spacing of a sidebar font in em. Only asked for fonts other than the default:
/// resolving a family that is not installed costs DirectWrite tens of milliseconds.
fn line_spacing(cx: &App, family: &SharedString) -> f64 {
    if family.as_ref() == "Segoe UI" {
        return 1.33;
    }
    let text = cx.text_system();
    let id = text.resolve_font(&font(family.clone()));
    let size = px(100.);
    f64::from((text.ascent(id, size) + text.descent(id, size).abs()).as_f32()) / 100.
}

/// Applies every appearance setting. Does nothing when nothing changed, otherwise every
/// window repaints.
pub fn apply(cx: &mut App, settings: &Settings) -> bool {
    let sample = cx
        .try_global::<Theme>()
        .and_then(|t| t.sample(&settings.background.path));
    apply_picture(cx, settings, sample)
}

pub(crate) fn apply_picture(cx: &mut App, settings: &Settings, sample: Option<Sample>) -> bool {
    let mut fonts = cx
        .try_global::<Theme>()
        .map_or_else(Fonts::default, |theme| theme.fonts.clone());
    fonts.chat = settings.chat_font.clone().into();
    fonts.code = settings.code_font.clone().into();
    fonts.sidebar = settings.sidebar_font.clone().into();
    #[cfg(target_os = "linux")]
    {
        if fonts.chat == "Segoe UI" {
            fonts.chat = fonts.ui.clone();
        }
        if fonts.sidebar == "Segoe UI" {
            fonts.sidebar = fonts.ui.clone();
        }
        if fonts.code == "Consolas" {
            fonts.code = "monospace".into();
        }
    }
    let spacing = line_spacing(cx, &fonts.sidebar);
    let window_opacity = settings.effective_window_opacity() as f32 / 100.;
    let mut next = Theme {
        palette: settings.palette,
        light: settings.light,
        colors: Colors::new(settings.palette, settings.light),
        fonts,
        metrics: Metrics::from_settings(settings, spacing),
        name_colors: settings.name_colors,
        window_opacity,
        transparent_backgrounds: window_opacity < 1.,
        background: None,
    };
    if settings.background.enabled
        && let Some(sample) = sample
    {
        if let Some(old) = cx.try_global::<Theme>()
            && old.palette == next.palette
            && old.light == next.light
            && let Some(bg) = &old.background
            && bg.options == settings.background
            && bg.sample == sample
        {
            next.colors = old.colors;
            next.background = Some(bg.clone());
        } else {
            next.match_picture(&settings.background, sample);
        }
    }
    replace(cx, next)
}

/// Live palette switch for the widget gallery, which has no settings.
pub fn set(cx: &mut App, palette: Palette, light: bool) {
    let mut next = cx
        .try_global::<Theme>()
        .cloned()
        .unwrap_or_else(|| Theme::new(palette, light));
    next.palette = palette;
    next.light = light;
    next.colors = Colors::new(palette, light);
    if let Some(bg) = next.background.take() {
        next.match_picture(&bg.options, bg.sample);
    }
    replace(cx, next);
}

/// Toggles light and dark for the current palette.
pub fn toggle_light(_window: &mut Window, cx: &mut App) {
    let (palette, light) = (theme(cx).palette, theme(cx).light);
    set(cx, palette, !light);
}

fn apply_component_theme(cx: &mut App) {
    use gpui_component::{Theme as Component, ThemeMode};
    let theme = theme(cx).clone();
    let c = theme.colors;
    let mode = if theme.light {
        ThemeMode::Light
    } else {
        ThemeMode::Dark
    };
    Component::change(mode, None, cx);
    let target = Component::global_mut(cx);
    target.font_family = theme.fonts.ui.clone();
    target.font_size = theme.metrics.ui_text;
    target.radius = px(2.);
    target.radius_lg = px(2.);
    target.shadow = false;
    target.focus_ring = false;
    let colors = &mut target.colors;
    colors.background = c.base;
    colors.foreground = c.ink;
    colors.muted = c.hover;
    colors.muted_foreground = c.faint;
    colors.border = c.line;
    colors.input = c.line;
    colors.ring = c.accent;
    colors.caret = c.ink;
    colors.selection = if theme.matched() {
        c.selection
    } else {
        c.accent.opacity(0.4)
    };
    colors.accent = c.hover;
    colors.accent_foreground = c.ink;
    colors.popover = c.bar;
    colors.popover_foreground = c.ink;
    colors.primary = theme.accent_colors().accent;
    colors.primary_foreground = theme.on_fill();
    colors.secondary = c.base;
    colors.secondary_foreground = c.ink;
    colors.danger = c.danger;
    colors.success = c.good;
    colors.scrollbar = Hsla::transparent_black();
    colors.scrollbar_thumb = c.faint.opacity(0.6);
    colors.scrollbar_thumb_hover = c.faint;
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    #[test]
    fn brushes_come_from_the_shared_palette() {
        for value in Palette::ALL.iter().copied() {
            for light in [false, true] {
                let brushes = Colors::new(value, light);
                let shared = palette::theme(value, light);
                assert_eq!(packed(brushes.selection), shared.selection);
                assert_eq!(packed(brushes.accent_hover), shared.accent_hover);
                assert!(contrast(brushes.ink, brushes.panel) >= 4.5, "{value:?}");
                assert!(
                    contrast(on_accent(brushes), brushes.accent) >= 4.5,
                    "on_accent contrast too low for {value:?} (light={light})"
                );
            }
        }
    }

    #[test]
    fn palette_names_round_trip() {
        for value in Palette::ALL.iter().copied() {
            assert_eq!(palette_from_name(palette_name(value)), Some(value));
        }
        assert_eq!(palette_from_name("rose-pine"), Some(Palette::RosePine));
        assert_eq!(palette_from_name("nope"), None);
    }

    #[test]
    fn sidebar_rows_grow_to_fit_their_text() {
        assert_eq!(sidebar_row_height(24, 12.5, 1.33), 24.);
        assert_eq!(sidebar_row_height(20, 18., 1.33), 30.);
        assert_eq!(sidebar_row_height(36, 10., 2.), 36.);
    }

    #[gpui::test]
    fn settings_drive_the_theme_and_repeats_change_nothing(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            install(cx, Palette::Relay, false);
            let mut settings = Settings {
                light: true,
                palette: Palette::Nord,
                compact: false,
                extra_spacing: 6,
                size: 16,
                name_colors: false,
                ..Settings::default()
            };
            settings.normalize();
            assert!(apply(cx, &settings));
            assert!(!apply(cx, &settings));
            let current = theme(cx);
            assert_eq!(current.colors, Colors::new(Palette::Nord, true));
            assert_eq!(current.metrics.message_pad, px(11.));
            assert_eq!(current.metrics.chat_text, px(16.));
            assert_eq!(current.name_color(3), current.colors.ink);
        });
    }

    #[test]
    fn window_opacity_composes_pane_and_wallpaper() {
        use aaacord_state::settings::Background;

        let sample = Sample::extract(&image::RgbaImage::from_pixel(
            4,
            4,
            image::Rgba([96, 128, 160, 255]),
        ));
        let wallpaper = Background {
            enabled: true,
            path: "wall.png".into(),
            opacity: 60,
            ..Background::default()
        };
        for with_wallpaper in [false, true] {
            for percent in [100, 82, 50, 20] {
                let mut theme = Theme::new(Palette::Relay, false);
                if with_wallpaper {
                    theme.match_picture(&wallpaper, sample);
                }
                theme.window_opacity = percent as f32 / 100.;
                theme.transparent_backgrounds = theme.window_opacity < 1.;
                assert_eq!(theme.window_transparent(), percent < 100);
                let wallpaper_opacity = theme
                    .background
                    .as_ref()
                    .map_or(0., |background| background.opacity);
                let expected_pane = percent as f32 / 100. * (1. - wallpaper_opacity);
                let pane = theme.pane_opacity();
                assert!(pane.is_finite());
                assert!((pane - expected_pane).abs() < 1e-6);
                let alpha = theme.wallpaper_alpha();
                assert!(alpha.is_finite() && (0. ..=1.).contains(&alpha));
                if percent == 100 {
                    assert_eq!(alpha, 1.);
                } else {
                    let expected_desktop = 1. - percent as f32 / 100.;
                    let desktop = (1. - pane) * (1. - alpha);
                    assert!(
                        (desktop - expected_desktop).abs() < 1e-5,
                        "{percent}% wallpaper={with_wallpaper}: {desktop} != {expected_desktop}"
                    );
                }
            }
        }
    }
}
