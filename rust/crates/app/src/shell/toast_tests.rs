use super::*;
use crate::shell::alerts::format_alert;
use aaacord_state::Settings;
use gpui::size;

const CORNERS: [Corner; 4] = [
    Corner::BottomRight,
    Corner::BottomLeft,
    Corner::TopRight,
    Corner::TopLeft,
];

fn rect(x: f32, y: f32, width: f32, height: f32) -> Bounds<Pixels> {
    Bounds::new(point(px(x), px(y)), size(px(width), px(height)))
}

fn card() -> Size<Pixels> {
    size(px(325.), px(74.))
}

#[test]
fn each_corner_keeps_the_margin() {
    let area = rect(0., 0., 1920., 1040.);
    let expected = [
        rect(1581., 952., 325., 74.),
        rect(14., 952., 325., 74.),
        rect(1581., 14., 325., 74.),
        rect(14., 14., 325., 74.),
    ];
    for (corner, expected) in CORNERS.into_iter().zip(expected) {
        assert_eq!(
            device_bounds(area, 1., card(), corner),
            expected,
            "{corner:?}"
        );
    }
}

/// The work area is the monitor less the taskbar, whichever edge that is on, and a monitor
/// left of or above the primary one starts below zero.
#[test]
fn scaling_taskbar_edges_and_monitor_origins_are_followed() {
    let areas = [
        // Taskbar below, right of the primary.
        rect(1920., 0., 2560., 1392.),
        // Above.
        rect(0., 48., 1920., 1032.),
        // Left.
        rect(62., 0., 1858., 1080.),
        // Right, on a monitor left of and above the primary.
        rect(-2560., -1440., 2498., 1440.),
    ];
    for scale in [1., 1.25, 1.5, 2.] {
        let device = |side: f32| px((side * scale).round());
        let (width, height, margin) = (device(325.), device(74.), device(14.));
        for area in areas {
            for corner in CORNERS {
                let at = device_bounds(area, scale, card(), corner);
                let context = format!("{corner:?} at {scale} in {area:?}: {at:?}");
                assert_eq!(at.size, size(width, height), "{context}");
                let left = at.left() - area.left();
                let right = area.right() - at.right();
                let top = at.top() - area.top();
                let bottom = area.bottom() - at.bottom();
                let (beside, above) = match corner {
                    Corner::BottomRight => (right, bottom),
                    Corner::BottomLeft => (left, bottom),
                    Corner::TopRight => (right, top),
                    Corner::TopLeft => (left, top),
                };
                assert_eq!((beside, above), (margin, margin), "{context}");
            }
        }
    }
    // 150%: a card of 487.5 by 111 screen pixels, 21 from the corner.
    assert_eq!(
        device_bounds(areas[3], 1.5, card(), Corner::BottomRight),
        rect(-571., -132., 488., 111.)
    );
}

/// Windows creates the window from the logical rectangle, scaled back up by GPUI's own
/// rounding; it must land on the pixels it is then moved to.
#[test]
fn the_logical_rectangle_scales_back_to_the_same_pixels() {
    let areas = [
        rect(0., 0., 1920., 1032.),
        rect(3840., 0., 7680., 4272.),
        rect(-5120., -2880., 5120., 2832.),
    ];
    for scale in [1., 1.25, 1.5, 1.75, 2., 2.25, 2.5, 3., 3.5, 4., 5.] {
        for area in areas {
            for corner in CORNERS {
                let exact = device_bounds(area, scale, card(), corner);
                let logical = exact.map(|side| side / scale);
                let made = logical
                    .to_device_pixels(scale)
                    .map(|side| px(side.0 as f32));
                assert_eq!(made, exact, "{corner:?} at {scale} in {area:?}");
            }
        }
    }
}

#[test]
fn a_card_larger_than_the_area_starts_at_its_corner() {
    let area = rect(100., 50., 200., 60.);
    for corner in CORNERS {
        let at = corner_origin(area, card(), px(14.), corner);
        assert!(
            at.x >= area.left() && at.y >= area.top(),
            "{corner:?}: {at:?}"
        );
    }
}

#[test]
fn the_window_is_a_bare_popup_that_takes_no_focus() {
    let bounds = rect(10., 20., 325., 74.);
    let options = window_options(bounds, None, None);
    assert_eq!(options.kind, WindowKind::PopUp);
    assert!(!options.focus && options.show && options.titlebar.is_none());
    assert!(!options.is_movable && !options.is_resizable && !options.is_minimizable);
    assert!(options.window_min_size.is_none());
    assert_eq!(options.window_bounds, Some(WindowBounds::Windowed(bounds)));
}

#[cfg(target_os = "linux")]
#[test]
fn on_wayland_the_window_is_anchored_to_the_corner() {
    use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer};
    let anchors = [
        Anchor::BOTTOM | Anchor::RIGHT,
        Anchor::BOTTOM | Anchor::LEFT,
        Anchor::TOP | Anchor::RIGHT,
        Anchor::TOP | Anchor::LEFT,
    ];
    for (corner, anchor) in CORNERS.into_iter().zip(anchors) {
        let options = window_options(rect(0., 0., 325., 74.), None, Some(corner));
        assert!(!options.focus && options.titlebar.is_none());
        let WindowKind::LayerShell(layer) = options.kind else {
            panic!("not a layer surface: {:?}", options.kind);
        };
        assert_eq!(layer.anchor, anchor);
        assert_eq!(layer.layer, Layer::Overlay);
        assert_eq!(layer.keyboard_interactivity, KeyboardInteractivity::None);
        // No zone of its own, so panels keep theirs.
        assert_eq!(layer.exclusive_zone, None);
        assert_eq!(layer.margin, Some((px(14.), px(14.), px(14.), px(14.))));
    }
}

#[test]
fn a_popup_that_fails_leaves_only_what_the_system_has_not_shown() {
    let note = |text: &str, notified| Note {
        payload: format_alert(&Settings::default(), "Studio", None, "Mika", text, false),
        corner: Corner::default(),
        notified,
    };
    let left: Vec<AlertPayload> = unsent(vec![note("a", true), note("b", false)]).collect();
    assert_eq!(left.len(), 1);
    assert!(unsent(vec![note("a", true)]).next().is_none());
}
