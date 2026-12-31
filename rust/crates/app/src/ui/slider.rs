use crate::theme::{Colors, theme};
use gpui::{
    AccessibleAction, App, BorderStyle, Bounds, DispatchPhase, ElementId, Hitbox, HitboxBehavior,
    Hsla, InteractiveElement as _, IntoElement, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, ParentElement as _, Pixels, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, canvas, div, fill, point, px, quad, size,
};
use std::{ops::RangeInclusive, rc::Rc};

const THUMB: f32 = 14.;
const TRACK: f32 = 4.;

/// Snaps `value` to the range and, when `step` is positive, to a multiple of it from the start.
pub fn step_value(value: f32, range: &RangeInclusive<f32>, step: f32) -> f32 {
    let (min, max) = (*range.start(), *range.end());
    let value = if step > 0. {
        min + ((value - min) / step).round() * step
    } else {
        value
    };
    value.clamp(min, max)
}

fn key_value(key: &str, value: f32, range: &RangeInclusive<f32>, step: f32) -> Option<f32> {
    let step = if step > 0. {
        step
    } else {
        (range.end() - range.start()) / 100.
    };
    let next = match key {
        "left" | "down" => value - step,
        "right" | "up" => value + step,
        "pagedown" => value - step * 10.,
        "pageup" => value + step * 10.,
        "home" => *range.start(),
        "end" => *range.end(),
        _ => return None,
    };
    Some(next.clamp(*range.start(), *range.end()))
}

