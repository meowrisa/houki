use crate::theme::theme;
use gpui::{
    AccessibleAction, App, Axis, CursorStyle, DispatchPhase, ElementId, InteractiveElement as _,
    IntoElement, MouseButton, MouseMoveEvent, MouseUpEvent, ParentElement as _, Pixels, RenderOnce,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window, canvas, div,
    prelude::FluentBuilder as _, px,
};
use std::rc::Rc;

/// A 4 px draggable divider. It reports how far the pointer or keyboard moved it.
type OnMove = Rc<dyn Fn(Pixels, &mut Window, &mut App)>;
type Release = Rc<dyn Fn(&mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Splitter {
    thickness: Pixels,
    disabled: bool,
    id: ElementId,
    name: SharedString,
    axis: Axis,
    on_move: OnMove,
    on_release: Option<Release>,
}

impl Splitter {
    /// `Axis::Horizontal` divides panes side by side and moves left and right.
    pub fn new(
        id: impl Into<ElementId>,
        name: impl Into<SharedString>,
        axis: Axis,
        on_move: impl Fn(Pixels, &mut Window, &mut App) + 'static,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            axis,
            thickness: px(4.),
            disabled: false,
            on_move: Rc::new(on_move),
            on_release: None,
        }
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    /// Called when a drag or keyboard step ends, for work that should not repeat per pixel.
    pub fn on_release(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_release = Some(Rc::new(handler));
        self
    }

    pub fn thickness(mut self, thickness: Pixels) -> Self {
        self.thickness = thickness;
        self
    }
}

impl RenderOnce for Splitter {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let c = theme(cx).colors;
        let horizontal = self.axis == Axis::Horizontal;
        // The pointer position of the last move while a drag is in progress.
        let drag = window.use_keyed_state(self.id.clone(), cx, |_, _| None::<Pixels>);
        let dragging = drag.read(cx).is_some();
        let on_move = self.on_move;
        let release = self.on_release.unwrap_or_else(|| Rc::new(|_, _| {}));
        let (released, key_release) = (release.clone(), release.clone());
        let (more_release, less_release) = (release.clone(), release);
        let thickness = self.thickness;
        let start = drag.clone();
        let moves = on_move.clone();
        let tracker = canvas(
            |_, _, _| {},
            move |_, _, window, _| {
                if !dragging {
                    return;
                }
                let (drag_move, moves) = (drag.clone(), moves.clone());
                let released = released.clone();
                window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                    if phase != DispatchPhase::Bubble {
                        return;
                    }
                    let now = if horizontal {
                        event.position.x
                    } else {
                        event.position.y
                    };
                    let Some(last) = *drag_move.read(cx) else {
                        return;
                    };
                    drag_move.update(cx, |drag, cx| {
                        *drag = Some(now);
                        cx.notify();
                    });
                    moves(now - last, window, cx);
                });
                let drag_up = drag.clone();
                window.on_mouse_event(move |_: &MouseUpEvent, phase, window, cx| {
                    if phase == DispatchPhase::Bubble {
                        drag_up.update(cx, |drag, cx| {
                            *drag = None;
                            cx.notify();
                        });
                        released(window, cx);
                    }
                });
            },
        )
        .absolute()
        .size_full();

        let (less, more) = if horizontal {
            ("left", "right")
        } else {
            ("up", "down")
        };
        if self.disabled {
            return div()
                .id(self.id)
                .role(Role::Splitter)
                .aria_label(self.name)
                .flex_none()
                .when(horizontal, |this| this.w(thickness).h_full())
                .when(!horizontal, |this| this.h(thickness).w_full())
                .bg(c.line);
        }
        let keys = on_move.clone();
        let increment = on_move.clone();
        let decrement = on_move;
        div()
            .id(self.id)
            .role(Role::Splitter)
            .aria_label(self.name)
            .flex_none()
            .relative()
            .when(horizontal, |this| {
                this.w(thickness)
                    .h_full()
                    .cursor(CursorStyle::ResizeLeftRight)
            })
            .when(!horizontal, |this| {
                this.h(thickness).w_full().cursor(CursorStyle::ResizeUpDown)
            })
            .bg(if dragging { c.accent } else { c.line })
            .focusable()
            .tab_index(0)
            .hover(move |style| style.bg(c.faint))
            .focus_visible(move |style| style.bg(c.accent))
            .on_mouse_down(MouseButton::Left, move |event, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                start.update(cx, |drag, cx| {
                    *drag = Some(if horizontal {
                        event.position.x
                    } else {
                        event.position.y
                    });
                    cx.notify();
                });
            })
            .on_key_down(move |event, window, cx| {
                let key = event.keystroke.key.as_str();
                let step = if key == less {
                    px(-10.)
                } else if key == more {
                    px(10.)
                } else {
                    return;
                };
                cx.stop_propagation();
                keys(step, window, cx);
                key_release(window, cx);
            })
            .on_a11y_action(AccessibleAction::Increment, move |_, window, cx| {
                increment(px(10.), window, cx);
                more_release(window, cx);
            })
            .on_a11y_action(AccessibleAction::Decrement, move |_, window, cx| {
                decrement(px(-10.), window, cx);
                less_release(window, cx);
            })
            .child(tracker)
    }
}
