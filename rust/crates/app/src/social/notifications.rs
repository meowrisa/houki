//! Notifications / Activity & Bookmarks panel.

use crate::{
    icons::{glyph, symbol},
    social::{
        emoji_text::{Who, avatar_with_status, emoji_inline},
        model::{NotificationEntry, NotificationKind, NotificationsModel, NotificationsTab},
    },
    theme::theme,
    ui::{Button, Checkbox, ScrollSource, Scrollbar},
};
use aaacord_types::Id;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Escape, Input, InputEvent, InputState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotificationPrefKey {
    ServerMessages,
    DirectMessages,
    Everyone,
    Roles,
    Mentions,
    NotifyWhenFocused,
    TrayNotify,
    Sound,
    Popup,
    Flash,
    SilenceAll,
    ShowPreview,
    FavoritesOnly,
    /// The filter of the lists, not of the alerts.
    ListFavoritesOnly,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotificationsEvent {
    Jump {
        room: Id,
        message: Id,
    },
    RemoveItem {
        room: Id,
        message: Id,
        kind: NotificationKind,
    },
    Clear(NotificationsTab),
    Refresh,
    TabChanged(NotificationsTab),
    TogglePref(NotificationPrefKey, bool),
}

pub struct NotificationsView {
    model: NotificationsModel,
    tab: NotificationsTab,
    search: Entity<InputState>,
    scroll: ScrollHandle,
    _subscription: Subscription,
}

impl EventEmitter<NotificationsEvent> for NotificationsView {}

impl NotificationsView {
    pub fn new(model: NotificationsModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter notifications"));
        let subscription = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            model,
            tab: NotificationsTab::default(),
            search,
            scroll: ScrollHandle::new(),
            _subscription: subscription,
        }
    }

    pub fn model(&self) -> &NotificationsModel {
        &self.model
    }

    pub fn set_model(&mut self, model: NotificationsModel, cx: &mut Context<Self>) {
        self.model = model;
        cx.notify();
    }

    pub fn tab(&self) -> NotificationsTab {
        self.tab
    }

    pub fn set_tab(&mut self, tab: NotificationsTab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.model.notice = None;
        self.model.notice_error = false;
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.emit(NotificationsEvent::TabChanged(tab));
        cx.notify();
    }

    pub fn set_search(&mut self, query: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = query.to_string();
        self.search
            .update(cx, |input, cx| input.set_value(text, window, cx));
        cx.notify();
    }

    pub fn search_text(&self, cx: &gpui::App) -> SharedString {
        self.search.read(cx).value()
    }

    fn note(&self, text: impl Into<SharedString>, cx: &gpui::App) -> AnyElement {
        div()
            .px(px(2.))
            .py(px(4.))
            .text_size(px(12.5))
            .text_color(theme(cx).colors.faint)
            .child(text.into())
            .into_any_element()
    }

    fn notification_row(
        &self,
        idx: usize,
        entry: &NotificationEntry,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme_snap = theme(cx).clone();
        let c = theme_snap.colors;
        let round = theme_snap.metrics.round_avatars;
        let title_color = if entry.kind.is_highlighted() {
            c.accent
        } else {
            c.ink
        };
        let title: SharedString = entry.title().into();
        let preview = entry.preview();
        let timestamp: SharedString = entry.timestamp().into();
        let jump_room = entry.room.clone();
        let jump_msg = entry.message.clone();
        let remove_room = entry.room.clone();
        let remove_msg = entry.message.clone();
        let remove_kind = entry.kind;

        let avatar = (!entry.author.is_empty()).then(|| {
            let who = Who {
                account: &entry.author,
                name: &entry.author,
                face: entry.face.as_ref(),
            };
            avatar_with_status(who, 30., round, None, c.panel, cx)
        });

        let preview_line = emoji_inline(&preview, px(12.), c.faint, cx);
        let right = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(4.))
            .ml(px(8.))
            .when(!timestamp.is_empty(), |this| {
                this.child(
                    div()
                        .text_size(px(11.))
                        .text_color(c.faint)
                        .whitespace_nowrap()
                        .child(timestamp),
                )
            })
            .child(
                Button::glyph(
                    SharedString::from(format!("notif-remove-{idx}-{}", entry.message)),
                    glyph::CANCEL,
                    format!("Remove {} {}", entry.kind.label(), entry.message),
                )
                .width(px(20.))
                .height(px(20.))
                .glyph_size(px(9.))
                .color(c.faint)
                .on_click(cx.listener(move |_, _, _, cx| {
                    cx.stop_propagation();
                    cx.emit(NotificationsEvent::RemoveItem {
                        room: remove_room.clone(),
                        message: remove_msg.clone(),
                        kind: remove_kind,
                    });
                })),
            );

        div()
            .id(SharedString::from(format!(
                "notif-row-{idx}-{}",
                entry.message
            )))
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!(
                "{} notification {}",
                entry.kind.label(),
                entry.title()
            )))
            .flex()
            .items_start()
            .w_full()
            .px(px(2.))
            .py(px(7.))
            .border_b_1()
            .border_color(c.line)
            .cursor_pointer()
            .hover(move |style| style.bg(c.hover))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(NotificationsEvent::Jump {
                    room: jump_room.clone(),
                    message: jump_msg.clone(),
                });
            }))
            .when_some(avatar, |this, pic| {
                this.child(div().mr(px(10.)).mt(px(1.)).flex_none().child(pic))
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .min_w_0()
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(title_color)
                                    .child(title),
                            )
                            .child(right),
                    )
                    .child(preview_line),
            )
            .into_any_element()
    }

    fn settings_panel(&self, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let p = &self.model.prefs;
        let toggle = |id: &'static str,
                      label: &'static str,
                      value: bool,
                      key: NotificationPrefKey,
                      cx: &mut Context<Self>| {
            let entity = cx.entity().downgrade();
            Checkbox::new(id, label, value)
                .on_change(move |next, _, cx| {
                    let _ = entity.update(cx, |_, cx| {
                        cx.emit(NotificationsEvent::TogglePref(key, next));
                    });
                })
                .into_any_element()
        };

        let heading = |text: &'static str| {
            div()
                .mb(px(2.))
                .text_size(px(12.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.faint)
                .child(text)
        };

        div()
            .flex()
            .flex_col()
            .gap(px(4.))
            .max_w(px(460.))
            .child(heading("Notify me about"))
            .child(toggle(
                "pref-dms",
                "Direct Messages",
                p.direct_messages,
                NotificationPrefKey::DirectMessages,
                cx,
            ))
            .child(toggle(
                "pref-mentions",
                "Direct mentions and replies",
                p.mentions,
                NotificationPrefKey::Mentions,
                cx,
            ))
            .child(toggle(
                "pref-roles",
                "Role mentions",
                p.roles,
                NotificationPrefKey::Roles,
                cx,
            ))
            .child(toggle(
                "pref-everyone",
                "@everyone and @here",
                p.everyone,
                NotificationPrefKey::Everyone,
                cx,
            ))
            .child(toggle(
                "pref-server-msgs",
                "Other server messages",
                p.server_messages,
                NotificationPrefKey::ServerMessages,
                cx,
            ))
            .child(toggle(
                "pref-favorites",
                "Favorite servers only",
                p.favorites_only,
                NotificationPrefKey::FavoritesOnly,
                cx,
            ))
            .child(heading("How").mt(px(8.)))
            .child(toggle(
                "pref-popup",
                "In-app popup",
                p.popup,
                NotificationPrefKey::Popup,
                cx,
            ))
            .child(toggle(
                "pref-tray",
                crate::shell::alerts::DESKTOP_NOTIFICATION,
                p.tray_notify,
                NotificationPrefKey::TrayNotify,
                cx,
            ))
            .child(toggle(
                "pref-sound",
                "Sound",
                p.sound,
                NotificationPrefKey::Sound,
                cx,
            ))
            .children(crate::frame::can_flash(cx).then(|| {
                toggle(
                    "pref-flash",
                    "Flash taskbar",
                    p.flash,
                    NotificationPrefKey::Flash,
                    cx,
                )
            }))
            .child(toggle(
                "pref-preview",
                "Show sender and message",
                p.show_preview,
                NotificationPrefKey::ShowPreview,
                cx,
            ))
            .child(toggle(
                "pref-focused",
                "Notify while Houki is focused",
                p.notify_when_focused,
                NotificationPrefKey::NotifyWhenFocused,
                cx,
            ))
            .child(toggle(
                "pref-silence",
                "Mute all notifications",
                p.silence_all,
                NotificationPrefKey::SilenceAll,
                cx,
            ))
            .into_any_element()
    }
}

