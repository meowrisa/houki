//! Cases from `ThemeChecks` and the palette part of `PreferenceChecks`.

use aaacord_state::palette::{Palette, base_colors, blend, contrast, readable, theme};

#[test]
fn every_variant_has_distinct_colors() {
    let mut panels = std::collections::HashSet::new();
    for &palette in Palette::ALL {
        for light in [false, true] {
            let t = theme(palette, light);
            let base = base_colors(palette, light);
            assert_eq!((t.panel, t.accent), (base[0], base[7]));
            panels.insert((t.panel, t.accent));
        }
    }
    assert_eq!((Palette::ALL.len(), panels.len()), (7, 14));
}

#[test]
fn derived_colors() {
    let relay = theme(Palette::Relay, false);
    assert_eq!(
        (relay.selection, relay.good, relay.danger, relay.idle),
        (0x414966, 0x74D6B0, 0xFF9E9E, 0xE2B24C)
    );
    assert_eq!(theme(Palette::Relay, true).selection, 0xCCD8F7);
    // (accent + 3 * panel) / 4 per channel.
    assert_eq!(theme(Palette::Catppuccin, false).selection, 0x49_40_60);
    assert_eq!(blend(0x000000, 0xFFFFFF, 0.5), 0x808080);
    assert_eq!(
        blend(0x000000, 0x050505, 0.5),
        0x020202,
        "halves round to even"
    );
}

#[test]
fn contrast_in_the_default_palette() {
    for light in [false, true] {
        let t = theme(Palette::Relay, light);
        assert!(contrast(t.idle, t.panel) >= 4.5);
        for color in [
            t.accent,
            t.accent_hover,
            t.accent_pressed,
            t.danger,
            t.danger_hover,
            t.danger_pressed,
        ] {
            assert!(contrast(color, t.base) >= 4.5, "{color:06X} light={light}");
        }
        for color in [0x101010, 0xF4F4F4] {
            assert!(contrast(readable(color, t.panel, t.ink, 4.5), t.panel) >= 4.5);
        }
    }
    assert!((contrast(0x000000, 0xFFFFFF) - 21.0).abs() < 1e-9);
}
