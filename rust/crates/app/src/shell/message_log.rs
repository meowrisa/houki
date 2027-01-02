//! Pop-out window showing session message edits and deletions.

use crate::{
    art,
    frame::Frame,
    store::{Store, StoreEvent},
    theme::theme,
    ui::Button,
};
use aaacord_state::settings::MessageLogRetention;
use gpui::{
    Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};

pub struct MessageLogWindow {
    store: Entity<Store>,
    focus: FocusHandle,
    active: Option<bool>,
    _events: Subscription,
}

impl MessageLogWindow {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let events = cx.subscribe(&store, |_, _, event, cx| {
            if matches!(event, StoreEvent::MessageLog | StoreEvent::Settings) {
                cx.notify();
            }
        });
        Self {
            store,
            focus,
            active: None,
            _events: events,
        }
    }

    pub fn assume_active(&mut self, active: bool) {
        self.active = Some(active);
    }

    pub fn clear(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.clear_message_log(cx);
        });
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !event.keystroke.modifiers.modified() && event.keystroke.key == "escape" {
            cx.stop_propagation();
            window.remove_window();
        }
    }
}

impl Render for MessageLogWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let retention = self.store.read(cx).settings().message_log_retention;
        let entries: Vec<SharedString> = self
            .store
            .read(cx)
            .message_log()
            .iter()
            .cloned()
            .map(SharedString::from)
            .collect();
        let empty = entries.is_empty();
        let subtitle = match retention {
            MessageLogRetention::OnClose => {
                "Edits and deletions seen during this session (clears on close)"
            }
            MessageLogRetention::Days3 => "Edits and deletions kept for 3 days",
            MessageLogRetention::Days7 => "Edits and deletions kept for 7 days",
            MessageLogRetention::Month1 => "Edits and deletions kept for 1 month",
            MessageLogRetention::Never => "Edits and deletions kept until cleared",
        };

        let header = div()
            .flex_none()
            .px(px(4.))
            .pt(px(2.))
            .pb(px(8.))
            .text_size(theme.metrics.ui_text)
            .text_color(c.faint)
            .child(subtitle);

        let rows = entries.into_iter().enumerate().map(|(index, entry)| {
            div()
                .id(("message-log-entry", index))
                .role(Role::ListItem)
                .flex_none()
                .w_full()
                .min_w_0()
                .px(px(6.))
                .py(px(5.))
                .border_b_1()
                .border_color(c.line)
                .text_size(theme.metrics.ui_text)
                .text_color(c.ink)
                .child(entry)
        });

        let list = div()
            .id("message-log-list")
            .role(Role::List)
            .aria_label("Logged message edits and deletions")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .min_w_0()
            .overflow_y_scroll()
            .bg(c.base)
            .border_1()
            .border_color(c.line)
            .rounded(px(3.))
            .when(empty, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .p(px(16.))
                        .text_color(c.faint)
                        .child("No edits or deletions logged yet."),
                )
            })
            .children(rows);

        let footer = div().flex().flex_none().justify_end().pt(px(8.)).child(
            Button::new("message-log-clear", "Clear history")
                .height(px(26.))
                .disabled(empty)
                .on_click(cx.listener(|this, _, _, cx| this.clear(cx))),
        );

        let body = div()
            .id("message-log-window")
            .flex()
            .flex_col()
            .size_full()
            .p(px(10.))
            .bg(c.panel)
            .child(header)
            .child(list)
            .child(footer);

        let scale = window.scale_factor();
        let mut frame = Frame::new("Message log - Houki", &self.focus, body)
            .icon(art::icon(cx, (16. * scale).round() as u32));
        if let Some(active) = self.active {
            frame = frame.active(active);
        }
        div()
            .size_full()
            .on_key_down(cx.listener(Self::key))
            .child(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_state::Settings;
    use aaacord_types::Post;
    use chrono::Utc;
    use gpui::{AppContext as _, TestAppContext};

    #[gpui::test]
    fn message_log_window_tracks_store_and_clears_history(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::install(cx, Default::default(), false);
            crate::ui::init(cx);
        });
        let settings = Settings {
            message_log: true,
            ..Default::default()
        };
        let store = cx.new(|_| Store::demo(settings, None));
        let given = store.clone();
        let (log, cx) = cx.add_window_view(|window, cx| MessageLogWindow::new(given, window, cx));

        assert!(store.read_with(cx, |s, _| s.message_log().is_empty()));
        store.update(cx, |store, cx| {
            let before = Post::new("m1", "u1", "Mika", "original text", Utc::now());
            store.record_message_change("#general", &before, Some("edited text"), false, cx);
        });
        cx.run_until_parked();
        assert_eq!(store.read_with(cx, |s, _| s.message_log().len()), 1);

        log.update(cx, |view, cx| view.clear(cx));
        cx.run_until_parked();
        assert!(store.read_with(cx, |s, _| s.message_log().is_empty()));
    }

    #[gpui::test]
    fn escape_closes_message_log_window(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::install(cx, Default::default(), false);
            crate::ui::init(cx);
        });
        let store = cx.new(|_| Store::demo(Settings::default(), None));
        let (_, cx) = cx.add_window_view(|window, cx| MessageLogWindow::new(store, window, cx));
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(gpui::Keystroke::parse("escape").expect("escape"), cx);
        });
        cx.run_until_parked();
        assert!(std::ops::DerefMut::deref_mut(&mut *cx).update(|cx| cx.windows().is_empty()));
    }
}
