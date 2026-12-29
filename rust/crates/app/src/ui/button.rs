use crate::{icons::symbol, theme::theme, ui::tooltip};
use gpui::{
    AnyElement, App, ClickEvent, CursorStyle, ElementId, FocusHandle, FontWeight, Hsla,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, RenderOnce, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Toggled, Window, div,
    prelude::FluentBuilder as _, px,
};
use std::rc::Rc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ButtonKind {
    /// Bordered button on the inset color.
    #[default]
    Normal,
    Primary,
    Danger,
    /// Borderless until hovered.
    Flat,
    /// A 30 px icon button using the symbol font.
    Glyph,
}

type Handler = Rc<dyn Fn(&ClickEvent, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Button {
    id: ElementId,
    name: SharedString,
    kind: ButtonKind,
    label: Option<SharedString>,
    glyph: Option<&'static str>,
    content: Option<AnyElement>,
    disabled: bool,
    pressed: Option<bool>,
    width: Option<Pixels>,
    height: Option<Pixels>,
    glyph_size: Pixels,
    compact: bool,
    min_width: Option<Pixels>,
    shrinks: bool,
    text_size: Option<Pixels>,
    padding_x: Option<Pixels>,
    color: Option<Hsla>,
    tooltip: Option<SharedString>,
    focus: Option<FocusHandle>,
    tab_stop: bool,
    on_click: Option<Handler>,
}

impl Button {
    fn base(id: impl Into<ElementId>, name: impl Into<SharedString>, kind: ButtonKind) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            kind,
            label: None,
            glyph: None,
            content: None,
            disabled: false,
            pressed: None,
            width: None,
            height: None,
            glyph_size: px(14.),
            compact: false,
            min_width: None,
            shrinks: false,
            text_size: None,
            padding_x: None,
            color: None,
            tooltip: None,
            focus: None,
            tab_stop: true,
            on_click: None,
        }
    }

    /// A text button. The label is also its accessible name.
    pub fn new(id: impl Into<ElementId>, label: impl Into<SharedString>) -> Self {
        let label = label.into();
        let mut button = Self::base(id, label.clone(), ButtonKind::Normal);
        button.label = Some(label);
        button
    }

    /// An icon button. `name` is read by screen readers and shown as the tooltip.
    pub fn glyph(
        id: impl Into<ElementId>,
        glyph: &'static str,
        name: impl Into<SharedString>,
    ) -> Self {
        let name = name.into();
        let mut button = Self::base(id, name.clone(), ButtonKind::Glyph);
        button.glyph = Some(glyph);
        button.tooltip = Some(name);
        button
    }

    /// An icon button with custom content, such as the vector audio icons.
    pub fn icon(
        id: impl Into<ElementId>,
        content: impl IntoElement,
        name: impl Into<SharedString>,
    ) -> Self {
        let name = name.into();
        let mut button = Self::base(id, name.clone(), ButtonKind::Glyph);
        button.content = Some(content.into_any_element());
        button.tooltip = Some(name);
        button
    }

    pub fn kind(mut self, kind: ButtonKind) -> Self {
        self.kind = kind;
        self
    }
    pub fn primary(self) -> Self {
        self.kind(ButtonKind::Primary)
    }
    pub fn danger(self) -> Self {
        self.kind(ButtonKind::Danger)
    }
    pub fn flat(self) -> Self {
        self.kind(ButtonKind::Flat)
    }
    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }
    /// Marks a toggle button and draws it as held when on.
    pub fn toggled(mut self, on: bool) -> Self {
        self.pressed = Some(on);
        self
    }
    pub fn width(mut self, width: Pixels) -> Self {
        self.width = Some(width);
        self
    }
    pub fn height(mut self, height: Pixels) -> Self {
        self.height = Some(height);
        self
    }
    /// The settings windows' button: 12 px text, 9 px sides, 25 px at least.
    pub fn compact(mut self) -> Self {
        self.compact = true;
        self
    }
    pub fn min_width(mut self, width: Pixels) -> Self {
        self.min_width = Some(width);
        self
    }
    /// Gives way in a row that is too narrow, ending the label in an ellipsis. Say the
    /// whole label in the tooltip.
    pub fn shrinks(mut self) -> Self {
        self.shrinks = true;
        self
    }
    pub fn glyph_size(mut self, size: Pixels) -> Self {
        self.glyph_size = size;
        self
    }
    pub fn text_size(mut self, size: Pixels) -> Self {
        self.text_size = Some(size);
        self
    }
    pub fn padding_x(mut self, padding: Pixels) -> Self {
        self.padding_x = Some(padding);
        self
    }
    /// Overrides the foreground, for example `Danger` on "Leave".
    pub fn color(mut self, color: Hsla) -> Self {
        self.color = Some(color);
        self
    }
    pub fn tooltip(mut self, text: impl Into<SharedString>) -> Self {
        self.tooltip = Some(text.into());
        self
    }
    pub fn focus_handle(mut self, handle: &FocusHandle) -> Self {
        self.focus = Some(handle.clone());
        self
    }
    /// Removes the button from the Tab order (used for window caption buttons).
    pub fn tab_stop(mut self, tab_stop: bool) -> Self {
        self.tab_stop = tab_stop;
        self
    }
    pub fn on_click(
        mut self,
        handler: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    ) -> Self {
        self.on_click = Some(Rc::new(handler));
        self
    }
}

