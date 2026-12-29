//! Friends tab view: Online / All / Pending / Blocked / Add Friend tabs,
//! search filter, pending count badge, Twemoji statuses, and relationship actions.

use crate::{
    icons::{glyph, symbol},
    social::{
        emoji_text::{Who, avatar_with_status, emoji_inline, emoji_line},
        model::{self, FriendEntry, FriendsModel, FriendsTab, MAX_FRIEND_USERNAME},
    },
    theme::theme,
    ui::{Button, ScrollSource, Scrollbar, text_field},
};
use aaacord_types::Id;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Escape, InputEvent, InputState};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FriendsEvent {
    Message(Id),
    Profile(Id),
    Accept(Id),
    Ignore(Id),
    Cancel(Id),
    Remove(Id),
    Unblock(Id),
    AddFriend(SharedString),
    TabChanged(FriendsTab),
}

pub struct FriendsView {
    model: FriendsModel,
    tab: FriendsTab,
    search: Entity<InputState>,
    add_input: Entity<InputState>,
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<FriendsEvent> for FriendsView {}

impl FriendsView {
    pub fn new(model: FriendsModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search friends"));
        let add_input =
            cx.new(|cx| InputState::new(window, cx).placeholder("Enter a Discord username"));

        let on_search = cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                cx.notify();
            }
        });
        let on_add = cx.subscribe_in(&add_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_add_friend(window, cx);
            }
        });

        Self {
            model,
            tab: FriendsTab::Online,
            search,
            add_input,
            scroll: ScrollHandle::new(),
            _subscriptions: vec![on_search, on_add],
        }
    }

    pub fn model(&self) -> &FriendsModel {
        &self.model
    }

    pub fn set_model(&mut self, model: FriendsModel, cx: &mut Context<Self>) {
        self.model = model;
        cx.notify();
    }

    pub fn tab(&self) -> FriendsTab {
        self.tab
    }

    pub fn set_tab(&mut self, tab: FriendsTab, cx: &mut Context<Self>) {
        if self.tab == tab {
            return;
        }
        self.tab = tab;
        self.model.notice = None;
        self.model.notice_error = false;
        self.scroll.set_offset(gpui::point(px(0.), px(0.)));
        cx.emit(FriendsEvent::TabChanged(tab));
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

    pub fn set_add_username(
        &mut self,
        username: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = username.to_string();
        self.add_input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        cx.notify();
    }

    pub fn set_notice(
        &mut self,
        notice: impl Into<SharedString>,
        is_error: bool,
        cx: &mut Context<Self>,
    ) {
        self.model.notice = Some(notice.into());
        self.model.notice_error = is_error;
        cx.notify();
    }

    pub fn clear_add_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.add_input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    pub fn submit_add_friend(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.model.busy {
            return;
        }
        let raw = self.add_input.read(cx).value().to_string();
        let username = match model::validate_friend_username(&raw) {
            Ok(name) => name,
            Err(reason) => {
                self.set_notice(reason, true, cx);
                return;
            }
        };
        if !self.model.signed_in {
            self.set_notice("Sign in to add friends.", true, cx);
            return;
        }
        self.model.notice = None;
        self.model.notice_error = false;
        self.clear_add_input(window, cx);
        cx.emit(FriendsEvent::AddFriend(username.into()));
        cx.notify();
    }

    fn section_note(&self, text: String, heading: bool, cx: &gpui::App) -> AnyElement {
        let c = theme(cx).colors;
        div()
            .px(px(2.))
            .pt(px(if heading { 6. } else { 2. }))
            .pb(px(4.))
            .text_size(px(if heading { 11.5 } else { 12.5 }))
            .font_weight(if heading {
                FontWeight::SEMIBOLD
            } else {
                FontWeight::NORMAL
            })
            .text_color(c.faint)
            .child(text)
            .into_any_element()
    }

    fn person_line(&self, entry: &FriendEntry, cx: &gpui::App) -> AnyElement {
        let c = theme(cx).colors;
        let name: SharedString = entry.name.to_string().into();
        let handle: SharedString = if entry.handle.is_empty() {
            "".into()
        } else {
            format!("@{}", entry.handle).into()
        };
        div()
            .flex()
            .items_center()
            .min_w_0()
            .gap(px(6.))
            .child(
                div()
                    .max_w(px(190.))
                    .truncate()
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.ink)
                    .child(name),
            )
            .when(!handle.is_empty(), |this| {
                this.child(
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(px(12.))
                        .text_color(c.faint)
                        .child(handle),
                )
            })
            .into_any_element()
    }

    fn action_button(
        &self,
        id: String,
        label: &'static str,
        name: &str,
        event: FriendsEvent,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let accessible: SharedString = format!("{label} {name}").into();
        let busy = self.model.busy;
        Button::new(SharedString::from(id), label)
            .flat()
            .height(px(24.))
            .padding_x(px(8.))
            .text_size(px(12.))
            .disabled(busy)
            .tooltip(accessible)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.stop_propagation();
                cx.emit(event.clone());
            }))
            .into_any_element()
    }

    fn friend_row(&self, idx: usize, entry: &FriendEntry, cx: &mut Context<Self>) -> AnyElement {
        let theme_snapshot = theme(cx).clone();
        let c = theme_snapshot.colors;
        let round = theme_snapshot.metrics.round_avatars;
        let id = entry.id.clone();
        let rel_id = entry.relationship_id.clone();
        let name = entry.name.to_string();
        let status_label = entry.status.label();
        let activity = entry.activity.to_string();

        let avatar = avatar_with_status(
            Who::friend(entry),
            34.,
            round,
            Some((entry.status, 11.)),
            c.panel,
            cx,
        );

        let mut detail = div()
            .flex()
            .items_center()
            .min_w_0()
            .overflow_hidden()
            .text_size(px(12.))
            .text_color(c.faint)
            .child(div().flex_none().child(status_label));
        if !activity.is_empty() {
            detail = detail.child(div().flex_none().px(px(6.)).child("·")).child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(emoji_inline(&activity, px(12.), c.faint, cx)),
            );
        }

        let actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .ml(px(8.))
            .child(self.action_button(
                format!("friend-msg-{idx}-{}", entry.id),
                "Message",
                &name,
                FriendsEvent::Message(id.clone()),
                cx,
            ))
            .child(self.action_button(
                format!("friend-profile-{idx}-{}", entry.id),
                "Profile",
                &name,
                FriendsEvent::Profile(id.clone()),
                cx,
            ))
            .child(self.action_button(
                format!("friend-remove-{idx}-{}", entry.id),
                "Remove",
                &name,
                FriendsEvent::Remove(rel_id),
                cx,
            ));

        let person = self.person_line(entry, cx);
        let click_id = id;
        div()
            .id(SharedString::from(format!("friend-row-{idx}-{}", entry.id)))
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!("{name}, {status_label}")))
            .flex()
            .items_center()
            .w_full()
            .px(px(4.))
            .py(px(7.))
            .border_b_1()
            .border_color(c.line)
            .cursor_pointer()
            .hover(move |style| style.bg(c.hover))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(FriendsEvent::Profile(click_id.clone()));
            }))
            .child(div().mr(px(10.)).flex_none().child(avatar))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(person)
                    .child(detail),
            )
            .child(actions)
            .into_any_element()
    }

    fn request_row(
        &self,
        idx: usize,
        entry: &FriendEntry,
        incoming: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let round = theme(cx).metrics.round_avatars;
        let c = theme(cx).colors;
        let name = entry.name.to_string();
        let rel_id = entry.relationship_id.clone();

        let avatar = avatar_with_status(Who::friend(entry), 34., round, None, c.panel, cx);

        let kind_label = if incoming {
            "Incoming friend request"
        } else {
            "Outgoing friend request"
        };
        let detail_text = if entry.note.is_empty() {
            kind_label.to_string()
        } else {
            format!("{kind_label}  ·  {}", entry.note)
        };

        let mut actions = div()
            .flex()
            .flex_none()
            .items_center()
            .gap(px(2.))
            .ml(px(8.));
        if incoming {
            actions = actions
                .child(self.action_button(
                    format!("req-accept-{idx}-{}", entry.id),
                    "Accept",
                    &name,
                    FriendsEvent::Accept(rel_id.clone()),
                    cx,
                ))
                .child(self.action_button(
                    format!("req-ignore-{idx}-{}", entry.id),
                    "Ignore",
                    &name,
                    FriendsEvent::Ignore(rel_id),
                    cx,
                ));
        } else {
            actions = actions.child(self.action_button(
                format!("req-cancel-{idx}-{}", entry.id),
                "Cancel",
                &name,
                FriendsEvent::Cancel(rel_id),
                cx,
            ));
        }

        let person = self.person_line(entry, cx);
        let detail = emoji_line(&detail_text, px(12.), c.faint, cx);

        div()
            .id(SharedString::from(format!(
                "request-row-{idx}-{}",
                entry.id
            )))
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!("{name}, {kind_label}")))
            .flex()
            .items_center()
            .w_full()
            .px(px(4.))
            .py(px(7.))
            .border_b_1()
            .border_color(c.line)
            .child(div().mr(px(10.)).flex_none().child(avatar))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(person)
                    .child(detail),
            )
            .child(actions)
            .into_any_element()
    }

    fn blocked_row(&self, idx: usize, entry: &FriendEntry, cx: &mut Context<Self>) -> AnyElement {
        let round = theme(cx).metrics.round_avatars;
        let c = theme(cx).colors;
        let name = entry.name.to_string();
        let rel_id = entry.relationship_id.clone();

        let avatar = avatar_with_status(Who::friend(entry), 34., round, None, c.panel, cx);
        let person = self.person_line(entry, cx);
        let unblock = self.action_button(
            format!("blocked-unblock-{idx}-{}", entry.id),
            "Unblock",
            &name,
            FriendsEvent::Unblock(rel_id),
            cx,
        );

        div()
            .id(SharedString::from(format!(
                "blocked-row-{idx}-{}",
                entry.id
            )))
            .role(Role::ListItem)
            .aria_label(SharedString::from(format!("{name}, Blocked")))
            .flex()
            .items_center()
            .w_full()
            .px(px(4.))
            .py(px(7.))
            .border_b_1()
            .border_color(c.line)
            .child(div().mr(px(10.)).flex_none().child(avatar))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.))
                    .child(person)
                    .child(
                        div()
                            .text_size(px(12.))
                            .text_color(c.faint)
                            .child("Blocked"),
                    ),
            )
            .child(unblock)
            .into_any_element()
    }

    fn add_friend_panel(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let busy = self.model.busy;
        let char_count = self.add_input.read(cx).value().chars().count();
        let counter_color = if char_count > MAX_FRIEND_USERNAME {
            c.danger
        } else {
            c.faint
        };
        div()
            .flex()
            .flex_col()
            .max_w(px(440.))
            .gap(px(6.))
            .child(self.section_note("Add a friend".to_string(), true, cx))
            .child(
                div()
                    .text_size(px(12.5))
                    .text_color(c.faint)
                    .child("Enter a Discord username."),
            )
            .child(div().mt(px(2.)).child(text_field(
                &self.add_input,
                "Friend username",
                busy,
                window,
                cx,
            )))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .mt(px(2.))
                    .child(
                        Button::new("send-friend-request", "Send friend request")
                            .primary()
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.submit_add_friend(window, cx);
                            })),
                    )
                    .when(char_count > 0, |this| {
                        this.child(
                            div()
                                .text_size(px(11.))
                                .text_color(counter_color)
                                .child(format!("{char_count}/{MAX_FRIEND_USERNAME}")),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl Render for FriendsView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let pending = self.model.pending_count();
        let query = self.search.read(cx).value().to_string();
        let filtered = !query.trim().is_empty();

        let tab_buttons: Vec<AnyElement> = FriendsTab::ALL
            .into_iter()
            .map(|tab| {
                let selected = self.tab == tab;
                let label: SharedString = if tab == FriendsTab::Pending && pending > 0 {
                    format!("{} ({pending})", tab.label()).into()
                } else {
                    tab.label().into()
                };
                div()
                    .id(SharedString::from(format!("friends-tab-{}", tab.label())))
                    .role(Role::Tab)
                    .aria_label(SharedString::from(format!("Friends tab {}", tab.label())))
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

        let mut rows: Vec<AnyElement> = Vec::new();
        if let Some(notice) = &self.model.notice {
            rows.push(
                div()
                    .px(px(4.))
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
            rows.push(self.section_note("Sign in to view friends.".to_string(), false, cx));
            if self.tab == FriendsTab::AddFriend {
                rows.push(self.add_friend_panel(window, cx));
            }
        } else {
            match self.tab {
                FriendsTab::Online => {
                    let list: Vec<FriendEntry> =
                        self.model.online(&query).into_iter().cloned().collect();
                    if list.is_empty() {
                        let empty = if filtered {
                            "No matching online friends."
                        } else {
                            "No friends are online right now."
                        };
                        rows.push(self.section_note(empty.to_string(), false, cx));
                    } else {
                        rows.push(self.section_note(format!("Online — {}", list.len()), true, cx));
                        for (idx, entry) in list.iter().enumerate() {
                            rows.push(self.friend_row(idx, entry, cx));
                        }
                    }
                }
                FriendsTab::All => {
                    let list: Vec<FriendEntry> = self
                        .model
                        .all_friends(&query)
                        .into_iter()
                        .cloned()
                        .collect();
                    if list.is_empty() {
                        let empty = if filtered {
                            "No matching friends."
                        } else {
                            "No friends yet. Add someone from the Add Friend tab."
                        };
                        rows.push(self.section_note(empty.to_string(), false, cx));
                    } else {
                        rows.push(self.section_note(
                            format!("All friends — {}", list.len()),
                            true,
                            cx,
                        ));
                        for (idx, entry) in list.iter().enumerate() {
                            rows.push(self.friend_row(idx, entry, cx));
                        }
                    }
                }
                FriendsTab::Pending => {
                    let incoming: Vec<FriendEntry> =
                        self.model.incoming(&query).into_iter().cloned().collect();
                    let outgoing: Vec<FriendEntry> =
                        self.model.outgoing(&query).into_iter().cloned().collect();
                    if incoming.is_empty() && outgoing.is_empty() {
                        let empty = if filtered {
                            "No matching friend requests."
                        } else {
                            "No pending friend requests."
                        };
                        rows.push(self.section_note(empty.to_string(), false, cx));
                    } else {
                        if !incoming.is_empty() {
                            rows.push(self.section_note(
                                format!("Incoming — {}", incoming.len()),
                                true,
                                cx,
                            ));
                            for (idx, entry) in incoming.iter().enumerate() {
                                rows.push(self.request_row(idx, entry, true, cx));
                            }
                        }
                        if !outgoing.is_empty() {
                            rows.push(self.section_note(
                                format!("Outgoing — {}", outgoing.len()),
                                true,
                                cx,
                            ));
                            for (idx, entry) in outgoing.iter().enumerate() {
                                rows.push(self.request_row(idx, entry, false, cx));
                            }
                        }
                    }
                }
                FriendsTab::Blocked => {
                    let blocked: Vec<FriendEntry> =
                        self.model.blocked(&query).into_iter().cloned().collect();
                    if blocked.is_empty() {
                        let empty = if filtered {
                            "No matching blocked users."
                        } else {
                            "No blocked users."
                        };
                        rows.push(self.section_note(empty.to_string(), false, cx));
                    } else {
                        rows.push(self.section_note(
                            format!("Blocked — {}", blocked.len()),
                            true,
                            cx,
                        ));
                        for (idx, entry) in blocked.iter().enumerate() {
                            rows.push(self.blocked_row(idx, entry, cx));
                        }
                    }
                }
                FriendsTab::AddFriend => rows.push(self.add_friend_panel(window, cx)),
            }
        }

        let search_bar = (self.tab != FriendsTab::AddFriend && self.model.signed_in).then(|| {
            let focused = self.search.read(cx).focus_handle(cx).is_focused(window);
            div()
                .id("friends-search-wrap")
                .flex()
                .items_center()
                .w_full()
                .max_w(px(320.))
                .h(px(26.))
                .mb(px(8.))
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
                        gpui_component::input::Input::new(&self.search)
                            .appearance(false)
                            .aria_label("Search friends")
                            .w_full()
                            .h(px(24.))
                            .px(px(0.))
                            .py(px(0.))
                            .text_size(px(12.5))
                            .text_color(c.ink),
                    ),
                )
        });

        div()
            .id("friends-view")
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
                    .id("friends-tablist")
                    .role(Role::TabList)
                    .flex()
                    .flex_wrap()
                    .flex_none()
                    .items_center()
                    .mb(px(8.))
                    .children(tab_buttons),
            )
            .children(search_bar)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("friends-scroll-body")
                            .size_full()
                            .overflow_y_scroll()
                            .track_scroll(&self.scroll)
                            .pr(px(10.))
                            .child(div().flex().flex_col().children(rows)),
                    )
                    .child(Scrollbar::new(
                        "friends-scroll",
                        ScrollSource::Area(self.scroll.clone()),
                    )),
            )
    }
}
