//! Pictures the app draws itself: the brand icon, the demo's pixel-art portraits and
//! sunset used by the offline demo workspace.

use gpui::{App, Global, Image, ImageFormat, RenderImage};
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
struct Cache {
    portraits: HashMap<(usize, u32), Arc<RenderImage>>,
    icons: HashMap<u32, Arc<RenderImage>>,
    sunset: Option<Arc<RenderImage>>,
}

impl Global for Cache {}

/// Which of the seven portraits and name colors belongs to `name`.
pub fn index(name: &str) -> usize {
    match name {
        "Rowan" => 3,
        "Tess" => 6,
        "nico" => 1,
        "Mika" => 2,
        "demo" => 0,
        _ => {
            let hash = name.encode_utf16().fold(0u32, |hash, unit| {
                hash.wrapping_mul(31).wrapping_add(unit.into())
            });
            (hash % 7) as usize
        }
    }
}

fn portrait_svg(n: usize, pixels: u32) -> String {
    const SKY: [u32; 7] = [
        0x579acb, 0xec916b, 0x8876ce, 0x65beb2, 0xe9ad5d, 0xa199e7, 0xd47898,
    ];
    const INK: u32 = 0x292440;
    let even = n.is_multiple_of(2);
    let eye = if even { INK } else { 0xffd579 };
    let fur = if even { 0xffebcc } else { 0x484365 };
    let sky = SKY[n % 7];
    let mut svg = format!(
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="{pixels}" height="{pixels}" viewBox="0 0 32 32">
<rect width="32" height="32" fill="#{sky:06x}"/>
<path d="M5,16 L6,7 Q6,5 8,6 L13,10 Q16,9 19,10 L24,6 Q26,5 26,7 L27,16 C31,29 1,29 5,16 Z" fill="#{fur:06x}" stroke="#{INK:06x}" stroke-width="1.4" stroke-linejoin="round"/>
<ellipse cx="11" cy="17" rx="1.35" ry="2.15" fill="#{eye:06x}"/>
<ellipse cx="21" cy="17" rx="1.35" ry="2.15" fill="#{eye:06x}"/>
<path d="M14,19 Q16,18 18,19 Q16,23 14,19" fill="#e28283"/>"##
    );
    if n % 3 == 1 {
        svg.push_str(&format!(
            r##"<path d="M11,10 L10,4 14,6 16,2 18,6 22,4 21,10 Z" fill="#ffd579" stroke="#{INK:06x}" stroke-width="1"/>"##
        ));
    }
    if n % 3 == 2 {
        svg.push_str(&format!(
            r##"<path d="M16,10 Q9,8 11,4 Q16,4 16,9 Q16,2 22,3 Q22,8 16,10" fill="#bbe987" stroke="#{INK:06x}" stroke-width="0.8"/>"##
        ));
    }
    svg.push_str("</svg>");
    svg
}

/// The demo portrait for `name`, rasterised at exactly `pixels` device pixels.
pub fn portrait(cx: &mut App, name: &str, pixels: u32) -> Option<Arc<RenderImage>> {
    let key = (index(name), pixels.clamp(8, 512));
    if let Some(found) = cx.default_global::<Cache>().portraits.get(&key) {
        return Some(found.clone());
    }
    let svg = portrait_svg(key.0, key.1).into_bytes();
    let renderer = cx.svg_renderer();
    let image = Image::from_bytes(ImageFormat::Svg, svg)
        .to_image_data(renderer)
        .ok()?;
    cx.global_mut::<Cache>()
        .portraits
        .insert(key, image.clone());
    Some(image)
}

/// The app icon scaled to `pixels` device pixels.
pub fn icon(cx: &mut App, pixels: u32) -> Option<Arc<RenderImage>> {
    let pixels = pixels.clamp(8, 512);
    if let Some(found) = cx.default_global::<Cache>().icons.get(&pixels) {
        return Some(found.clone());
    }
    let source = image::load_from_memory_with_format(
        include_bytes!("../assets/houki.png"),
        image::ImageFormat::Png,
    )
    .ok()?
    .into_rgba8();
    let image = crate::media::resized(source, (pixels, pixels));
    cx.global_mut::<Cache>().icons.insert(pixels, image.clone());
    Some(image)
}

