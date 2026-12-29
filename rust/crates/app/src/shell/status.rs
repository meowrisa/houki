//! The status bar: what the client last said, and how many messages are loaded.

use crate::{
    store::{Store, StoreEvent},
    theme::theme,
};
use gpui::{
    Context, Entity, InteractiveElement as _, IntoElement, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, px,
};

pub struct Status {
    store: Entity<Store>,
    notice: Option<SharedString>,
    _events: Subscription,
}

impl Status {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&store, |this, store, event, cx| match event {
            StoreEvent::LiveStatus => {
                // What the session says now replaces what the window said before.
                if store.read(cx).live().last_notice.is_some() {
                    this.notice = None;
                }
                cx.notify();
            }
            StoreEvent::Tabs | StoreEvent::Settings | StoreEvent::Accounts => cx.notify(),
            StoreEvent::Messages { room, .. }
                if store.read(cx).workspace().current_id() == Some(room) =>
            {
                cx.notify()
            }
            _ => {}
        });
        Self {
            store,
            notice: None,
            _events: events,
        }
    }

    /// Shows a line until something else replaces it (`Tell` in C#).
    pub fn tell(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        cx.notify();
    }

    pub(super) fn notice(&self) -> Option<&str> {
        self.notice.as_deref()
    }

    pub(super) fn clear_notice(&mut self, cx: &mut Context<Self>) {
        self.notice = None;
        cx.notify();
    }
}

pub fn count_label(count: usize) -> String {
    if count == 1 {
        "1 message".into()
    } else {
        format!("{count} messages")
    }
}

impl Render for Status {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let store = self.store.read(cx);
        let count = store
            .workspace()
            .current()
            .filter(|room| !room.is_page())
            .map(|room| count_label(room.messages.len()));
        let (dot_color, default_text) = match store.controller_state() {
            aaacord_session::ControllerState::Live => (c.good, "Connected"),
            aaacord_session::ControllerState::Connecting => (c.idle, "Connecting…"),
            aaacord_session::ControllerState::Reconnecting => (c.idle, "Reconnecting…"),
            aaacord_session::ControllerState::Rejected(r) => (c.danger, r.reason()),
            aaacord_session::ControllerState::Offline if store.workspace().is_demo() => {
                (c.accent, "Local demo")
            }
            aaacord_session::ControllerState::Offline => (c.faint, "Not connected"),
        };
        let live_notice = store
            .live()
            .last_notice
            .as_ref()
            .map(|(text, _)| SharedString::from(text.clone()));
        let text = self
            .notice
            .clone()
            .or(live_notice)
            .unwrap_or_else(|| default_text.into());
        div()
            .id("status-bar")
            .role(Role::Status)
            .aria_label(text.clone())
            .flex()
            .items_center()
            .size_full()
            .px(px(8.))
            .bg(theme(cx).surface(c.bar))
            .border_t_1()
            .border_color(c.line)
            .child(
                div()
                    .flex_none()
                    .ml(px(3.))
                    .mr(px(7.))
                    .size(px(7.))
                    .rounded(px(3.5))
                    .bg(dot_color),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pt(px(1.))
                    .text_size(px(12.))
                    .child(text),
            )
            .child(
                div()
                    .flex_none()
                    .ml(px(12.))
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .children(count.map(SharedString::from)),
            )
    }
}

/// The status bar's fixed height.
pub const HEIGHT: f32 = 23.;
