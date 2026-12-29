//! Small animated pictures: a server's animated emoji. They all follow one clock, so the
//! same emoji shows the same frame everywhere, and only what is painted in an active
//! window books the next redraw. Nothing ticks for an emoji that nobody sees.

use gpui::{
    AnyElement, App, Corners, EntityId, Global, ImageSource, IntoElement as _, ObjectFit, Pixels,
    RenderImage, Styled as _, StyledImage as _, Task, Window, canvas, img,
};
use std::{
    collections::HashMap,
    sync::Arc,
    time::{Duration, Instant},
};

/// Many emoji that change at different moments are redrawn together, 30 times a second at
/// most.
const SHORTEST: Duration = Duration::from_millis(33);

struct Clock {
    start: Instant,
    /// The next redraw of each view that painted something moving.
    booked: HashMap<EntityId, (Instant, Task<()>)>,
}

impl Global for Clock {}

/// The frame showing after `elapsed`, and how long it stays.
fn at(image: &RenderImage, elapsed: Duration) -> (usize, Duration) {
    let frames = image.frame_count();
    let delay = |frame| Duration::from(image.delay(frame));
    let total: Duration = (0..frames).map(delay).sum();
    if total.is_zero() {
        return (0, Duration::MAX);
    }
    let mut left = Duration::from_nanos((elapsed.as_nanos() % total.as_nanos()) as u64);
    for frame in 0..frames {
        let shown = delay(frame);
        if left < shown {
            return (frame, shown - left);
        }
        left -= shown;
    }
    (frames - 1, SHORTEST)
}

/// The frame of `image` to paint now. Call it while painting, only for what is in view.
pub(crate) fn frame(image: &RenderImage, window: &Window, cx: &mut App) -> usize {
    if image.frame_count() < 2 || cx.reduce_motion() {
        return 0;
    }
    let now = cx.background_executor().now();
    if !cx.has_global::<Clock>() {
        cx.set_global(Clock {
            start: now,
            booked: HashMap::new(),
        });
    }
    let start = cx.global::<Clock>().start;
    let (frame, left) = at(image, now.saturating_duration_since(start));
    // Becoming active redraws the window, which starts it again.
    if left == Duration::MAX || !window.is_window_active() || !window.is_visible() {
        return frame;
    }
    let wait = left.max(SHORTEST);
    let due = now + wait;
    let view = window.current_view();
    let booked = &cx.global::<Clock>().booked;
    if booked
        .get(&view)
        .is_some_and(|(earlier, _)| *earlier <= due)
    {
        return frame;
    }
    let task = cx.spawn(async move |cx| {
        cx.background_executor().timer(wait).await;
        cx.update(|cx| {
            cx.global_mut::<Clock>().booked.remove(&view);
            cx.notify(view);
        });
    });
    cx.global_mut::<Clock>().booked.insert(view, (due, task));
    frame
}

/// An emoji `size` wide and high, moving if it has more than one frame.
pub(crate) fn picture(image: Arc<RenderImage>, size: Pixels) -> AnyElement {
    if image.frame_count() < 2 {
        return img(ImageSource::Render(image))
            .size(size)
            .flex_none()
            .object_fit(ObjectFit::Contain)
            .into_any_element();
    }
    canvas(
        |_, _, _| {},
        move |bounds, (), window, cx| {
            if !window.content_mask().bounds.intersects(&bounds) {
                return;
            }
            let area = ObjectFit::Contain.get_bounds(bounds, image.size(0));
            let shown = frame(&image, window, cx);
            // A failed upload leaves the space blank.
            let _ = window.paint_image(area, area, Corners::default(), image, shown, false);
        },
    )
    .size(size)
    .flex_none()
    .into_any_element()
}

/// The frame of `image` that shows now.
#[cfg(test)]
pub(crate) fn shown(image: &RenderImage, cx: &App) -> usize {
    let now = cx.background_executor().now();
    let start = cx.global::<Clock>().start;
    at(image, now.saturating_duration_since(start)).0
}

/// Whether any view will be redrawn for an animation.
#[cfg(test)]
pub(crate) fn is_ticking(cx: &App) -> bool {
    cx.try_global::<Clock>()
        .is_some_and(|clock| !clock.booked.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_stays_for_its_own_delay() {
        let gif = crate::messages::animation::test_gif(&[40, 200, 60]);
        let image = crate::messages::animation::decode_emoji(&gif).expect("moves");
        let ms = Duration::from_millis;
        for (elapsed, frame, left) in [
            (0, 0, 40),
            (39, 0, 1),
            (40, 1, 200),
            (239, 1, 1),
            (240, 2, 60),
            (300, 0, 40),
            (3050, 1, 190),
        ] {
            assert_eq!(at(&image, ms(elapsed)), (frame, ms(left)), "{elapsed}");
        }
        assert!(
            crate::messages::animation::decode_emoji(&crate::messages::animation::test_gif(&[40]))
                .is_none()
        );
    }
}
