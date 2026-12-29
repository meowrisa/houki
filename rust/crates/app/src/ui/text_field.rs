//! `gpui-component` text inputs styled as bordered fields, or bare for the composer.

use crate::theme::{Colors, theme};
use gpui::{
    App, Entity, Focusable as _, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    SharedString, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputState, Textarea, TextareaState};

/// [`text_field`] in the settings windows: 12 px text and their softer colours.
pub fn compact_text_field(
    state: &Entity<InputState>,
    name: impl Into<SharedString>,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let theme = theme(cx);
    field(
        state,
        name.into(),
        false,
        theme.settings_colors(),
        px(12.),
        window,
        cx,
    )
}

/// A bordered single-line field. The border turns accent on hover and focus.
pub fn text_field(
    state: &Entity<InputState>,
    name: impl Into<SharedString>,
    disabled: bool,
    window: &Window,
    cx: &App,
) -> impl IntoElement {
    let theme = theme(cx);
    field(
        state,
        name.into(),
        disabled,
        theme.colors,
        theme.metrics.ui_text,
        window,
        cx,
    )
}

fn field(
    state: &Entity<InputState>,
    name: SharedString,
    disabled: bool,
    c: Colors,
    text: Pixels,
    window: &Window,
    cx: &App,
) -> impl IntoElement + use<> {
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    div()
        .flex()
        .items_center()
        .h(px(26.))
        .w_full()
        .bg(c.base)
        .border_1()
        .border_color(if focused { c.accent } else { c.line })
        .rounded(px(2.))
        .when(!disabled, |this| {
            this.hover(move |style| style.border_color(c.accent))
        })
        .when(disabled, |this| this.opacity(0.5))
        .child(
            Input::new(state)
                .appearance(false)
                .disabled(disabled)
                .aria_label(name)
                .w_full()
                .h(px(24.))
                .px(px(6.))
                .py(px(0.))
                .text_size(text)
                .text_color(c.ink),
        )
}

/// A borderless multi-line field that grows with its content, as the composer does.
pub fn text_area(
    state: &Entity<TextareaState>,
    name: impl Into<SharedString>,
    cx: &App,
) -> impl IntoElement {
    let theme = theme(cx);
    Textarea::new(state)
        .appearance(false)
        .aria_label(name)
        .w_full()
        // The textarea has its own inset; together they add up to 10 px.
        .px(px(1.))
        .font_family(theme.fonts.chat.clone())
        .text_size(theme.metrics.chat_text)
        .text_color(theme.colors.ink)
}