/// Wraps an RGBA buffer as a GPUI image, which stores BGRA.
pub fn from_rgba(mut buffer: image::RgbaImage) -> Arc<RenderImage> {
    for pixel in buffer.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new(vec![image::Frame::new(buffer)]))
}

/// The demo's 320 x 144 picture.
pub fn sunset(cx: &mut App) -> Arc<RenderImage> {
    if let Some(found) = &cx.default_global::<Cache>().sunset {
        return found.clone();
    }
    let image = from_rgba(draw_sunset());
    cx.global_mut::<Cache>().sunset = Some(image.clone());
    image
}

/// The seeded generator behind `new Random(seed)` in .NET, so the picture is identical.
struct DotNetRandom {
    seed: [i32; 56],
    next: usize,
    nextp: usize,
}

impl DotNetRandom {
    fn new(seed: i32) -> Self {
        let mut array = [0i32; 56];
        let mut mj = 161_803_398 - seed.saturating_abs();
        array[55] = mj;
        let mut mk = 1i32;
        let mut ii = 0usize;
        for _ in 1..55 {
            ii += 21;
            if ii >= 55 {
                ii -= 55;
            }
            array[ii] = mk;
            mk = mj.wrapping_sub(mk);
            if mk < 0 {
                mk = mk.wrapping_add(i32::MAX);
            }
            mj = array[ii];
        }
        for _ in 1..5 {
            for i in 1..56 {
                let mut n = i + 30;
                if n >= 55 {
                    n -= 55;
                }
                array[i] = array[i].wrapping_sub(array[1 + n]);
                if array[i] < 0 {
                    array[i] = array[i].wrapping_add(i32::MAX);
                }
            }
        }
        Self {
            seed: array,
            next: 0,
            nextp: 21,
        }
    }

    fn double(&mut self) -> f64 {
        self.next = if self.next + 1 >= 56 {
            1
        } else {
            self.next + 1
        };
        self.nextp = if self.nextp + 1 >= 56 {
            1
        } else {
            self.nextp + 1
        };
        let mut value = self.seed[self.next].wrapping_sub(self.seed[self.nextp]);
        if value == i32::MAX {
            value -= 1;
        }
        if value < 0 {
            value = value.wrapping_add(i32::MAX);
        }
        self.seed[self.next] = value;
        f64::from(value) * (1.0 / f64::from(i32::MAX))
    }

    fn below(&mut self, max: i32) -> i32 {
        (self.double() * f64::from(max)) as i32
    }

    fn range(&mut self, min: i32, max: i32) -> i32 {
        (self.double() * f64::from(max - min)) as i32 + min
    }
}

const WIDTH: i32 = 320;
const HEIGHT: i32 = 144;

struct Canvas(image::RgbaImage);

impl Canvas {
    fn rect(&mut self, x: i32, y: i32, width: i32, height: i32, color: u32) {
        let [_, r, g, b] = color.to_be_bytes();
        for j in y.max(0)..(y + height).min(HEIGHT) {
            for i in x.max(0)..(x + width).min(WIDTH) {
                self.0
                    .put_pixel(i as u32, j as u32, image::Rgba([r, g, b, 255]));
            }
        }
    }
}

