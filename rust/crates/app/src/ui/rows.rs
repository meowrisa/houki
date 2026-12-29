//! Sidebar rows (including disclosure headers) and tabs.

use crate::{
    icons::{Vector, glyph, symbol, vector},
    theme::theme,
    ui::{Activate, badge, is_activation_key, tooltip},
};
use gpui::{
    AnyElement, App, CursorStyle, ElementId, FontWeight, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, RenderOnce, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};
use std::rc::Rc;

/// One row of the sidebar tree. Headers can expand and collapse.
#[derive(IntoElement)]
pub struct DisclosureRow {
    id: ElementId,
    label: SharedString,
    icon: Option<AnyElement>,
    trailing: Option<AnyElement>,
    expanded: Option<bool>,
    header: bool,
    active: bool,
    faint: bool,
    badge: u32,
    indent: f32,
    height: Option<f32>,
    text_size: Option<f32>,
    disabled: bool,
    on_activate: Option<Activate>,
}

pub fn disclosure_row(id: impl Into<ElementId>, label: impl Into<SharedString>) -> DisclosureRow {
    DisclosureRow {
        id: id.into(),
        label: label.into(),
        icon: None,
        trailing: None,
        expanded: None,
        header: false,
        active: false,
        faint: false,
        badge: 0,
        indent: 0.,
        height: None,
        text_size: None,
        disabled: false,
        on_activate: None,
    }
}

