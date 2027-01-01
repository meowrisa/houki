use crate::{
    icons::{Vector, vector},
    theme::theme,
};
use gpui::{
    Context, EventEmitter, FocusHandle, Focusable, Hsla, InteractiveElement as _, IntoElement,
    KeyDownEvent, MouseButton, ParentElement as _, Pixels, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, anchored, deferred, div,
    prelude::FluentBuilder as _, px,
};

/// The user picked a different entry.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DropdownEvent(pub usize);

/// A closed list of choices (`ComboBox`).
pub struct Dropdown {
    name: SharedString,
    items: Vec<SharedString>,
    selected: usize,
    highlighted: usize,
    open: bool,
    disabled: bool,
    width: Pixels,
    fill: bool,
    /// The settings windows' size: 12 px text, content at the left.
    compact: bool,
    /// Colour chips drawn before each item, as the theme list shows.
    swatches: Vec<Vec<Hsla>>,
    scroll: ScrollHandle,
    focus: FocusHandle,
}

impl EventEmitter<DropdownEvent> for Dropdown {}

impl Focusable for Dropdown {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dropdown {
    pub fn new(
        name: impl Into<SharedString>,
        items: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
        cx: &mut Context<Self>,
    ) -> Self {
        let items: Vec<SharedString> = items.into_iter().map(Into::into).collect();
        let selected = selected.min(items.len().saturating_sub(1));
        Self {
            name: name.into(),
            items,
            selected,
            highlighted: selected,
            open: false,
            disabled: false,
            width: px(164.),
            fill: false,
            compact: false,
            swatches: Vec::new(),
            scroll: ScrollHandle::new(),
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
        }
    }
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = width;
        self
    }
    /// Stretches the closed box to its container; `width` then sizes only the open list.
    pub fn fill(mut self) -> Self {
        self.fill = true;
        self
    }
    /// One row of colour chips per item, centred with the label (at the left when compact).
    pub fn swatches(mut self, swatches: Vec<Vec<Hsla>>) -> Self {
        self.swatches = swatches;
        self
    }
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self.focus = self.focus.clone().tab_stop(!disabled);
        self
    }
    /// Replaces the entries without closing an open list. The highlight stays on its entry.
    pub fn set_items(
        &mut self,
        items: impl IntoIterator<Item = impl Into<SharedString>>,
        selected: usize,
        cx: &mut Context<Self>,
    ) {
        let marked = self.items.get(self.highlighted).cloned();
        self.items = items.into_iter().map(Into::into).collect();
        self.selected = selected.min(self.items.len().saturating_sub(1));
        self.highlighted = marked
            .and_then(|marked| self.items.iter().position(|item| *item == marked))
            .unwrap_or(self.selected);
        cx.notify();
    }
    pub fn item(&self, index: usize) -> Option<&SharedString> {
        self.items.get(index)
    }
    pub fn selected(&self) -> usize {
        self.selected
    }
    pub fn is_open(&self) -> bool {
        self.open
    }
    pub fn set_open(&mut self, open: bool, cx: &mut Context<Self>) {
        let open = open && !self.disabled && !self.items.is_empty();
        if open != self.open {
            self.open = open;
            self.highlight(self.selected, cx);
        }
    }

    /// The highlighted option, and whether all of it shows in the open list.
    #[cfg(test)]
    pub(crate) fn highlighted_in_view(&self) -> (usize, bool) {
        let list = self.scroll.bounds();
        let row = self
            .scroll
            .bounds_for_item(self.highlighted)
            .expect("a row that was drawn");
        let top = row.top() + self.scroll.offset().y;
        let shown = top >= list.top() && top + row.size.height <= list.bottom();
        (self.highlighted, shown)
    }

    /// Marks an option from the keyboard and brings it into view.
    fn highlight(&mut self, index: usize, cx: &mut Context<Self>) {
        self.highlighted = index;
        self.scroll.scroll_to_item(index);
        cx.notify();
    }

    fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.items.len() && index != self.selected {
            self.selected = index;
            cx.emit(DropdownEvent(index));
        }
        self.open = false;
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.disabled || self.items.is_empty() {
            return;
        }
        let last = self.items.len() - 1;
        let handled = match event.keystroke.key.as_str() {
            "enter" | "space" => {
                if self.open {
                    self.choose(self.highlighted, cx);
                } else {
                    self.set_open(true, cx);
                }
                true
            }
            "escape" if self.open => {
                self.set_open(false, cx);
                true
            }
            key @ ("up" | "down" | "home" | "end") => {
                let current = if self.open {
                    self.highlighted
                } else {
                    self.selected
                };
                let next = match key {
                    "up" => current.saturating_sub(1),
                    "down" => (current + 1).min(last),
                    "home" => 0,
                    _ => last,
                };
                if self.open {
                    self.highlight(next, cx);
                } else {
                    self.choose(next, cx);
                }
                true
            }
            "tab" => {
                self.set_open(false, cx);
                false
            }
            _ => false,
        };
        if handled {
            cx.stop_propagation();
        }
    }
}

