//! Pop-out window showing pinned messages for a channel.

use super::header::when;
use crate::{
    art,
    frame::Frame,
    icons::{glyph, symbol},
    messages::spoilers::conceal,
    store::{Store, StoreEvent},
    theme::theme,
    ui::Button,
};
use aaacord_state::Room;
use aaacord_types::{Id, Post};
use chrono::Local;
use gpui::{
    Context, Entity, EventEmitter, FocusHandle, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use std::sync::Arc;

pub enum PinnedEvent {
    Jump { room: Id, message: Id },
    Unpin { room: Id, message: Id },
}

pub struct PinnedWindow {
    store: Entity<Store>,
    room: Id,
    focus: FocusHandle,
    active: Option<bool>,
    _events: Subscription,
}

impl EventEmitter<PinnedEvent> for PinnedWindow {}

/// Body text for a pinned message card, masking spoilers unless reveal-all is enabled.
pub(super) fn card_body(post: &Post, reveal_all: bool) -> String {
    let trimmed = post.text.trim();
    if trimmed.is_empty() {
        if !post.attachments.is_empty() || post.landscape {
            return "Attachment".into();
        }
        if !post.stickers.is_empty() {
            return "Sticker".into();
        }
        return "Message".into();
    }
    let text = if reveal_all {
        trimmed.to_string()
    } else {
        conceal(trimmed)
    };
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(600).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

/// Ordered, non-deleted pins for `room` combining cached server pins with loaded messages.
pub(super) fn collected_pins(
    room: &Room,
    cached: Option<&[Arc<Post>]>,
    has_more: bool,
    is_demo: bool,
) -> Vec<Arc<Post>> {
    let loaded: Vec<Arc<Post>> = room
        .messages
        .iter()
        .filter(|post| post.pinned && !post.deleted)
        .cloned()
        .collect();
    let mut result = if is_demo {
        loaded
    } else if let Some(fetched) = cached {
        let mut merged = Vec::with_capacity(fetched.len());
        for pin in fetched {
            if pin.deleted {
                continue;
            }
            if let Some(current) = room.messages.iter().find(|p| p.id == pin.id) {
                if !current.deleted {
                    if current.pinned {
                        merged.push(current.clone());
                    } else {
                        let mut copy = (**current).clone();
                        copy.pinned = true;
                        merged.push(Arc::new(copy));
                    }
                }
            } else {
                merged.push(pin.clone());
            }
        }
        if has_more {
            for post in loaded {
                if !merged.iter().any(|existing| existing.id == post.id) {
                    merged.push(post);
                }
            }
        }
        merged
    } else {
        loaded
    };
    result.sort_by(|a, b| b.at.cmp(&a.at).then_with(|| b.id.cmp(&a.id)));
    result
}

impl PinnedWindow {
    pub fn new(
        store: Entity<Store>,
        room: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let events = cx.subscribe(&store, |this, _, event, cx| match event {
            StoreEvent::Messages { room, .. } | StoreEvent::Pins(room) if *room == this.room => {
                cx.notify();
            }
            StoreEvent::Settings | StoreEvent::Tabs | StoreEvent::LiveStatus => cx.notify(),
            _ => {}
        });
        let this = Self {
            store,
            room,
            focus,
            active: None,
            _events: events,
        };
        this.request_refresh(cx);
        this
    }

    pub fn room(&self) -> &Id {
        &self.room
    }

    pub fn assume_active(&mut self, active: bool) {
        self.active = Some(active);
    }

    pub fn set_room(&mut self, room: Id, cx: &mut Context<Self>) {
        if self.room != room {
            self.room = room;
            self.request_refresh(cx);
            cx.notify();
        } else {
            self.request_refresh(cx);
        }
    }

    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.request_refresh(cx);
        cx.notify();
    }

    pub fn load_more(&mut self, cx: &mut Context<Self>) {
        let (room, before) = {
            let store = self.store.read(cx);
            let Some(cache) = store.live().pins.get(&self.room) else {
                return;
            };
            if cache.loading {
                return;
            }
            let Some(before) = cache.before.clone() else {
                return;
            };
            (self.room.clone(), before)
        };
        self.store.update(cx, |store, cx| {
            store.live_load_pins(&room, Some(before), cx);
        });
    }

    fn request_refresh(&self, cx: &mut Context<Self>) {
        let room = self.room.clone();
        self.store.update(cx, |store, cx| {
            if !store.is_offline() {
                store.live_load_pins(&room, None, cx);
            }
        });
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if !event.keystroke.modifiers.modified() && event.keystroke.key == "escape" {
            cx.stop_propagation();
            window.remove_window();
        }
    }
}

impl Render for PinnedWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let now = Local::now();
        let (
            title,
            channel_label,
            count_label,
            status_text,
            is_error,
            loading,
            has_more,
            can_unpin,
            pins,
        ) = {
            let store = self.store.read(cx);
            let settings = store.settings();
            let is_demo = store.workspace().is_demo();
            let room = store.room(&self.room);
            let label = room
                .map(|r| r.label().to_string())
                .unwrap_or_else(|| "Channel".into());
            let title: SharedString = if settings.hide_title {
                "Pinned messages - Houki".into()
            } else {
                format!("Pinned messages — {label} - Houki").into()
            };
            let cache = store.live().pins.get(&self.room);
            let loading = cache.is_some_and(|cache| cache.loading);
            let error = cache.and_then(|cache| cache.error.clone());
            let has_more = cache.is_some_and(|cache| cache.before.is_some());
            let can_unpin = is_demo || room.is_some_and(|r| r.channel.access.pin);
            let pins = room
                .map(|room| {
                    collected_pins(room, cache.map(|c| c.posts.as_slice()), has_more, is_demo)
                })
                .unwrap_or_default();
            let count_label: SharedString = if loading && pins.is_empty() {
                "Loading…".into()
            } else if pins.is_empty() {
                "No pinned messages".into()
            } else if pins.len() == 1 && !has_more {
                "1 pinned message".into()
            } else {
                format!(
                    "{}{} pinned messages",
                    pins.len(),
                    if has_more { "+" } else { "" }
                )
                .into()
            };
            let (status_text, is_error) = if let Some(err) = error {
                (SharedString::from(err), true)
            } else if loading && !pins.is_empty() {
                ("Refreshing…".into(), false)
            } else {
                (SharedString::default(), false)
            };
            let rows: Vec<_> = pins
                .into_iter()
                .map(|post| {
                    (
                        post.id.clone(),
                        post.nickname.as_ref().unwrap_or(&post.author).to_string(),
                        when(post.at.with_timezone(&Local), now, settings.clock24),
                        card_body(&post, settings.reveal_all_spoilers),
                    )
                })
                .collect();
            (
                title,
                SharedString::from(label),
                count_label,
                status_text,
                is_error,
                loading,
                has_more,
                can_unpin,
                rows,
            )
        };

        let room_id = self.room.clone();
        let top = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(8.))
            .px(px(12.))
            .py(px(8.))
            .bg(c.bar)
            .border_b_1()
            .border_color(c.line)
            .child(symbol(glyph::PIN, px(13.), cx).text_color(c.accent))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.ink)
                            .child(channel_label),
                    )
                    .child(
                        div()
                            .text_size(px(11.5))
                            .text_color(c.faint)
                            .child(count_label),
                    ),
            )
            .child(
                Button::glyph("pinned-refresh", glyph::REFRESH, "Refresh pinned messages")
                    .height(px(26.))
                    .disabled(loading)
                    .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
            );

        let notice = (!status_text.is_empty()).then(|| {
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .px(px(12.))
                .py(px(6.))
                .bg(c.base)
                .border_b_1()
                .border_color(c.line)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(12.))
                        .text_color(if is_error { c.danger } else { c.faint })
                        .child(status_text),
                )
                .when(is_error, |this| {
                    this.child(
                        Button::new("pinned-retry", "Retry")
                            .flat()
                            .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                    )
                })
        });

        let empty = pins.is_empty() && !loading && !is_error;
        let cards = pins
            .into_iter()
            .enumerate()
            .map(|(at, (msg_id, author, time, body))| {
                let jump_room = room_id.clone();
                let jump_msg = msg_id.clone();
                let key_room = room_id.clone();
                let key_msg = msg_id.clone();
                let btn_room = room_id.clone();
                let btn_msg = msg_id.clone();
                let unpin_room = room_id.clone();
                let unpin_msg = msg_id;
                div()
                    .id(("pinned-card", at))
                    .role(Role::Button)
                    .aria_label(SharedString::from(format!("{author}, {time}: {body}")))
                    .focusable()
                    .tab_index(0)
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(4.))
                    .p(px(10.))
                    .bg(c.base)
                    .border_1()
                    .border_color(c.line)
                    .rounded(px(3.))
                    .cursor_pointer()
                    .hover(move |style| style.bg(c.hover))
                    .focus_visible(move |style| style.bg(c.hover))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .flex()
                                    .items_baseline()
                                    .gap(px(8.))
                                    .child(
                                        div()
                                            .truncate()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c.ink)
                                            .child(author),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_size(px(11.5))
                                            .text_color(c.faint)
                                            .child(time),
                                    ),
                            )
                            .child(
                                Button::new(("pinned-jump", at), "Jump")
                                    .flat()
                                    .color(c.accent)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.stop_propagation();
                                        cx.emit(PinnedEvent::Jump {
                                            room: btn_room.clone(),
                                            message: btn_msg.clone(),
                                        });
                                    })),
                            )
                            .when(can_unpin, |this| {
                                this.child(
                                    Button::new(("pinned-unpin", at), "Unpin")
                                        .flat()
                                        .color(c.faint)
                                        .on_click(cx.listener(move |_, _, _, cx| {
                                            cx.stop_propagation();
                                            cx.emit(PinnedEvent::Unpin {
                                                room: unpin_room.clone(),
                                                message: unpin_msg.clone(),
                                            });
                                        })),
                                )
                            }),
                    )
                    .child(
                        div()
                            .text_color(c.ink)
                            .text_size(theme.metrics.ui_text)
                            .child(body),
                    )
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(PinnedEvent::Jump {
                            room: jump_room.clone(),
                            message: jump_msg.clone(),
                        });
                    }))
                    .on_key_down(cx.listener(move |_, event, _, cx| {
                        if crate::ui::is_activation_key(event) {
                            cx.stop_propagation();
                            cx.emit(PinnedEvent::Jump {
                                room: key_room.clone(),
                                message: key_msg.clone(),
                            });
                        }
                    }))
            });

        let list = div()
            .id("pinned-window-list")
            .role(Role::List)
            .aria_label("Pinned messages")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .p(px(10.))
            .gap(px(8.))
            .when(empty, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_1()
                        .items_center()
                        .justify_center()
                        .py(px(24.))
                        .text_color(c.faint)
                        .child("No pinned messages in this channel."),
                )
            })
            .children(cards)
            .when(has_more && !loading, |this| {
                this.child(
                    div().flex().justify_center().pt(px(2.)).child(
                        Button::new("pinned-load-more", "Load more")
                            .flat()
                            .on_click(cx.listener(|this, _, _, cx| this.load_more(cx))),
                    ),
                )
            });

        let body = div()
            .id("pinned-window")
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .child(top)
            .children(notice)
            .child(list);

        let scale = window.scale_factor();
        let mut frame =
            Frame::new(title, &self.focus, body).icon(art::icon(cx, (16. * scale).round() as u32));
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
    use aaacord_types::{Channel, RoomKind};
    use chrono::Utc;

    fn post(id: &str, text: &str, pinned: bool, secs: i64) -> Arc<Post> {
        let mut p = Post::new(
            id,
            "1",
            "Mika",
            text,
            Utc::now() + chrono::Duration::seconds(secs),
        );
        p.pinned = pinned;
        Arc::new(p)
    }

    #[test]
    fn collects_and_sorts_demo_and_live_pins_newest_first() {
        let mut room = Room::new(Channel::new("r", "general", RoomKind::Text));
        let mut deleted = (*post("2", "deleted", true, 20)).clone();
        deleted.deleted = true;
        room.messages = vec![
            post("1", "older", true, 10),
            Arc::new(deleted),
            post("3", "plain", false, 30),
            post("4", "newer", true, 40),
        ];
        let ids: Vec<String> = collected_pins(&room, None, false, true)
            .into_iter()
            .map(|p| p.id.to_string())
            .collect();
        assert_eq!(ids, ["4", "1"]);

        // Server cache merges with live local edits and ignores deleted posts.
        let cached = vec![post("5", "remote", true, 50), post("2", "stale", true, 20)];
        let ids: Vec<String> = collected_pins(&room, Some(&cached), true, false)
            .into_iter()
            .map(|p| p.id.to_string())
            .collect();
        assert_eq!(ids, ["5", "4", "1"]);
    }

    #[test]
    fn card_body_masks_spoilers_unless_revealed() {
        let p = post("1", "hello ||secret|| world", true, 0);
        assert!(!card_body(&p, false).contains("secret"));
        assert!(card_body(&p, true).contains("secret"));
    }
}
