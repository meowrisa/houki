//! Pieces the video views share: the dark stage, the info bar badge and names.

use crate::{
    icons::{glyph, symbol},
    theme::theme,
};
use aaacord_types::{
    Id,
    media::{CaptureKind, CaptureSource},
};
use gpui::{
    App, Div, Entity, Focusable as _, FontWeight, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, px, rgb, rgba,
};
use gpui_component::input::{Input, InputState};
use std::rc::Rc;

/// The single search field of the picker and library: an icon and the text on one inset
/// box, outlined only while it has the keyboard.
pub(crate) fn search_box(
    state: &Entity<InputState>,
    name: &'static str,
    window: &Window,
    cx: &App,
) -> Div {
    let theme = theme(cx);
    let c = theme.colors;
    let focused = state.read(cx).focus_handle(cx).is_focused(window);
    div()
        .flex()
        .items_center()
        .h(px(32.))
        .pl(px(9.))
        .gap(px(4.))
        .bg(c.base)
        .rounded(px(3.))
        .border_1()
        .border_color(if focused { c.accent } else { c.base })
        .child(symbol(glyph::SEARCH, px(12.), cx).text_color(c.faint))
        .child(
            div().flex_1().min_w_0().child(
                Input::new(state)
                    .appearance(false)
                    .aria_label(name)
                    .w_full()
                    .h(px(28.))
                    .px(px(6.))
                    .py(px(0.))
                    .text_size(theme.metrics.ui_text)
                    .text_color(c.ink),
            ),
        )
}

/// Shown on every disabled control while there is no call engine.
pub const UNAVAILABLE: &str = "Calls and sharing need a signed-in account.";

/// The dark stage background (`#090A0D`) behind every picture.
pub(crate) fn stage_color() -> Hsla {
    rgb(0x090A0D).into()
}

/// Looks up the display name of a user; `None` falls back to "Viewer".
pub type Names = Rc<dyn Fn(&Id) -> Option<SharedString>>;

pub(crate) fn no_names() -> Names {
    Rc::new(|_| None)
}

/// "1 viewer", "3 viewers".
pub(crate) fn viewer_count(count: usize) -> SharedString {
    if count == 1 {
        "1 viewer".into()
    } else {
        format!("{count} viewers").into()
    }
}

/// The first twenty names, one a line, and "…" when there are more.
pub(crate) fn viewer_names(viewers: &[Id], names: &Names) -> Option<SharedString> {
    if viewers.is_empty() {
        return None;
    }
    let mut text = viewers
        .iter()
        .take(20)
        .map(|id| names(id).unwrap_or_else(|| "Viewer".into()).to_string())
        .collect::<Vec<_>>()
        .join("\n");
    if viewers.len() > 20 {
        text.push_str("\n…");
    }
    Some(text.into())
}

/// "Screen" or "Window", as said to the reader.
pub(crate) fn kind_word(source: &CaptureSource) -> &'static str {
    match source.kind {
        CaptureKind::Monitor => "Screen",
        CaptureKind::Window => "Window",
    }
}

/// The small bold label left of a caption: PREVIEW, LIVE, WATCHING.
pub(crate) fn badge(label: &'static str, live: bool, cx: &App) -> impl IntoElement {
    let c = theme(cx).colors;
    div()
        .id("video-badge")
        .flex_none()
        .px(px(6.))
        .py(px(2.))
        .rounded(px(4.))
        .bg(if live { c.danger } else { c.selection })
        .text_color(if live { c.base } else { c.accent })
        .font_weight(FontWeight::BOLD)
        .text_size(px(10.))
        .line_height(px(13.))
        .child(label)
}

/// The 35 px bar over the picture.
pub(crate) fn info_bar(cx: &App) -> Div {
    let c = theme(cx).colors;
    div()
        .flex()
        .flex_none()
        .items_center()
        .min_h(px(35.))
        .pl(px(11.))
        .pr(px(4.))
        .gap(px(9.))
        .bg(c.bar)
}

/// The 50 px bar under the picture.
pub(crate) fn control_bar(cx: &App) -> Div {
    let c = theme(cx).colors;
    div()
        .flex()
        .flex_none()
        .items_center()
        .min_h(px(50.))
        .px(px(10.))
        .gap(px(6.))
        .bg(c.panel)
}

/// A dimmed cover over the stage with one line of explanation.
pub(crate) fn overlay(text: impl Into<SharedString>) -> impl IntoElement {
    let text = text.into();
    div()
        .id("video-overlay")
        .role(Role::Status)
        .aria_label(text.clone())
        .absolute()
        .inset_0()
        .flex()
        .items_center()
        .justify_center()
        .p(px(15.))
        .bg(rgba(0x090A0DAB))
        .text_color(rgb(0xE8E9F1))
        .child(text)
}

/// `m:ss`, as the C# player shows positions.
pub(crate) fn clock(at: std::time::Duration) -> String {
    let seconds = at.as_secs();
    format!("{}:{:02}", seconds / 60, seconds % 60)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn viewers_are_counted_and_named_up_to_twenty() {
        assert_eq!(viewer_count(1), "1 viewer");
        assert_eq!(viewer_count(0), "0 viewers");
        let ids: Vec<Id> = (0..25).map(|n| n.to_string().into()).collect();
        let names: Names = Rc::new(|id| (&**id == "0").then(|| "Mika".into()));
        let text = viewer_names(&ids, &names).expect("some");
        assert!(text.starts_with("Mika\nViewer"));
        assert_eq!(text.lines().count(), 21);
        assert!(text.ends_with('…'));
        assert_eq!(viewer_names(&[], &names), None);
    }
}