fn chips(colors: &[Hsla], line: Hsla) -> gpui::Div {
    div()
        .flex()
        .flex_none()
        .children(colors.iter().map(|color| {
            div()
                .w(px(12.))
                .h(px(14.))
                .border_1()
                .border_color(line)
                .bg(*color)
        }))
}

impl Render for Dropdown {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = if self.compact {
            theme.settings_colors()
        } else {
            theme.colors
        };
        let text = if self.compact {
            px(12.)
        } else {
            theme.metrics.ui_text
        };
        let focused = self.focus.is_focused(window) && window.last_input_was_keyboard();
        let current = self.items.get(self.selected).cloned().unwrap_or_default();
        let mut face = div()
            .id("face")
            .role(Role::ComboBox)
            .aria_label(self.name.clone())
            .aria_value(current.clone())
            .aria_expanded(self.open)
            .flex()
            .items_center()
            .h(px(26.))
            .w_full()
            .pl(px(if self.compact { 6. } else { 7. }))
            .bg(c.base)
            .border_1()
            .border_color(if self.open || focused {
                c.accent
            } else {
                c.line
            })
            .rounded(px(2.))
            .map(|face| match self.swatches.get(self.selected) {
                Some(colors) => face.child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .flex()
                        .when(!self.compact, |row| row.justify_center())
                        .items_center()
                        .gap(px(10.))
                        .child(chips(colors, c.line))
                        .child(div().truncate().child(current.clone())),
                ),
                None => face.child(div().flex_1().truncate().child(current.clone())),
            })
            .child(
                div()
                    .flex_none()
                    .w(px(if self.compact { 18. } else { 22. }))
                    .flex()
                    .justify_center()
                    .child(vector(Vector::DropdownArrow, px(10.), px(6.), c.faint)),
            );
        if self.disabled {
            face = face.opacity(0.45);
        } else {
            face = face
                .track_focus(&self.focus)
                .hover(move |style| style.border_color(c.accent))
                .active(move |style| style.bg(c.hover))
                .on_key_down(cx.listener(Self::key))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, window, cx| {
                        window.focus(&this.focus, cx);
                        this.set_open(!this.open, cx);
                    }),
                )
                .on_a11y_action(gpui::AccessibleAction::Click, {
                    let entity = cx.entity();
                    move |_, _, cx| {
                        entity.update(cx, |this, cx| this.set_open(!this.open, cx));
                    }
                });
        }

        div()
            .flex_none()
            .map(|this| {
                if self.fill {
                    this.w_full()
                } else {
                    this.w(self.width)
                }
            })
            .relative()
            .text_size(text)
            .text_color(c.ink)
            .child(face)
            .when(self.open, |this| {
                let rows = self.items.iter().enumerate().map(|(index, label)| {
                    div()
                        .id(("option", index))
                        .role(Role::ListBoxOption)
                        .aria_label(label.clone())
                        .aria_selected(index == self.selected)
                        .flex()
                        .items_center()
                        // Rows keep their height and the list scrolls.
                        .flex_none()
                        .min_h(px(24.))
                        .px(px(7.))
                        .rounded(px(2.))
                        .when(index == self.selected, |row| row.bg(c.selection))
                        .when(index == self.highlighted && index != self.selected, |row| {
                            row.bg(c.hover)
                        })
                        .on_mouse_move(cx.listener(move |this, _, _, cx| {
                            if this.highlighted != index {
                                this.highlighted = index;
                                cx.notify();
                            }
                        }))
                        .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
                        .gap(px(10.))
                        .children(self.swatches.get(index).map(|colors| chips(colors, c.line)))
                        .child(label.clone())
                });
                this.child(
                    div().absolute().left_0().top(px(28.)).child(
                        deferred(
                            anchored().snap_to_window_with_margin(px(4.)).child(
                                div()
                                    .id("options")
                                    .role(Role::ListBox)
                                    .aria_label(self.name.clone())
                                    .occlude()
                                    .flex()
                                    .flex_col()
                                    .w(self.width)
                                    .max_h(px(300.))
                                    .overflow_y_scroll()
                                    .track_scroll(&self.scroll)
                                    .p(px(2.))
                                    .bg(c.bar)
                                    .border_1()
                                    .border_color(c.line)
                                    .font_family(theme.fonts.ui.clone())
                                    .text_size(text)
                                    .text_color(c.ink)
                                    .on_mouse_down_out(
                                        cx.listener(|this, _, _, cx| this.set_open(false, cx)),
                                    )
                                    .children(rows),
                            ),
                        )
                        .with_priority(2),
                    ),
                )
            })
    }
}