type Change = Rc<dyn Fn(f32, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Slider {
    id: ElementId,
    name: SharedString,
    value: f32,
    range: RangeInclusive<f32>,
    step: f32,
    width: Pixels,
    disabled: bool,
    tab_stop: bool,
    on_change: Option<Change>,
}

impl Slider {
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        value: f32,
        range: RangeInclusive<f32>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            value,
            range,
            step: 1.,
            width: px(112.),
            disabled: false,
            tab_stop: true,
            on_change: None,
        }
    }
    pub fn step(mut self, step: f32) -> Self {
        self.step = step;
        self
    }
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// Whether Tab reaches it. Off for a slider that is only shown under the pointer.
    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }
    pub fn on_change(mut self, handler: impl Fn(f32, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

fn value_at(x: Pixels, bounds: Bounds<Pixels>, range: &RangeInclusive<f32>, step: f32) -> f32 {
    let travel = (bounds.size.width.as_f32() - THUMB).max(1.);
    let fraction = ((x - bounds.left()).as_f32() - THUMB / 2.) / travel;
    step_value(
        range.start() + fraction.clamp(0., 1.) * (range.end() - range.start()),
        range,
        step,
    )
}

impl RenderOnce for Slider {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        // Slider tracks fill with the strong `Accent`, not a pale chosen fill.
        let c = Colors {
            accent: theme.vivid_accent(),
            ..theme.colors
        };
        let dragging = window.use_keyed_state(self.id.clone(), cx, |_, _| false);
        let focus = window
            .use_keyed_state((self.id.clone(), "focus"), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone()
            .tab_index(0)
            .tab_stop(self.tab_stop && !self.disabled);
        let keyboard_focus = focus.is_focused(window) && window.last_input_was_keyboard();
        let value = step_value(self.value, &self.range, 0.);
        let span = self.range.end() - self.range.start();
        let fraction = if span > 0. {
            (value - self.range.start()) / span
        } else {
            0.
        };
        let (range, step, disabled, change) =
            (self.range.clone(), self.step, self.disabled, self.on_change);

        let paint = {
            let (range, change, focus) = (range.clone(), change.clone(), focus.clone());
            let dragging = dragging.clone();
            move |bounds: Bounds<Pixels>, hitbox: Hitbox, window: &mut Window, cx: &mut App| {
                let drag = *dragging.read(cx);
                let hovered = !disabled && hitbox.is_hovered(window);
                let travel = bounds.size.width - px(THUMB);
                let left = bounds.left() + travel * fraction;
                let middle = bounds.center().y;
                let track = |from: Pixels, to: Pixels| {
                    Bounds::new(
                        point(from, middle - px(TRACK / 2.)),
                        size((to - from).max(px(0.)), px(TRACK)),
                    )
                };
                window.paint_quad(
                    fill(track(bounds.left(), left + px(THUMB / 2.)), c.accent)
                        .corner_radii(px(2.)),
                );
                window.paint_quad(
                    fill(track(left + px(THUMB / 2.), bounds.right()), c.hover)
                        .corner_radii(px(2.)),
                );
                let (ball, ring) = if drag {
                    (c.accent, c.accent)
                } else if hovered || keyboard_focus {
                    (c.base, c.ink)
                } else {
                    (c.base, c.accent)
                };
                window.paint_quad(quad(
                    Bounds::new(
                        point(left, middle - px(THUMB / 2.)),
                        size(px(THUMB), px(THUMB)),
                    ),
                    px(THUMB / 2.),
                    ball,
                    px(2.),
                    ring,
                    BorderStyle::Solid,
                ));
                if disabled {
                    return;
                }
                let Some(change) = change else { return };
                {
                    let (hitbox, range, change, dragging) = (
                        hitbox.clone(),
                        range.clone(),
                        change.clone(),
                        dragging.clone(),
                    );
                    let focus = focus.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble
                            && event.button == MouseButton::Left
                            && hitbox.is_hovered(window)
                        {
                            cx.stop_propagation();
                            window.focus(&focus, cx);
                            dragging.update(cx, |drag, cx| {
                                *drag = true;
                                cx.notify();
                            });
                            change(value_at(event.position.x, bounds, &range, step), window, cx);
                        }
                    });
                }
                if drag {
                    let (range, change) = (range.clone(), change.clone());
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Bubble {
                            change(value_at(event.position.x, bounds, &range, step), window, cx);
                        }
                    });
                    let dragging = dragging.clone();
                    window.on_mouse_event(move |_: &MouseUpEvent, phase, _, cx| {
                        if phase == DispatchPhase::Bubble {
                            dragging.update(cx, |drag, cx| {
                                *drag = false;
                                cx.notify();
                            });
                        }
                    });
                }
            }
        };

        let mut element = div()
            .id(self.id)
            .role(Role::Slider)
            .aria_label(self.name)
            .aria_numeric_value(value.into())
            .aria_min_numeric_value((*range.start()).into())
            .aria_max_numeric_value((*range.end()).into())
            .aria_numeric_value_step(step.into())
            .flex_none()
            .w(self.width)
            .h(px(24.))
            .border_1()
            .border_color(Hsla::transparent_black())
            .child(
                canvas(
                    |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
                    paint,
                )
                .size_full(),
            );
        if disabled {
            return element.opacity(0.45);
        }
        element = element.track_focus(&focus);
        if let Some(change) = change {
            let keys = change.clone();
            let key_range = range.clone();
            element = element.on_key_down(move |event, window, cx| {
                if let Some(next) = key_value(&event.keystroke.key, value, &key_range, step) {
                    cx.stop_propagation();
                    keys(next, window, cx);
                }
            });
            for (action, key) in [
                (AccessibleAction::Increment, "right"),
                (AccessibleAction::Decrement, "left"),
            ] {
                let (change, range) = (change.clone(), range.clone());
                element = element.on_a11y_action(action, move |_, window, cx| {
                    if let Some(next) = key_value(key, value, &range, step) {
                        change(next, window, cx);
                    }
                });
            }
        }
        element
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn values_snap_to_steps_and_clamp() {
        assert_eq!(step_value(163.4, &(100.0..=300.0), 1.), 163.);
        assert_eq!(step_value(104., &(100.0..=300.0), 10.), 100.);
        assert_eq!(step_value(999., &(100.0..=300.0), 10.), 300.);
    }

    #[test]
    fn keys_move_by_step_and_jump_to_ends() {
        let range = 0.0..=10.0;
        assert_eq!(key_value("right", 5., &range, 1.), Some(6.));
        assert_eq!(key_value("left", 0., &range, 1.), Some(0.));
        assert_eq!(key_value("end", 5., &range, 1.), Some(10.));
        assert_eq!(key_value("a", 5., &range, 1.), None);
    }
}
