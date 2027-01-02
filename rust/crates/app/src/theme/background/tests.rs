use super::*;
use crate::theme::{self, Theme, on_accent};
use aaacord_state::Settings;
use gpui::TestAppContext;
use image::Rgba;

fn pictures() -> Vec<RgbaImage> {
    let mut out = [
        0, 0xffffff, 0x898989, 0xff3200, 0xffff00, 0x00ff28, 0x0019ff, 0xe632da,
    ]
    .map(|v| {
        let [r, g, b] = channels(v);
        RgbaImage::from_pixel(16, 16, Rgba([r, g, b, 255]))
    })
    .to_vec();
    out.push(RgbaImage::from_fn(256, 256, |x, y| {
        if (x + y) % 2 == 0 {
            Rgba([255; 4])
        } else {
            Rgba([0, 0, 0, 255])
        }
    }));
    out.push(RgbaImage::from_fn(108, 82, |x, y| {
        Rgba([
            (x * 17) as u8,
            (y * 23) as u8,
            (x * y) as u8,
            (x + y * 7) as u8,
        ])
    }));
    out.push(RgbaImage::new(8, 8));
    out
}

#[test]
fn samples_are_stable_alpha_weighted_and_sensitive_to_detail() {
    for image in pictures() {
        assert_eq!(Sample::extract(&image), Sample::extract(&image));
    }
    let mut image = RgbaImage::from_pixel(8, 8, Rgba([255, 0, 0, 0]));
    image.put_pixel(4, 2, Rgba([9, 217, 107, 255]));
    let sample = Sample::extract(&image);
    assert_eq!(packed(sample.body), 0x09d96b);
    assert_eq!(packed(sample.accent.unwrap()), 0x09d96b);
    let images = pictures();
    assert!(Sample::extract(&images[8]).detail > 0.9);
    for horizontal in [false, true] {
        let stripes = RgbaImage::from_fn(512, 256, |x, y| {
            let along = if horizontal { y } else { x };
            Rgba([if along % 2 == 0 { 255 } else { 0 }, 0, 0, 255])
        });
        assert!(Sample::extract(&stripes).detail > 0.9);
    }
    assert_eq!(Sample::extract(&images[3]).detail, 0.);
    assert!(Sample::extract(&images[2]).accent.is_none());
}

fn options() -> Background {
    Background {
        enabled: true,
        path: "C:/wall.png".into(),
        ..Background::default()
    }
}

#[test]
fn wallpaper_leaves_room_for_the_desktop() {
    let mut theme = Theme::new(Palette::Relay, false);
    theme.match_picture(&options(), Sample::extract(&pictures()[0]));
    assert!(theme.has_wallpaper());
    assert_eq!(theme.wallpaper_alpha(), 1.);
    theme.window_opacity = 0.82;
    theme.transparent_backgrounds = true;
    let pane = theme.surface(theme.colors.panel);
    let desktop = (1. - pane.a) * (1. - theme.wallpaper_alpha());
    assert!((desktop - 0.18).abs() < 0.001);
}

