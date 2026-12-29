//! Color matching is computed once per picture/settings change. Only the main
//! window uses the translucent brushes. Every shared color stays opaque.

use super::{Colors, DARK_NAMES, LIGHT_NAMES, Palette, color, packed};
use aaacord_state::{
    palette::{blend, channels, contrast, luminance, rgb},
    settings::Background,
};
use gpui::{Hsla, hsla};
use image::RgbaImage;

#[cfg(test)]
mod tests;

/// All that the preview or a later palette change needs from the decoder.
#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Sample {
    body: Hsla,
    accent: Option<Hsla>,
    detail: f64,
}

#[derive(Clone, Copy, Default)]
struct Bucket {
    weight: u64,
    rgb: [u64; 3],
}

impl Bucket {
    fn add(&mut self, rgb: [u8; 3], weight: u64) {
        self.weight += weight;
        for (sum, channel) in self.rgb.iter_mut().zip(rgb) {
            *sum += u64::from(channel) * weight;
        }
    }

    fn mean(self) -> u32 {
        let [r, g, b] = self.rgb.map(|x| (x / self.weight.max(1)) as u8);
        rgb(r, g, b)
    }
}

impl Sample {
    pub(crate) fn extract(picture: &RgbaImage) -> Self {
        let mut body = Bucket::default();
        let mut hues = [Bucket::default(); 24];
        // One deterministic sample per stratum. Vary the offset so a repeated
        // pattern or an even-width checkerboard can't alias to a single color.
        let bytes = picture.as_raw();
        let step = (bytes.len() / 4).div_ceil(16_384).max(1);
        let mut edges = 0_u64;
        let width = picture.width() as usize;
        let dx = (width / 96) | 1;
        let dy = (picture.height() as usize / 54) | 1;
        for (i, pixel) in bytes.chunks(step * 4).enumerate() {
            let offset = i.wrapping_mul(2_654_435_761) % (pixel.len() / 4) * 4;
            let [r, g, b, a] = [
                pixel[offset],
                pixel[offset + 1],
                pixel[offset + 2],
                pixel[offset + 3],
            ];
            let weight = u64::from(a);
            body.add([r, g, b], weight);
            // A high density of short, high-contrast edges competes with
            // small type even if the text meets the numerical contrast floor.
            let index = i * step + offset / 4;
            for distance in [dx, dy * width] {
                let next = (index + distance) * 4;
                if let Some(other) = bytes.get(next..next + 4)
                    && r.abs_diff(other[0])
                        .max(g.abs_diff(other[1]))
                        .max(b.abs_diff(other[2]))
                        > 72
                {
                    edges += weight.min(u64::from(other[3]));
                    break;
                }
            }
            let chroma = r.max(g).max(b) - r.min(g).min(b);
            if chroma > 14 {
                let hue = color(rgb(r, g, b)).h;
                let bin = (hue * hues.len() as f32).round() as usize % hues.len();
                hues[bin].add([r, g, b], weight * u64::from(chroma));
            }
        }
        let dominant = hues
            .into_iter()
            .max_by_key(|b| b.weight)
            .filter(|b| b.weight > body.weight);
        let mean = body.mean();
        Self {
            body: color(dominant.map_or(mean, |b| blend(mean, b.mean(), 0.22))),
            accent: dominant.map(|b| color(b.mean())),
            detail: (edges as f64 / body.weight.max(1) as f64 * 2. - 0.1).clamp(0., 1.),
        }
    }
}

/// Foregrounds must work at both ends of the range, including the boundary
/// between a white and a black pixel. D3D11 blends these brushes in sRGB.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct Scheme {
    pub(super) options: Background,
    pub(super) sample: Sample,
    pub(super) opacity: f32,
    pub(super) names: [Hsla; 7],
    pub(super) fill: Hsla,
    pub(super) on_fill: Hsla,
    /// `fill` made readable without going grey, for accented text and marks.
    pub(super) vivid: Hsla,
    worst: u32,
    light: bool,
}

fn ink_endpoint(light: bool) -> u32 {
    if light { 0 } else { 0xffffff }
}

/// Keeps hue and saturation and only moves lightness away from the surface, where
/// `foreground` blends toward black or white and dulls a pale accent.
fn saturated(value: Hsla, worst: u32, light: bool) -> Hsla {
    let mut c = value;
    let step = if light { -0.01 } else { 0.01 };
    while contrast(packed(c), worst) < 4.55 {
        if (light && c.l <= 0.) || (!light && c.l >= 1.) {
            break;
        }
        c.l = (c.l + step).clamp(0., 1.);
    }
    c
}

/// Allow for UNORM rounding in the GPU blend and conversion through HSLA.
fn composite(surface: Hsla, opacity: f64, light: bool) -> u32 {
    // Worst is the same end as the text: white showing through a dark
    // surface, or black showing through a light one.
    let wall = ink_endpoint(light);
    let [r, g, b] = channels(blend(packed(surface), wall, opacity)).map(|v| {
        if light {
            v.saturating_sub(2)
        } else {
            v.saturating_add(2)
        }
    });
    rgb(r, g, b)
}

