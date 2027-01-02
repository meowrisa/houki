use super::*;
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
    size(px(340.), px(94.))
}

#[test]
fn corner_origin_places_the_card_with_the_margin() {
    let area = rect(0., 0., 1920., 1040.);
    let expected = [
        point(px(1566.), px(932.)),
        point(px(14.), px(932.)),
        point(px(1566.), px(14.)),
        point(px(14.), px(14.)),
    ];
    for (corner, expected) in CORNERS.into_iter().zip(expected) {
        assert_eq!(
            corner_origin(area, card(), px(MARGIN), corner),
            expected,
            "{corner:?}"
        );
    }
}

#[test]
fn each_corner_keeps_the_margin_in_a_normal_client_area() {
    let area = rect(0., 0., 1920., 1040.);
    let expected = [
        rect(1566., 932., 340., 94.),
        rect(14., 932., 340., 94.),
        rect(1566., 14., 340., 94.),
        rect(14., 14., 340., 94.),
    ];
    for (corner, expected) in CORNERS.into_iter().zip(expected) {
        let at = card_bounds(area, card(), corner);
        assert_eq!(at, expected, "{corner:?}");
        assert_eq!(
            at.origin,
            corner_origin(area, card(), px(MARGIN), corner),
            "{corner:?}"
        );
    }
}

#[test]
fn narrow_client_area_clamps_the_card_width() {
    let area = rect(0., 0., 320., 600.);
    let expected = [
        rect(14., 492., 292., 94.),
        rect(14., 492., 292., 94.),
        rect(14., 14., 292., 94.),
        rect(14., 14., 292., 94.),
    ];
    for (corner, expected) in CORNERS.into_iter().zip(expected) {
        let at = card_bounds(area, card(), corner);
        assert_eq!(at.size.width, px(292.), "{corner:?}");
        assert_eq!(at, expected, "{corner:?}");
    }
}

#[test]
fn short_client_area_clamps_the_card_height() {
    let area = rect(0., 0., 1200., 100.);
    let expected = [
        rect(846., 14., 340., 72.),
        rect(14., 14., 340., 72.),
        rect(846., 14., 340., 72.),
        rect(14., 14., 340., 72.),
    ];
    for (corner, expected) in CORNERS.into_iter().zip(expected) {
        let at = card_bounds(area, card(), corner);
        assert_eq!(at.size.height, px(72.), "{corner:?}");
        assert_eq!(at, expected, "{corner:?}");
    }
}

#[test]
fn the_minimum_width_and_tiny_areas_never_escape_the_client_area() {
    // Narrow enough that the 160 px floor is wider than the area less both margins:
    // the card keeps the floor but stays inside the window.
    let narrow = rect(0., 0., 170., 600.);
    let at = card_bounds(narrow, card(), Corner::BottomRight);
    assert_eq!(at.size.width, px(160.));
    assert_eq!(at, rect(0., 492., 160., 94.));

    // Even areas smaller than the margins or the card keep the bounds inside.
    let areas = [
        rect(0., 0., 120., 16.),
        rect(-2560., -1440., 150., 20.),
        rect(100., 50., 200., 60.),
    ];
    for area in areas {
        for corner in CORNERS {
            let at = card_bounds(area, card(), corner);
            let context = format!("{corner:?} in {area:?}: {at:?}");
            assert!(at.left() >= area.left(), "{context}");
            assert!(at.right() <= area.right(), "{context}");
            assert!(at.top() >= area.top(), "{context}");
            assert!(at.bottom() <= area.bottom(), "{context}");
            assert!(
                at.size.width > px(0.) && at.size.height > px(0.),
                "{context}"
            );
        }
    }
}