/// Test the brushes used for drawing, independent of the scheme's limit
/// calculation. A black and a white photo bound every channel of every pixel.
#[test]
fn text_clears_actual_solid_and_composited_surfaces_on_every_palette() {
    for image in pictures() {
        let sample = Sample::extract(&image);
        for &palette in Palette::ALL {
            for light in [false, true] {
                let mut theme = Theme::new(palette, light);
                for (opacity, tint, contrast_level, accent) in [
                    (0, 0, 0, None),
                    (100, 0, 25, Some("#7A7A7A")),
                    (33, 40, 66, None),
                    (80, 85, 0, Some("#000000")),
                    (100, 100, 100, None),
                    (100, 100, 100, Some("#FFFF00")),
                    (100, 100, 100, Some("#0000FF")),
                    (100, 100, 100, Some("#FFFFFF")),
                ] {
                    let b = Background {
                        opacity,
                        tint,
                        contrast: contrast_level,
                        accent: accent.map(String::from),
                        ..options()
                    };
                    theme.match_picture(&b, sample);
                    let c = theme.colors;
                    let fill = theme.accent_colors();
                    let label = on_accent(fill);
                    for brush in [fill.accent, c.accent_hover, c.accent_pressed] {
                        assert!(
                            theme::contrast(label, brush) >= 4.5,
                            "{palette:?} {light} {accent:?}"
                        );
                    }
                    assert_eq!(theme.on_fill(), label);
                    // Settings text and accents, and a favorite server's header.
                    let s = theme.settings_colors();
                    let vivid = theme.vivid_accent();
                    for bg in [s.base, s.panel, s.bar] {
                        for fg in [s.ink, s.accent] {
                            assert!(
                                theme::contrast(fg, bg) >= 4.5,
                                "{palette:?} {light} {accent:?}"
                            );
                        }
                    }
                    let tinted = packed(theme.accent_tint(c.bar));
                    let ratio = theme::contrast(vivid, color(tinted));
                    assert!(
                        ratio >= 4.0,
                        "{palette:?} {light} {accent:?} favorite: {ratio}"
                    );
                    if let Some(hex) = accent {
                        assert_eq!(
                            packed(fill.accent),
                            u32::from_str_radix(&hex[1..], 16).unwrap()
                        );
                    }
                    let mut backgrounds =
                        vec![c.base, c.panel, c.bar, c.hover, c.selection, c.line];
                    for surface in [c.base, c.panel, c.bar] {
                        let brush = theme.surface(surface);
                        assert_eq!(brush.a < 1., opacity > 0);
                        for pixel in [
                            0,
                            0xffffff,
                            0xff0022,
                            0xe5fc09,
                            0x28589b,
                            packed(sample.body),
                        ] {
                            backgrounds.push(color(blend(
                                pixel,
                                packed(surface),
                                f64::from(brush.a),
                            )));
                        }
                    }
                    let mut foregrounds = vec![c.ink, c.accent, c.good, c.danger, c.idle];
                    foregrounds.extend((0..7).map(|n| theme.name_color(n)));
                    foregrounds.extend(
                        [0x727272, 0x181926, 0xe67e22, 0x9b59b6, 0xfffffd, 0x070105]
                            .map(|v| theme.role_color(color(v))),
                    );
                    for bg in backgrounds {
                        assert_eq!(bg.a, 1.);
                        for &fg in &foregrounds {
                            let ratio = theme::contrast(fg, bg);
                            assert!(
                                ratio >= 4.5,
                                "{palette:?} light={light} {opacity}/{tint}/{contrast_level} {accent:?} {:06x} on {:06x}: {ratio}",
                                packed(fg),
                                packed(bg)
                            );
                        }
                        assert!(theme::contrast(c.faint, bg) >= 3.0);
                    }
                }
            }
        }
    }
}

#[test]
fn tint_starts_at_the_palette_and_contrast_increases_separation() {
    let sample = Sample::extract(&pictures()[3]);
    for &palette in Palette::ALL {
        for light in [true, false] {
            let old = Colors::new(palette, light);
            let mut b = Background {
                match_colors: false,
                ..options()
            };
            let (no_match, scheme) = Scheme::derive(&b, sample, palette, light);
            assert_eq!(scheme.fill, old.accent);
            b.match_colors = true;
            b.tint = 0;
            let (zero, _) = Scheme::derive(&b, sample, palette, light);
            assert_eq!(zero, no_match);
            assert_eq!(
                [
                    zero.base,
                    zero.panel,
                    zero.bar,
                    zero.hover,
                    zero.line,
                    zero.selection
                ],
                [
                    old.base,
                    old.panel,
                    old.bar,
                    old.hover,
                    old.line,
                    old.selection
                ]
            );
            b.tint = 100;
            b.contrast = 0;
            let (soft, _) = Scheme::derive(&b, sample, palette, light);
            b.contrast = 100;
            let (strong, _) = Scheme::derive(&b, sample, palette, light);
            assert_ne!(strong.panel, old.panel);
            assert!(
                theme::contrast(strong.panel, strong.hover)
                    > theme::contrast(soft.panel, soft.hover)
            );
            assert!(
                theme::contrast(strong.panel, strong.line) > theme::contrast(soft.panel, soft.line)
            );
            assert!(
                theme::contrast(strong.bar, strong.base) > theme::contrast(soft.bar, soft.base)
            );
        }
    }
}

#[gpui::test]
fn applying_settings_and_toggling_mode_reuses_only_a_matching_sample(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Palette::Relay, false);
        let sample = Sample::extract(&pictures()[4]);
        let mut settings = Settings {
            background: options(),
            ..Default::default()
        };
        assert!(theme::apply_picture(cx, &settings, Some(sample)));
        assert!(!theme::apply(cx, &settings));
        theme::set(cx, Palette::RosePine, true);
        let (light, _) = Scheme::derive(&settings.background, sample, Palette::RosePine, true);
        assert_eq!(theme::theme(cx).colors, light);
        settings.background.path = "C:/other.png".into();
        assert!(theme::apply(cx, &settings));
        assert!(!theme::theme(cx).has_wallpaper());
        settings.background.enabled = false;
        for &palette in Palette::ALL {
            for light in [true, false] {
                settings.palette = palette;
                settings.light = light;
                theme::apply_picture(cx, &settings, Some(sample));
                let current = theme::theme(cx);
                let old = Colors::new(palette, light);
                assert_eq!(current.colors, old);
                assert_eq!(current.accent_colors(), old);
                assert_eq!(current.surface(old.panel), old.panel);
                assert_eq!(current.backing(old.base), old.base);
                assert!(!current.matched());
            }
        }
    });
}
