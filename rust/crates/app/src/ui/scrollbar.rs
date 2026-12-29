//! The thin overlay scrollbar: a 2 px thumb that widens under the pointer.

use crate::theme::theme;
use gpui::{
    App, Bounds, CursorStyle, DispatchPhase, ElementId, HitboxBehavior, IntoElement, ListState,
    MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, Pixels, RenderOnce, Role,
    ScrollHandle, Styled as _, Window, canvas, div, fill, point, px, size,
};
use gpui::{InteractiveElement as _, ParentElement as _, StatefulInteractiveElement as _};

const TRACK: f32 = 10.;
const MIN_THUMB: f32 = 24.;

/// What a scrollbar scrolls.
#[derive(Clone)]
pub enum ScrollSource {
    List(ListState),
    Area(ScrollHandle),
}

impl ScrollSource {
    /// Scrolled distance, scrollable distance and viewport height.
    fn metrics(&self) -> (Pixels, Pixels, Pixels) {
        match self {
            ScrollSource::List(state) => (
                -state.scroll_px_offset_for_scrollbar().y,
                state.max_offset_for_scrollbar().y,
                state.viewport_bounds().size.height,
            ),
            ScrollSource::Area(handle) => (
                -handle.offset().y,
                handle.max_offset().y,
                handle.bounds().size.height,
            ),
        }
    }

    fn scroll_to(&self, offset: Pixels) {
        match self {
            ScrollSource::List(state) => state.set_offset_from_scrollbar(point(px(0.), -offset)),
            ScrollSource::Area(handle) => handle.set_offset(point(handle.offset().x, -offset)),
        }
    }

    fn drag_started(&self) {
        if let ScrollSource::List(state) = self {
            state.scrollbar_drag_started();
        }
    }

    fn drag_ended(&self) {
        if let ScrollSource::List(state) = self {
            state.scrollbar_drag_ended();
        }
    }
}

/// Thumb top and height inside a track of `viewport` pixels, or `None` when nothing scrolls.
pub(crate) fn thumb(offset: f32, max: f32, viewport: f32) -> Option<(f32, f32)> {
    if max <= 0.5 || viewport <= 0. {
        return None;
    }
    let height = (viewport * viewport / (viewport + max)).clamp(MIN_THUMB.min(viewport), viewport);
    let top = (offset / max).clamp(0., 1.) * (viewport - height);
    Some((top, height))
}

/// Overlay at the right edge of a relatively positioned parent.
#[derive(IntoElement)]
pub struct Scrollbar {
    id: ElementId,
    source: ScrollSource,
}

impl Scrollbar {
    pub fn new(id: impl Into<ElementId>, source: ScrollSource) -> Self {
        Self {
            id: id.into(),
            source,
        }
    }
}

impl RenderOnce for Scrollbar {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme(cx).colors;
        // Pointer offset from the thumb top while dragging.
        let drag = window.use_keyed_state(self.id.clone(), cx, |_, _| None::<Pixels>);
        let source = self.source;
        let (offset, max, _) = source.metrics();
        let percent = if max > px(0.) {
            (offset / max).clamp(0., 1.) * 100.
        } else {
            0.
        };
        div()
            .id(self.id)
            .role(Role::ScrollBar)
            .aria_label("Scroll")
            .aria_numeric_value(percent.into())
            .aria_min_numeric_value(0.)
            .aria_max_numeric_value(100.)
            .absolute()
            .top_0()
            .bottom_0()
            .right_0()
            .w(px(TRACK))
            .cursor(CursorStyle::Arrow)
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    move |bounds, hitbox, window, cx| {
                        // Read at paint time: the content was laid out after render ran.
                        let (offset, max, _) = source.metrics();
                        let Some((top, height)) =
                            thumb(offset.as_f32(), max.as_f32(), bounds.size.height.as_f32())
                        else {
                            return;
                        };
                        let held = drag.read(cx).is_some();
                        let wide = held || hitbox.is_hovered(window);
                        let (width, inset) = if wide { (6., 2.) } else { (2., 5.) };
                        let thumb_bounds = Bounds::new(
                            point(bounds.right() - px(width + inset), bounds.top() + px(top)),
                            size(px(width), px(height)),
                        );
                        window.paint_quad(fill(thumb_bounds, c.faint).corner_radii(px(width / 2.)));
                        let view = window.current_view();
                        window.on_mouse_event({
                            let (hitbox, drag, source) =
                                (hitbox.clone(), drag.clone(), source.clone());
                            move |event: &MouseDownEvent, phase, window, cx| {
                                if phase != DispatchPhase::Bubble
                                    || event.button != MouseButton::Left
                                    || !hitbox.is_hovered(window)
                                {
                                    return;
                                }
                                cx.stop_propagation();
                                window.prevent_default();
                                let y = event.position.y - bounds.top();
                                // A press on the track centres the thumb there.
                                let grab = if y >= px(top) && y <= px(top + height) {
                                    y - px(top)
                                } else {
                                    px(height / 2.)
                                };
                                source.drag_started();
                                drag.update(cx, |drag, _| *drag = Some(grab));
                                let travel = bounds.size.height - px(height);
                                if travel > px(0.) {
                                    source.scroll_to(((y - grab) / travel).clamp(0., 1.) * max);
                                }
                                cx.notify(view);
                            }
                        });
                        window.on_mouse_event({
                            let (hitbox, drag, source) =
                                (hitbox.clone(), drag.clone(), source.clone());
                            let was_wide = wide;
                            move |event: &MouseMoveEvent, phase, window, cx| {
                                if phase != DispatchPhase::Bubble {
                                    return;
                                }
                                if let Some(grab) = *drag.read(cx) {
                                    let travel = bounds.size.height - px(height);
                                    if travel > px(0.) {
                                        let y = event.position.y - bounds.top() - grab;
                                        source.scroll_to((y / travel).clamp(0., 1.) * max);
                                    }
                                    cx.notify(view);
                                } else if hitbox.is_hovered(window) != was_wide {
                                    cx.notify(view);
                                }
                            }
                        });
                        if held {
                            let (drag, source) = (drag.clone(), source.clone());
                            window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                                if phase == DispatchPhase::Bubble {
                                    source.drag_ended();
                                    drag.update(cx, |drag, _| *drag = None);
                                    cx.notify(view);
                                }
                            });
                        }
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn thumb_covers_the_visible_fraction() {
        assert_eq!(thumb(0., 0., 400.), None);
        assert_eq!(thumb(0., 400., 400.), Some((0., 200.)));
        assert_eq!(thumb(400., 400., 400.), Some((200., 200.)));
        let (top, height) = thumb(50_000., 100_000., 400.).unwrap();
        assert_eq!(height, 24.);
        assert!((top - 188.).abs() < 0.01);
    }
}