fn draw_sunset() -> image::RgbaImage {
    let (w, h) = (WIDTH, HEIGHT);
    let mut c = Canvas(image::RgbaImage::new(w as u32, h as u32));
    let mut rng = DotNetRandom::new(24);
    let bands = [
        0x3d387a, 0x52408d, 0x714b9d, 0x9255a1, 0xbe659f, 0xdf7799, 0xff8a8b, 0xffaa83, 0xffc586,
        0xffda8f,
    ];
    for (i, color) in bands.into_iter().enumerate() {
        c.rect(0, 10 * i as i32, w, 10, color);
    }
    for _ in 0..90 {
        let (x, y) = (rng.below(w), rng.below(44));
        c.rect(x, y, 1, 1, 0xf7cddf);
    }
    for _ in 0..19 {
        let (x, y) = (rng.below(w), rng.range(15, 74));
        for j in 0..8 {
            let left = x + rng.range(-28, 22);
            let top = y + rng.range(-3, 4);
            let (width, height) = (rng.range(5, 41), rng.range(1, 4));
            c.rect(
                left,
                top,
                width,
                height,
                if j < 6 { 0x9f569c } else { 0xff9b9a },
            );
        }
    }
    for y in -22i32..=22 {
        let r = f64::from(484 - y * y).sqrt() as i32;
        if y < 6 || y % 4 != 0 {
            c.rect(200 - r, 67 + y, 2 * r + 1, 1, 0xffeab2);
        }
    }
    let mountains = [0xae5d91, 0x754984, 0x43396d];
    for layer in 0..3 {
        let mut noise = 0f64;
        for i in 0..w {
            noise = noise * 0.93 + rng.double() * 3. - 1.5;
            let (fi, fl) = (f64::from(i), f64::from(layer));
            let top = (f64::from(67 + layer * 10)
                + 9. * (fi * 0.048 + fl * 3.).sin()
                + noise
                + 4. * (fi * 0.12).cos()
                + 8. * (fi * 0.023 + 3.).sin()) as i32;
            c.rect(i, top, 1, 100 - top, mountains[layer as usize]);
            if layer == 2 && rng.range(0, 7) == 1 {
                c.rect(i, top - 1, 2, 1, 0xffc889);
            }
        }
    }
    c.rect(0, 99, w, 45, 0x574780);
    for i in 0..620 {
        let (x, y) = (rng.below(w), rng.range(99, h));
        let width = rng.range(1, 16);
        let near = (x - 198).abs() < rng.range(5, 41);
        let color = if near {
            0xffb48b
        } else if i % 2 == 0 {
            0xb7699d
        } else {
            0x98649f
        };
        c.rect(x, y, width, 1, color);
    }
    let dark = 0x201e42;
    for i in 0..w {
        let land = (115. + f64::from(i) * 0.28 + 3. * (f64::from(i) * 0.13).sin()) as i32;
        c.rect(i, land, 1, 42, dark);
        if i < 83 && rng.below(4) == 0 {
            let height = rng.range(20, 77);
            for y in 0..height {
                c.rect(i - y / 9, land - height + y, 1 + 2 * (y / 9), 1, dark);
            }
        }
    }
    c.rect(0, 131, w, 13, dark);
    for i in (0..w).step_by(22) {
        c.rect(i, 118, 2, 13, dark);
    }
    c.rect(0, 118, w, 2, dark);
    c.rect(93, 51, 3, 82, dark);
    c.rect(88, 55, 27, 3, dark);
    c.rect(105, 58, 8, 4, 0xffdb86);
    for i in 0..w {
        let y = (45. + 15. * (f64::from(i - 94) * 0.014).sin()) as i32;
        c.rect(i, y, 1, 1, dark);
    }
    c.rect(268, 29, 4, 105, dark);
    c.rect(254, 34, 31, 3, dark);
    c.rect(124, 119, 29, 3, dark);
    c.rect(124, 126, 29, 2, dark);
    c.rect(127, 122, 2, 11, dark);
    c.rect(149, 122, 2, 11, dark);
    c.0
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn random_matches_dotnet_seeded_random() {
        // The first two values of `new Random(0).Next()` in .NET.
        let mut rng = DotNetRandom::new(0);
        assert_eq!(rng.below(i32::MAX), 1_559_595_546);
        assert_eq!(rng.below(i32::MAX), 1_755_192_844);
    }

    #[test]
    fn portrait_indices_match_the_sample_people() {
        for (name, expected) in [
            ("Mika", 2),
            ("Tess", 6),
            ("nico", 1),
            ("Rowan", 3),
            ("demo", 0),
        ] {
            assert_eq!(index(name), expected);
        }
    }

    #[test]
    fn sunset_has_the_drawn_size_and_is_opaque() {
        let picture = draw_sunset();
        assert_eq!(picture.dimensions(), (320, 144));
        assert!(picture.pixels().all(|p| p.0[3] == 255));
    }
}
