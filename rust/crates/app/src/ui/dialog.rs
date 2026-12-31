//! A modal dialog drawn over the window, with the compact caption of `RelayWindow.Prompt`.
//! Focus stays inside it until it closes.

use crate::{
    icons::{glyph, symbol},
    theme::theme,
    ui::{Button, ButtonKind, TabBackward, TabForward, text_field},
};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, anchored, deferred, div,
    point, px,
};
use gpui_component::input::InputState;

#[derive(Clone, Debug)]
pub struct DialogButton {
    pub id: SharedString,
    pub label: SharedString,
    pub kind: ButtonKind,
}

impl DialogButton {
    pub fn new(
        id: impl Into<SharedString>,
        label: impl Into<SharedString>,
        kind: ButtonKind,
    ) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            kind,
        }
    }
}

/// Emitted once. `None` means closed without choosing (Escape or the close button).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DialogEvent(pub Option<SharedString>);

/// Builds the confirmation dialog for opening an external HTTP(S) address in the browser.
/// Returns `None` for anything other than a valid `http://` or `https://` URL.
pub fn open_url_dialog(
    address: &str,
    window: &mut Window,
    cx: &mut App,
) -> Option<(Entity<Dialog>, String)> {
    let url = aaacord_content::links::web_link(address)?;
    let buttons = vec![
        DialogButton::new("cancel", "Cancel", ButtonKind::Normal),
        DialogButton::new("open", "Open", ButtonKind::Primary),
    ];
    let question = format!("Open {}?\n\n{url}", url.host_str().unwrap_or_default());
    let dialog = cx.new(|cx| Dialog::new("Open in browser", question, buttons, 1, window, cx));
    Some((dialog, url.into()))
}

pub struct Dialog {
    title: SharedString,
    message: SharedString,
    buttons: Vec<DialogButton>,
    handles: Vec<FocusHandle>,
    focus: FocusHandle,
    restore: Option<FocusHandle>,
    input: Option<Entity<InputState>>,
}

impl EventEmitter<DialogEvent> for Dialog {}

impl Focusable for Dialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl Dialog {
    /// Opens with focus on the button at `default`.
    pub fn new(
        title: impl Into<SharedString>,
        message: impl Into<SharedString>,
        buttons: Vec<DialogButton>,
        default: usize,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let restore = window.focused(cx);
        let handles: Vec<FocusHandle> = buttons.iter().map(|_| cx.focus_handle()).collect();
        let focus = cx.focus_handle();
        window.focus(handles.get(default).unwrap_or(&focus), cx);
        Self {
            title: title.into(),
            message: message.into(),
            buttons,
            handles,
            focus,
            restore,
            input: None,
        }
    }

    /// Adds a text box under the message and puts the caret in it.
    pub fn with_input(
        mut self,
        input: Entity<InputState>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        input.update(cx, |input, cx| input.focus(window, cx));
        self.input = Some(input);
        self
    }

    pub fn button_handle(&self, index: usize) -> Option<&FocusHandle> {
        self.handles.get(index)
    }

    fn finish(
        &mut self,
        choice: Option<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(handle) = &self.restore {
            window.focus(handle, cx);
        }
        cx.emit(DialogEvent(choice));
    }

    /// Tab and Shift+Tab cycle through the dialog's own controls only.
    fn trap(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        // Window focus order wraps, so stepping until focus is back inside finds the next
        // or previous control of the dialog. The bound covers a window with no stops.
        for _ in 0..512 {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
            if self.focus.contains_focused(window, cx) && !self.focus.is_focused(window) {
                return;
            }
        }
        window.focus(&self.focus, cx);
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.finish(None, window, cx);
        }
    }
}

impl Render for Dialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let viewport = window.viewport_size();
        let buttons: Vec<_> = self
            .buttons
            .iter()
            .enumerate()
            .map(|(index, spec)| {
                let id = spec.id.clone();
                Button::new(("dialog-button", index), spec.label.clone())
                    .kind(spec.kind)
                    // A longer label, or larger text, makes the button wider.
                    .min_width(px(78.))
                    .focus_handle(&self.handles[index])
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.finish(Some(id.clone()), window, cx)
                    }))
            })
            .collect();
        let panel = div()
            .id("dialog")
            .role(Role::Dialog)
            .aria_label(self.title.clone())
            // Our own context: `gpui-component` binds Enter in "Dialog", which would stop
            // Enter from pressing the focused button.
            .key_context("AaDialog")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &TabForward, window, cx| this.trap(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &TabBackward, window, cx| this.trap(false, window, cx)),
            )
            .on_key_down(cx.listener(Self::key))
            .flex()
            .flex_col()
            .w(px(400.))
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .shadow_lg()
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .line_height(px(17.))
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(24.))
                    .bg(c.base)
                    .border_b_1()
                    .border_color(c.line)
                    .pl(px(9.))
                    .child(
                        div()
                            .flex_1()
                            .truncate()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .child(
                        div()
                            .id("dialog-close")
                            .role(Role::Button)
                            .aria_label("Close")
                            .flex()
                            .items_center()
                            .justify_center()
                            .w(px(32.))
                            .h_full()
                            .hover(|style| {
                                style
                                    .bg(gpui::rgb(0xC42B1C))
                                    .text_color(gpui::rgb(0xFFFFFF))
                            })
                            .on_click(
                                cx.listener(|this, _, window, cx| this.finish(None, window, cx)),
                            )
                            .child(symbol(glyph::CAPTION_CLOSE, px(10.), cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .px(px(16.))
                    .py(px(14.))
                    .gap(px(14.))
                    .child(
                        div()
                            .id("dialog-message")
                            // Title, field, buttons and margins need the rest of a low window.
                            .max_h(px(300.).min((viewport.height - px(170.)).max(px(60.))))
                            .overflow_y_scroll()
                            .child(self.message.clone()),
                    )
                    .children(
                        self.input
                            .as_ref()
                            .map(|input| text_field(input, self.title.clone(), false, window, cx)),
                    )
                    .child(div().flex().justify_end().gap(px(8.)).children(buttons)),
            );
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("dialog-scrim")
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(viewport.width)
                    .h(viewport.height)
                    .bg(gpui::black().opacity(0.4))
                    .child(panel),
            ),
        )
        .with_priority(1)
    }
}
