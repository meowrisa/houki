use crate::theme::theme;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Context, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Point, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Window, anchored, deferred, div, px,
};
use std::rc::Rc;

struct Tooltip(SharedString);

impl Render for Tooltip {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        // The offset keeps the box clear of the pointer.
        div().pt(px(12.)).child(
            div()
                .id("tooltip")
                .role(Role::Tooltip)
                .aria_label(self.0.clone())
                .max_w(px(360.))
                .px(px(7.))
                .py(px(4.))
                .bg(c.bar)
                .border_1()
                .border_color(c.line)
                .rounded(px(2.))
                .font_family(theme.fonts.ui.clone())
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(c.ink)
                .child(self.0.clone()),
        )
    }
}

/// A tooltip builder for `StatefulInteractiveElement::tooltip`.
pub fn tooltip(text: impl Into<SharedString>) -> impl Fn(&mut Window, &mut App) -> AnyView {
    let text = text.into();
    move |_, cx| cx.new(|_| Tooltip(text.clone())).into()
}

/// A floating panel at a window position. It stays inside the window, takes the mouse, and
/// calls `dismiss` on an outside press or Escape.
pub fn popover(
    id: impl Into<gpui::ElementId>,
    name: impl Into<SharedString>,
    position: Point<Pixels>,
    content: AnyElement,
    dismiss: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> impl IntoElement {
    let theme = theme(cx);
    let c = theme.colors;
    let dismiss = Rc::new(dismiss);
    let on_escape = dismiss.clone();
    deferred(
        anchored()
            .position(position)
            .snap_to_window_with_margin(px(4.))
            .child(
                div()
                    .id(id)
                    .role(Role::Dialog)
                    .aria_label(name.into())
                    .occlude()
                    .bg(c.bar)
                    .border_1()
                    .border_color(c.line)
                    .p(px(3.))
                    .font_family(theme.fonts.ui.clone())
                    .text_size(theme.metrics.ui_text)
                    .text_color(c.ink)
                    .on_mouse_down_out(move |_, window, cx| dismiss(window, cx))
                    .on_key_down(move |event, window, cx| {
                        if event.keystroke.key == "escape" {
                            cx.stop_propagation();
                            on_escape(window, cx);
                        }
                    })
                    .child(content),
            ),
    )
    .with_priority(2)
}