/// Move only as far as needed, preserving the hue of names and status colors.
fn foreground(value: Hsla, worst: u32, light: bool, ratio: f64) -> Hsla {
    let from = packed(value);
    let end = ink_endpoint(light);
    let limit = luminance(worst);
    let fits = |v| {
        if light {
            limit >= luminance(v) * ratio
        } else {
            luminance(v) >= limit * ratio
        }
    };
    if fits(from) {
        return value;
    }
    let (mut low, mut high) = (0., 1.);
    for _ in 0..9 {
        let mid = (low + high) / 2.;
        if fits(blend(from, end, mid)) {
            high = mid;
        } else {
            low = mid;
        }
    }
    color(blend(from, end, high))
}

impl Scheme {
    pub(super) fn readable(&self, value: Hsla) -> Hsla {
        foreground(value, self.worst, self.light, 4.55)
    }

    pub(crate) fn derive(
        options: &Background,
        sample: Sample,
        palette: Palette,
        light: bool,
    ) -> (Colors, Self) {
        let mut c = Colors::new(palette, light);
        let tint = if options.match_colors {
            options.tint.clamp(0, 100)
        } else {
            0
        };
        let strength = f64::from(tint) / 100.;
        let separation = 0.55 + options.contrast.clamp(0, 100) as f32 * 0.009;
        let mix = |from, to| color(blend(packed(from), packed(to), strength));
        let hue = sample.body.h;
        let sat = (sample.body.s * 0.86).min(0.58);
        let panel = if light { 0.935 } else { 0.129 };
        let paint = |from, shift: f32| {
            let l = panel + shift * separation;
            mix(from, hsla(hue, sat, l.clamp(0.015, 0.995), 1.))
        };
        let seed = sample.accent.unwrap_or(c.accent);
        let accent = hsla(
            seed.h,
            seed.s.clamp(0.51, 0.88),
            if light { 0.36 } else { 0.72 },
            1.,
        );
        let fill = options
            .accent
            .as_deref()
            .and_then(|hex| hex.strip_prefix('#'))
            .filter(|hex| hex.len() == 6)
            .and_then(|hex| u32::from_str_radix(hex, 16).ok())
            .map(color)
            .unwrap_or_else(|| mix(c.accent, accent));
        c.base = paint(c.base, if light { -0.055 } else { -0.032 });
        c.panel = paint(c.panel, 0.);
        c.bar = paint(c.bar, if light { 0.043 } else { 0.047 });
        c.line = paint(c.line, if light { -0.156 } else { -0.071 });
        c.hover = paint(c.hover, if light { -0.092 } else { 0.102 });
        c.selection = mix(
            c.selection,
            hsla(
                fill.h,
                fill.s * 0.69,
                panel + if light { -0.102 } else { 0.132 } * separation,
                1.,
            ),
        );
        // Some fully saturated yellows have high luminance even at low HSL
        // lightness. Preserve enough room for colored text on selected rows.
        for surface in [&mut c.selection, &mut c.hover] {
            *surface = foreground(*surface, ink_endpoint(light), !light, 5.65);
        }
        c.ink = mix(
            c.ink,
            hsla(hue, sat * 0.62, if light { 0.17 } else { 0.94 }, 1.),
        );
        c.faint = mix(
            c.faint,
            hsla(hue, sat * 0.62, if light { 0.36 } else { 0.69 }, 1.),
        );

        // Map the entire 0..100 slider to the safe range, rather than flattening
        // its upper half. Reserve some contrast even for a fully white/black wall.
        let surfaces = [c.base, c.panel, c.bar];
        let (mut low, mut high) = (0., 1.);
        for _ in 0..9 {
            let mid = (low + high) / 2.;
            if surfaces
                .iter()
                .all(|&s| contrast(ink_endpoint(light), composite(s, mid, light)) >= 5.65)
            {
                low = mid;
            } else {
                high = mid;
            }
        }
        let opacity =
            low * (1. - sample.detail * 0.68) * f64::from(options.opacity.clamp(0, 100)) / 100.;
        let nearest = |v| contrast(ink_endpoint(light), v);
        let worst = surfaces
            .into_iter()
            .map(|s| composite(s, opacity, light))
            .chain([c.hover, c.selection, c.line].map(packed))
            .min_by(|&a, &b| nearest(a).total_cmp(&nearest(b)))
            .unwrap_or(packed(c.panel));
        let text = |v| foreground(v, worst, light, 4.55);
        c.ink = foreground(c.ink, worst, light, 5.5);
        c.faint = foreground(c.faint, worst, light, 3.1);
        c.accent = text(fill);
        c.good = text(c.good);
        c.danger = text(c.danger);
        c.idle = text(c.idle);
        // Keep the label readable on hover and press, including middle-grey
        // overrides for which only pure black or white can meet 4.5:1.
        let on = super::on_accent(Colors { accent: fill, ..c });
        let away = if luminance(packed(on)) < luminance(packed(fill)) {
            0xffffff
        } else {
            0
        };
        c.accent_hover = color(blend(packed(fill), away, 0.12));
        c.accent_pressed = color(blend(packed(fill), away, 0.23));
        c.danger_hover = color(blend(packed(c.danger), ink_endpoint(light), 0.14));
        c.danger_pressed = color(blend(packed(c.danger), ink_endpoint(light), 0.28));
        let names = if light { LIGHT_NAMES } else { DARK_NAMES };
        (
            c,
            Self {
                options: options.clone(),
                sample,
                light,
                opacity: opacity as f32,
                names: names.map(|rgb| text(color(rgb))),
                fill,
                on_fill: on,
                vivid: saturated(fill, worst, light),
                worst,
            },
        )
    }
}
