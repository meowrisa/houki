//! The dense layout of the settings windows, with `Section`, `Field` and `Range` builders.

use super::Button;
use crate::theme::{Colors, theme};
use gpui::{
    App, Context, Div, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, Window, div, px,
};

/// 12 px Segoe UI font sizing used across settings forms.
pub const TEXT: Pixels = px(12.);
pub const LINE: Pixels = px(16.);
/// The label column of a full-width field, and of one inside a half-width column.
pub const LABEL: f32 = 130.;
pub const COLUMN_LABEL: f32 = 91.;
/// The read-out to the right of a slider.
pub const VALUE: f32 = 52.;
/// The width a page's padding and a group's border and padding take.
pub const PAGE_PAD: f32 = 11.;
const GROUP_INSET: f32 = 20.;
const COLUMN_GAP: f32 = 8.;

/// The room inside a full-width group on a page `content` wide (without the page padding).
pub fn inner_width(content: f32) -> f32 {
    content - GROUP_INSET
}

/// The room inside a group in one of two columns.
pub fn column_inner_width(content: f32) -> f32 {
    (content - COLUMN_GAP) / 2. - GROUP_INSET
}

/// A titled frame (`Section`).
pub fn group(title: impl Into<SharedString>, body: Div, c: &Colors) -> Div {
    div()
        .flex()
        .flex_col()
        .flex_none()
        .child(
            div()
                .ml(px(10.))
                .mb(px(2.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.ink)
                .child(title.into()),
        )
        .child(
            body.flex()
                .flex_col()
                .px(px(9.))
                .pt(px(3.))
                .pb(px(4.))
                .border_1()
                .border_color(c.line)
                .rounded(px(3.)),
        )
}

/// A labelled row (`Field`). The label wraps rather than clipping.
pub fn field(label: &'static str, width: f32, control: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_none()
        .items_center()
        .py(px(1.))
        .child(div().flex_none().w(px(width)).child(label))
        .child(div().flex().flex_1().min_w_0().child(control))
}

/// The slider's share of a field `width`: all that the read-out leaves.
pub fn slider_width(width: f32) -> Pixels {
    px((width - VALUE).max(40.))
}

/// A slider and its read-out (`Range`). Size the slider with [`slider_width`].
pub fn slider_row(slider: impl IntoElement, value: impl Into<SharedString>) -> Div {
    div().flex().flex_1().items_center().child(slider).child(
        div()
            .flex()
            .flex_none()
            .justify_end()
            .w(px(VALUE))
            .child(value.into()),
    )
}

/// A scrolling page of groups.
pub fn page(id: impl Into<ElementId>) -> Stateful<Div> {
    div()
        .id(id)
        .flex()
        .flex_col()
        .flex_1()
        .min_w_0()
        .h_full()
        .overflow_y_scroll()
        .px(px(PAGE_PAD))
        .pt(px(6.))
        .pb(px(12.))
        .gap(px(6.))
}

/// One column of a two-column page.
pub fn column() -> Div {
    div().flex().flex_col().flex_1().min_w_0().gap(px(6.))
}

pub fn columns(left: impl IntoElement, right: impl IntoElement) -> Div {
    div()
        .flex()
        .flex_none()
        .items_start()
        .gap(px(COLUMN_GAP))
        .child(column().child(left))
        .child(column().child(right))
}

/// The bar of a settings window: Restore defaults, the feedback line, OK, Cancel, Apply.
pub fn footer<T: 'static>(
    feedback: SharedString,
    restore: fn(&mut T, &mut Window, &mut Context<T>),
    ok: fn(&mut T, &mut Window, &mut Context<T>),
    cancel: fn(&mut T, &mut Window, &mut Context<T>),
    apply: fn(&mut T, &mut Window, &mut Context<T>),
    cx: &mut Context<T>,
) -> Div {
    let c = settings_colors(cx);
    let button = |id: &'static str,
                  label: &'static str,
                  run: fn(&mut T, &mut Window, &mut Context<T>),
                  cx: &mut Context<T>| {
        Button::new(id, label)
            .compact()
            .min_width(px(73.))
            .on_click(cx.listener(move |this, _, window, cx| run(this, window, cx)))
    };
    div()
        .flex()
        .flex_none()
        .items_center()
        .px(px(10.))
        .py(px(8.))
        .gap(px(6.))
        .bg(c.bar)
        .border_t_1()
        .border_color(c.line)
        .child(
            button("restore", "Restore defaults", restore, cx)
                .flat()
                .min_width(px(0.))
                .color(c.accent),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .ml(px(6.))
                .text_color(c.faint)
                .child(feedback),
        )
        .child(button("ok", "OK", ok, cx))
        .child(button("cancel", "Cancel", cancel, cx))
        .child(button("apply", "Apply", apply, cx))
}

fn settings_colors(cx: &App) -> Colors {
    theme(cx).settings_colors()
}
