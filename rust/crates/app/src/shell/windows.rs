//! The root view of the shell's other windows: the mixer, Go Live, a watched stream and
//! Preferences. Each gets the same push to talk, voice shortcuts and focus reporting as
//! the main window.

use super::{Shell, keys};
use crate::frame::Frame;
use aaacord_state::shortcuts::{Action, Command};
use gpui::{
    AnyView, Context, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent,
    ParentElement as _, Render, SharedString, Styled as _, Subscription, WeakEntity, Window, div,
    prelude::FluentBuilder as _,
};

pub(super) struct Hosted {
    shell: WeakEntity<Shell>,
    content: Option<AnyView>,
    /// `None` when the content draws its own frame.
    title: Option<SharedString>,
    focus: FocusHandle,
    escape_closes: bool,
    held: keys::Held,
    voice_held: keys::Held,
    _subscriptions: [Subscription; 2],
}

impl Hosted {
    pub(super) fn new(
        shell: WeakEntity<Shell>,
        title: Option<SharedString>,
        escape_closes: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            this.report(window, cx);
        });
        // A focused element that goes takes the focus along, and Escape would then reach
        // nobody. The content hears of it later, and may take the focus itself.
        let lost = cx.on_focus_lost(window, |this, window, cx| window.focus(&this.focus, cx));
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut this = Self {
            shell,
            content: None,
            title,
            focus,
            escape_closes,
            held: keys::Held::default(),
            voice_held: keys::Held::default(),
            _subscriptions: [activation, lost],
        };
        this.report(window, cx);
        this
    }

    fn report(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (id, active) = (
            window.window_handle().window_id(),
            window.is_window_active(),
        );
        if !active {
            self.held.clear();
            self.voice_held.clear();
        }
        let _ = self
            .shell
            .update(cx, |shell, cx| shell.window_focus(id, active, cx));
    }

    pub(super) fn set_content(&mut self, content: AnyView, cx: &mut Context<Self>) {
        self.content = Some(content);
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        if self.escape_closes && stroke.key == "escape" && !stroke.modifiers.modified() {
            cx.stop_propagation();
            window.remove_window();
            return;
        }
        let typing = window
            .context_stack()
            .iter()
            .any(|context| context.contains("Input"));
        let shell = self.shell.clone();
        let _ = shell.update(cx, |shell, cx| {
            let command = self
                .held
                .press(shell.store().read(cx).settings(), stroke, typing);
            if let Some(Command::Run(
                action @ (Action::MuteVoice
                | Action::DeafenVoice
                | Action::ShareScreen
                | Action::CallDetails),
            )) = command
            {
                cx.stop_propagation();
                window.prevent_default();
                if !event.is_held {
                    shell.voice_action(action, cx);
                }
            }
        });
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.held.release(&event.keystroke);
    }
}

impl Render for Hosted {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let body = div().size_full().children(self.content.clone());
        let root = div()
            .size_full()
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let used = this
                    .shell
                    .update(cx, |shell, cx| shell.talk_down(event, cx));
                if used.unwrap_or_default() {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                let typing = window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("Input"));
                let shell = this.shell.clone();
                let matched = shell.update(cx, |shell, cx| {
                    if shell.capturing_key(cx) {
                        return None;
                    }
                    let action = this.voice_held.press_voice(
                        shell.store().read(cx).settings(),
                        &event.keystroke,
                        typing,
                    )?;
                    if !event.is_held && !shell.hotkeys.has_backend() {
                        shell.voice_action(action, cx);
                    }
                    Some(())
                });
                if matched.ok().flatten().is_some() {
                    cx.stop_propagation();
                    window.prevent_default();
                }
            }))
            .capture_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                this.voice_held.release(&event.keystroke);
                let _ = this
                    .shell
                    .update(cx, |shell, cx| shell.talk_up(&event.keystroke.key, cx));
            }))
            .on_modifiers_changed(cx.listener(|this, _, _, cx| {
                let _ = this.shell.update(cx, |shell, cx| shell.talk_modifiers(cx));
            }))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up));
        root.map(|root| match self.title.clone() {
            Some(title) => root.child(Frame::new(title, &self.focus, body)),
            None => root.child(body),
        })
    }
}