impl Render for NotificationsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let query = self.search.read(cx).value().to_string();
        let filtered = !query.trim().is_empty();
        let list_tab = matches!(
            self.tab,
            NotificationsTab::ForYou
                | NotificationsTab::Broad
                | NotificationsTab::Activity
                | NotificationsTab::Bookmarks
        );

        let mut tabs: Vec<AnyElement> = NotificationsTab::ALL
            .into_iter()
            .map(|tab| {
                let selected = self.tab == tab;
                let count = match tab {
                    NotificationsTab::ForYou | NotificationsTab::Broad => {
                        self.model.list(tab, "").len()
                    }
                    _ => 0,
                };
                let label: SharedString = if count > 0 {
                    format!("{}  {count}", tab.label()).into()
                } else {
                    tab.label().into()
                };
                div()
                    .id(SharedString::from(format!("notif-tab-{}", tab.label())))
                    .role(Role::Tab)
                    .aria_label(SharedString::from(format!(
                        "Notifications tab {}",
                        tab.label()
                    )))
                    .aria_selected(selected)
                    .flex_none()
                    .px(px(10.))
                    .py(px(4.))
                    .mr(px(4.))
                    .rounded(px(3.))
                    .bg(if selected {
                        c.hover
                    } else {
                        gpui::Hsla::transparent_black()
                    })
                    .text_size(px(13.))
                    .font_weight(if selected {
                        FontWeight::SEMIBOLD
                    } else {
                        FontWeight::NORMAL
                    })
                    .text_color(if selected { c.accent } else { c.ink })
                    .cursor_pointer()
                    .hover(move |style| style.bg(c.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_tab(tab, cx);
                    }))
                    .child(label)
                    .into_any_element()
            })
            .collect();

        tabs.push(
            div()
                .ml(px(6.))
                .child(
                    Button::new("notif-refresh", "Refresh")
                        .flat()
                        .height(px(26.))
                        .padding_x(px(10.))
                        .disabled(self.model.busy)
                        .tooltip("Fetch recent mentions")
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(NotificationsEvent::Refresh);
                        })),
                )
                .into_any_element(),
        );

        let active_items: Vec<NotificationEntry> = if list_tab {
            self.model
                .list(self.tab, &query)
                .into_iter()
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let favorites_only = self.model.favorites_only;

        let filter_row = (list_tab && self.model.signed_in).then(|| {
            let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
            let tab = self.tab;
            div()
                .flex()
                .items_center()
                .justify_between()
                .gap(px(8.))
                .mb(px(8.))
                .child(
                    div()
                        .id("notif-search-wrap")
                        .flex()
                        .items_center()
                        .flex_1()
                        .max_w(px(320.))
                        .h(px(26.))
                        .px(px(6.))
                        .bg(c.base)
                        .border_1()
                        .border_color(if focused { c.accent } else { c.line })
                        .rounded(px(2.))
                        .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                            if !this.search.read(cx).value().is_empty() {
                                cx.stop_propagation();
                                this.set_search("", window, cx);
                            }
                        }))
                        .child(div().mr(px(5.)).text_color(c.faint).child(symbol(
                            glyph::SEARCH,
                            px(12.),
                            cx,
                        )))
                        .child(
                            div().flex_1().min_w_0().child(
                                Input::new(&self.search)
                                    .appearance(false)
                                    .aria_label("Filter notifications")
                                    .w_full()
                                    .h(px(24.))
                                    .px(px(0.))
                                    .py(px(0.))
                                    .text_size(px(12.5))
                                    .text_color(c.ink),
                            ),
                        ),
                )
                .child({
                    let entity = cx.entity().downgrade();
                    div().flex_1().child(
                        Checkbox::new("notif-favorites", "Favorite servers only", favorites_only)
                            .on_change(move |next, _, cx| {
                                let _ = entity.update(cx, |_, cx| {
                                    cx.emit(NotificationsEvent::TogglePref(
                                        NotificationPrefKey::ListFavoritesOnly,
                                        next,
                                    ));
                                });
                            }),
                    )
                })
                .when(!active_items.is_empty(), |this| {
                    // Never what a filter hides.
                    let shown: Vec<_> = active_items
                        .iter()
                        .map(|item| NotificationsEvent::RemoveItem {
                            room: item.room.clone(),
                            message: item.message.clone(),
                            kind: item.kind,
                        })
                        .collect();
                    let everything = !filtered && !favorites_only;
                    this.child(
                        Button::new("notif-clear", "Clear")
                            .flat()
                            .height(px(24.))
                            .padding_x(px(8.))
                            .text_size(px(12.))
                            .color(c.faint)
                            .tooltip(format!("Clear {}", tab.label()))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                if everything {
                                    cx.emit(NotificationsEvent::Clear(tab));
                                } else {
                                    shown.iter().cloned().for_each(|item| cx.emit(item));
                                }
                            })),
                    )
                })
        });

        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(notice) = &self.model.notice {
            rows.push(
                div()
                    .px(px(2.))
                    .pb(px(8.))
                    .text_size(px(12.5))
                    .text_color(if self.model.notice_error {
                        c.danger
                    } else {
                        c.good
                    })
                    .child(notice.clone())
                    .into_any_element(),
            );
        }

        if !self.model.signed_in {
            rows.push(self.note("Sign in to view notifications.", cx));
        } else {
            match self.tab {
                NotificationsTab::ForYou
                | NotificationsTab::Broad
                | NotificationsTab::Activity
                | NotificationsTab::Bookmarks => {
                    if self.model.busy && active_items.is_empty() {
                        rows.push(self.note("Loading notifications…", cx));
                    } else if active_items.is_empty() {
                        let empty = match (self.tab, filtered) {
                            (_, false) if favorites_only => "Nothing from your favorite servers.",
                            (_, true) => "No matching notifications.",
                            (NotificationsTab::ForYou, false) => "You’re all caught up.",
                            (NotificationsTab::Broad, false) => {
                                "No @everyone, @here or role mentions."
                            }
                            (NotificationsTab::Activity, false) => "No recent activity.",
                            (NotificationsTab::Bookmarks, false) => "No bookmarks yet.",
                            _ => "",
                        };
                        rows.push(self.note(empty, cx));
                    } else {
                        for (idx, entry) in active_items.iter().enumerate() {
                            rows.push(self.notification_row(idx, entry, cx));
                        }
                    }
                }
                NotificationsTab::Settings => rows.push(self.settings_panel(cx)),
            }
        }

        div()
            .id("notifications-view")
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .p(px(12.))
            .bg(theme.surface(c.panel))
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(
                div()
                    .id("notif-tablist")
                    .role(Role::TabList)
                    .flex()
                    .flex_wrap()
                    .flex_none()
                    .items_center()
                    .mb(px(8.))
                    .children(tabs),
            )
            .children(filter_row)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("notif-scroll-body")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .pr(px(10.))
                            .child(div().flex().flex_col().children(rows)),
                    )
                    .child(Scrollbar::new(
                        "notif-scroll",
                        ScrollSource::Area(self.scroll.clone()),
                    )),
            )
    }
}