impl RenderOnce for Button {
    fn render(self, _: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let compact = self.compact;
        let c = if compact {
            theme.settings_colors()
        } else {
            theme.accent_colors()
        };
        let clear = Hsla::transparent_black();
        let (background, foreground, border, hover, active, focus_border, focus_bg) =
            match self.kind {
                ButtonKind::Normal => (
                    c.base,
                    c.ink,
                    c.line,
                    c.hover,
                    c.selection,
                    c.accent,
                    c.base,
                ),
                ButtonKind::Primary => (
                    c.accent,
                    theme.on_fill(),
                    c.accent,
                    c.accent_hover,
                    c.accent_pressed,
                    c.ink,
                    c.accent,
                ),
                ButtonKind::Danger => (
                    c.danger,
                    c.base,
                    c.danger,
                    c.danger_hover,
                    c.danger_pressed,
                    c.ink,
                    c.danger,
                ),
                ButtonKind::Flat | ButtonKind::Glyph => {
                    (clear, c.ink, clear, c.hover, c.selection, c.accent, c.hover)
                }
            };
        let boxed = matches!(
            self.kind,
            ButtonKind::Normal | ButtonKind::Primary | ButtonKind::Danger
        );
        let semibold = matches!(self.kind, ButtonKind::Primary | ButtonKind::Danger);
        let held = self.pressed == Some(true);
        let foreground = self.color.unwrap_or(foreground);
        let disabled = self.disabled;
        let text_size = self.text_size.unwrap_or(if compact {
            px(12.)
        } else {
            theme.metrics.ui_text
        });
        let padding = self.padding_x.unwrap_or(match self.kind {
            ButtonKind::Normal => px(if compact { 9. } else { 10. }),
            ButtonKind::Primary | ButtonKind::Danger => px(12.),
            ButtonKind::Flat => px(5.),
            ButtonKind::Glyph => px(0.),
        });
        let on_click = self.on_click.clone();
        let a11y_click = self.on_click.clone();

        let mut element = div()
            .id(self.id)
            .role(Role::Button)
            .aria_label(self.name)
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .px(padding)
            .text_size(text_size)
            .line_height(theme.metrics.line_height(text_size))
            .text_color(foreground)
            .bg(if held { c.selection } else { background })
            .when(boxed, |this| {
                this.min_h(px(if compact { 25. } else { 26. }))
                    .border_1()
                    .border_color(border)
                    .rounded(px(2.))
            })
            .when(semibold, |this| this.font_weight(FontWeight::SEMIBOLD))
            .when(self.kind == ButtonKind::Glyph, |this| {
                this.w(px(30.)).h(px(30.))
            })
            .when_some(self.width, |this, width| this.w(width))
            .when(self.shrinks, |this| {
                this.flex_shrink(1.).min_w_0().overflow_hidden()
            })
            .when_some(self.min_width, |this, width| this.min_w(width))
            .when_some(self.height, |this, height| this.h(height).min_h(height))
            .when_some(self.pressed, |this, on| {
                this.aria_toggled(if on { Toggled::True } else { Toggled::False })
            });

        if disabled {
            element = element.opacity(if boxed { 0.45 } else { 0.32 });
        } else {
            element = element
                .hover(move |style| style.bg(hover))
                .active(move |style| style.bg(active))
                .focus_visible(move |style| {
                    if boxed {
                        style.border_color(focus_border)
                    } else {
                        style.bg(focus_bg)
                    }
                })
                .cursor(CursorStyle::Arrow);
            element = match &self.focus {
                // GPUI reads the tab order of a supplied handle from the handle itself.
                Some(handle) => {
                    element.track_focus(&handle.clone().tab_index(0).tab_stop(self.tab_stop))
                }
                None => element.focusable().tab_index(0).tab_stop(self.tab_stop),
            };
            if let Some(handler) = on_click {
                element = element.on_click(move |event, window, cx| handler(event, window, cx));
            }
            if let Some(handler) = a11y_click {
                element = element
                    .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                        handler(&ClickEvent::default(), window, cx)
                    });
            }
        }
        if let Some(text) = self.tooltip {
            element = element.tooltip(tooltip(text));
        }
        element
            .when_some(self.glyph, |this, code| {
                this.child(symbol(code, self.glyph_size, cx))
            })
            .when_some(self.label, |this, label| {
                if self.shrinks {
                    this.child(div().min_w_0().truncate().child(label))
                } else {
                    this.child(label)
                }
            })
            .when_some(self.content, |this, content| this.child(content))
    }
}
