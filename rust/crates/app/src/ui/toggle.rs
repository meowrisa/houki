use crate::{
    icons::{Vector, vector},
    theme::theme,
};
use gpui::{
    App, ElementId, InteractiveElement as _, IntoElement, ParentElement as _, RenderOnce, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Toggled, Window, div,
    prelude::FluentBuilder as _, px,
};
use std::rc::Rc;

/// A labelled check box.
type OnChange = Rc<dyn Fn(bool, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Checkbox {
    id: ElementId,
    label: SharedString,
    checked: bool,
    disabled: bool,
    compact: bool,
    tooltip: Option<SharedString>,
    on_change: Option<OnChange>,
}

impl Checkbox {
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>, checked: bool) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            checked,
            disabled: false,
            compact: false,
            tooltip: None,
            on_change: None,
        }
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// The 14 px checkbox in a 21 px settings row.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }
    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Checkbox {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let c = if self.compact {
            theme.settings_colors()
        } else {
            theme.accent_colors()
        };
        let checked = self.checked;
        let compact = self.compact;
        let group: SharedString = format!("checkbox-{:?}", self.id).into();
        // Compact: a light tint with an ink tick, and the accent only on hover.
        let (edge, fill, tick) = match (compact, checked) {
            (true, true) => (theme.box_edge(), c.selection, c.ink),
            (true, false) => (theme.box_edge(), c.base, c.ink),
            (false, true) => (c.accent, c.accent, theme.on_fill()),
            (false, false) => (c.faint, c.base, theme.on_fill()),
        };
        let mut mark = div()
            .id("mark")
            .size(px(if compact { 14. } else { 16. }))
            .flex_none()
            .flex()
            .items_center()
            .justify_center()
            .rounded(px(if compact { 2. } else { 3. }))
            .border_1()
            .border_color(edge)
            .bg(fill)
            .when(checked, |this| {
                let size = px(if compact { 11. } else { 12. });
                this.child(vector(Vector::Check, size, size, tick))
            });
        if !self.disabled {
            if compact {
                mark = mark.group_hover(group.clone(), move |style| style.border_color(c.accent));
            } else {
                let (hover, pressed) = if checked {
                    (c.accent_hover, c.accent_pressed)
                } else {
                    (c.hover, c.selection)
                };
                mark = mark
                    .group_hover(group.clone(), move |style| style.bg(hover))
                    .group_active(group.clone(), move |style| style.bg(pressed));
            }
        }
        let mut row = div()
            .id(self.id)
            .group(group)
            .role(Role::CheckBox)
            .aria_label(self.label.clone())
            .aria_toggled(if checked {
                Toggled::True
            } else {
                Toggled::False
            })
            .flex()
            .flex_none()
            .items_center()
            .border_1()
            .border_color(gpui::Hsla::transparent_black())
            .rounded(px(2.))
            .text_color(c.ink)
            .map(|row| {
                if compact {
                    // The label wraps instead of clipping; the border does not indent the box.
                    row.gap(px(6.))
                        .min_h(px(21.))
                        .ml(px(-1.))
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .child(mark)
                        .child(div().min_w_0().child(self.label))
                } else {
                    row.gap(px(8.))
                        .h(px(22.))
                        .px(px(2.))
                        .text_size(theme.metrics.ui_text)
                        .child(mark)
                        .child(self.label)
                }
            });
        if let Some(tip) = self.tooltip {
            row = row.tooltip(crate::ui::tooltip(tip));
        }
        if self.disabled {
            return row.opacity(0.45);
        }
        row = row
            .focusable()
            .tab_index(0)
            .focus_visible(move |style| style.border_color(c.accent));
        if let Some(change) = self.on_change {
            let a11y = change.clone();
            row = row
                .on_click(move |_, window, cx| change(!checked, window, cx))
                .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                    a11y(!checked, window, cx)
                });
        }
        row
    }
}

/// An on/off pill, for switching something without opening it.
#[derive(IntoElement)]
pub struct Switch {
    id: ElementId,
    name: SharedString,
    on: bool,
    on_change: Option<OnChange>,
}

impl Switch {
    /// `name` is the accessible name.
    pub fn new(id: impl Into<ElementId>, name: impl Into<SharedString>, on: bool) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            on,
            on_change: None,
        }
    }
    pub fn on_change(mut self, handler: impl Fn(bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_change = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.settings_colors();
        let on = self.on;
        let (track, edge, knob) = if on {
            (c.accent, c.accent, c.base)
        } else {
            (c.base, theme.box_edge(), c.faint)
        };
        let mut element = div()
            .id(self.id)
            .role(Role::Switch)
            .aria_label(self.name)
            .aria_toggled(if on { Toggled::True } else { Toggled::False })
            .flex()
            .flex_none()
            .items_center()
            .w(px(30.))
            .h(px(16.))
            .px(px(2.))
            .rounded(px(8.))
            .border_1()
            .border_color(edge)
            .bg(track)
            .when(on, |this| this.justify_end())
            .child(div().size(px(10.)).flex_none().rounded(px(5.)).bg(knob))
            .focusable()
            .tab_index(0)
            .cursor_pointer()
            .hover(move |style| style.border_color(c.ink))
            .focus_visible(move |style| style.border_color(c.ink));
        if let Some(change) = self.on_change {
            let a11y = change.clone();
            element = element
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    change(!on, window, cx)
                })
                .on_key_down(|event, _, cx| {
                    if crate::ui::is_activation_key(event) {
                        cx.stop_propagation();
                    }
                })
                .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                    a11y(!on, window, cx)
                });
        }
        element
    }
}