impl DisclosureRow {
    pub fn icon(mut self, icon: impl IntoElement) -> Self {
        self.icon = Some(icon.into_any_element());
        self
    }
    /// Status icons shown before the unread badge.
    pub fn trailing(mut self, element: impl IntoElement) -> Self {
        self.trailing = Some(element.into_any_element());
        self
    }
    /// Shows the chevron; `true` points down.
    pub fn expanded(mut self, expanded: bool) -> Self {
        self.expanded = Some(expanded);
        self
    }
    /// Section style: bar background, semibold, taller.
    pub fn header(mut self) -> Self {
        self.header = true;
        self
    }
    pub fn active(mut self, active: bool) -> Self {
        self.active = active;
        self
    }
    pub fn faint(mut self, faint: bool) -> Self {
        self.faint = faint;
        self
    }
    pub fn badge(mut self, count: u32) -> Self {
        self.badge = count;
        self
    }
    pub fn indent(mut self, pixels: f32) -> Self {
        self.indent = pixels;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn height(mut self, pixels: f32) -> Self {
        self.height = Some(pixels);
        self
    }
    pub fn text_size(mut self, pixels: f32) -> Self {
        self.text_size = Some(pixels);
        self
    }
    pub fn on_activate(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_activate = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for DisclosureRow {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        let metrics = theme.metrics;
        let row_height = metrics.sidebar_row.as_f32();
        let height = self.height.unwrap_or(if self.header {
            row_height + 6.
        } else {
            row_height
        });
        let header = self.header;
        let active = self.active;
        let text_size = self.text_size.map_or(metrics.sidebar_text, px);
        let background = if active {
            c.selection
        } else if header {
            c.bar
        } else {
            gpui::Hsla::transparent_black()
        };
        let expanded = self.expanded;
        let chevron = expanded.map(|open| {
            let icon = if open {
                Vector::ChevronDown
            } else {
                Vector::ChevronRight
            };
            vector(icon, px(12.), px(12.), c.faint)
        });
        let mut row = div()
            .id(self.id)
            .role(if expanded.is_some() {
                Role::DisclosureTriangle
            } else {
                Role::TreeItem
            })
            .aria_label(self.label.clone())
            .aria_selected(active)
            .when_some(expanded, |row, open| row.aria_expanded(open))
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(px(height))
            .when(header, |row| row.mt(px(1.)))
            .bg(background)
            .border_l_2()
            .border_color(if active {
                c.accent
            } else {
                gpui::Hsla::transparent_black()
            })
            .pl(px(5. + self.indent))
            .pr(px(8.))
            .text_size(text_size)
            .line_height(metrics.line_height(text_size))
            .text_color(if self.faint { c.faint } else { c.ink })
            .when(header, |row| row.font_weight(FontWeight::SEMIBOLD))
            .child(
                div()
                    .w(px(15.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .children(chevron),
            )
            .child(
                div()
                    .w(px(25.))
                    .flex_none()
                    .flex()
                    .justify_center()
                    .children(self.icon),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pb(px(4.))
                    .child(self.label),
            )
            .children(self.trailing)
            .when(self.badge > 0, |row| {
                row.child(div().ml(px(4.)).child(badge(self.badge, cx)))
            });
        if self.disabled {
            return row.opacity(0.45);
        }
        if !active {
            row = row.hover(move |style| style.bg(c.hover));
        }
        if let Some(activate) = self.on_activate {
            let (click, keys) = (activate.clone(), activate.clone());
            row = row
                .focusable()
                .tab_index(0)
                .cursor(CursorStyle::PointingHand)
                .active(move |style| style.bg(c.selection))
                .focus_visible(move |style| style.bg(c.hover))
                .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                .on_click(move |_, window, cx| click(window, cx))
                .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                    keys(window, cx)
                });
        }
        row
    }
}

/// One tab of the strip.
#[derive(IntoElement)]
pub struct Tab {
    id: ElementId,
    label: SharedString,
    selected: bool,
    closable: bool,
    middle_close: bool,
    strong: bool,
    disabled: bool,
    unread: u32,
    on_select: Option<Activate>,
    on_close: Option<Activate>,
}

pub fn tab(id: impl Into<ElementId>, label: impl Into<SharedString>, selected: bool) -> Tab {
    Tab {
        id: id.into(),
        label: label.into(),
        selected,
        closable: true,
        middle_close: true,
        strong: false,
        disabled: false,
        unread: 0,
        on_select: None,
        on_close: None,
    }
}

impl Tab {
    pub fn closable(mut self, closable: bool) -> Self {
        self.closable = closable;
        self
    }
    /// Whether a middle click closes the tab.
    pub fn middle_close(mut self, middle_close: bool) -> Self {
        self.middle_close = middle_close;
        self
    }
    /// Fills the selected tab with the selection colour instead of the header colour.
    pub fn strong(mut self, strong: bool) -> Self {
        self.strong = strong;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    pub fn unread(mut self, count: u32) -> Self {
        self.unread = count;
        self
    }
    pub fn on_select(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_select = Some(Rc::new(handler));
        self
    }
    pub fn on_close(mut self, handler: impl Fn(&mut Window, &mut App) + 'static) -> Self {
        self.on_close = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Tab {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        let selected = self.selected;
        let label: SharedString = if self.unread > 0 {
            format!("{}  ({})", self.label, self.unread).into()
        } else {
            self.label.clone()
        };
        let disabled = self.disabled;
        let (select, close) = if disabled {
            (None, None)
        } else {
            (self.on_select, self.on_close)
        };
        let (middle, delete) = (close.clone().filter(|_| self.middle_close), close.clone());
        let keys = select.clone();
        let mut element = div()
            .id(self.id)
            .role(Role::Tab)
            .aria_label(label.clone())
            .aria_selected(selected)
            .flex()
            .flex_none()
            .items_center()
            .w(theme.metrics.tab_width)
            .h_full()
            .mr(px(1.))
            .border_t_2()
            .border_color(if selected {
                c.accent
            } else {
                // The strip behind the tabs, which shows above an unselected one.
                theme.backing(c.base)
            })
            .bg(match (selected, self.strong) {
                (true, true) => c.selection,
                (true, false) => theme.backing(c.bar),
                (false, _) => theme.backing(c.panel),
            })
            .text_size(theme.metrics.ui_text)
            .line_height(theme.metrics.line_height(theme.metrics.ui_text))
            .text_color(if selected { c.accent } else { c.ink })
            .when(selected, |this| this.font_weight(FontWeight::SEMIBOLD))
            .when(disabled, |this| this.opacity(0.45))
            .when(!disabled, |this| {
                this.when(!selected, |this| this.hover(move |style| style.bg(c.hover)))
                    .focusable()
                    .tab_index(0)
                    .focus_visible(move |style| style.bg(c.hover))
                    .active(move |style| style.bg(c.selection))
            })
            .on_key_down(move |event, window, cx| {
                if is_activation_key(event) {
                    cx.stop_propagation();
                    if let Some(select) = &keys {
                        select(window, cx);
                    }
                } else if event.keystroke.key == "delete"
                    && let Some(close) = &delete
                {
                    cx.stop_propagation();
                    close(window, cx);
                }
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pl(px(10.))
                    .pr(px(2.))
                    .child(label),
            );
        if let Some(select) = select {
            let a11y = select.clone();
            element = element
                .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                    window.prevent_default();
                    select(window, cx)
                })
                .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                    a11y(window, cx)
                });
        }
        if let Some(middle) = middle {
            element = element.on_mouse_down(MouseButton::Middle, move |_, window, cx| {
                cx.stop_propagation();
                middle(window, cx);
            });
        }
        if self.closable && !disabled {
            element = element.child(
                div()
                    .id("close")
                    .role(Role::Button)
                    .aria_label("Close tab")
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .w(px(26.))
                    .h_full()
                    .font_weight(FontWeight::NORMAL)
                    .text_color(c.ink)
                    .hover(move |style| style.bg(c.hover))
                    .active(move |style| style.bg(c.selection))
                    .tooltip(tooltip("Close tab"))
                    .on_mouse_down(MouseButton::Left, move |_, window, cx| {
                        cx.stop_propagation();
                        window.prevent_default();
                        if let Some(close) = &close {
                            close(window, cx);
                        }
                    })
                    .child(symbol(glyph::CANCEL, px(10.), cx)),
            );
        }
        element
    }
}
