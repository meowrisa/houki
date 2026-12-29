//! Thread bar, active/archived thread drawer, and Create-Thread dialog.
//!
//! Explicitly labels announcement threads (`ThreadInfo::announcement`)
//! in the thread bar, drawer rows, and accessibility labels.

use crate::{
    icons::{Vector, glyph, symbol, vector},
    theme::theme,
    ui::{Button, Checkbox, Dropdown, ScrollSource, Scrollbar, text_area, text_field},
};
use aaacord_content::times::relative_time;
use aaacord_directory::threads::{
    ARCHIVE_DURATIONS, archive_label, last_activity, reply_count, reply_label,
};
use aaacord_types::{Channel, Id, Post, ThreadInfo};
use chrono::Utc;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ListAlignment, ListState,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, list, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};

pub const MAX_THREAD_NAME_LEN: usize = 100;
pub const MAX_THREAD_STARTER_LEN: usize = 2000;
const BAR_MAX_VISIBLE: usize = 6;
/// Fluent megaphone glyph for announcement threads.
const ANNOUNCEMENT_GLYPH: &str = "\u{e789}";

/// Explicit human-readable label for special thread kinds (`ThreadInfo::announcement` / `private`).
pub fn thread_kind_label(info: &ThreadInfo) -> Option<&'static str> {
    if info.announcement {
        Some("Announcement thread")
    } else if info.private {
        Some("Private thread")
    } else {
        None
    }
}

/// Short chip label for compact bars and badges.
pub fn thread_kind_badge(info: &ThreadInfo) -> Option<&'static str> {
    if info.announcement {
        Some("Announcement")
    } else if info.private {
        Some("Private")
    } else {
        None
    }
}

/// Suggests a thread name from a starter message.
pub fn suggest_thread_name(post: &Post) -> String {
    let flat = post.text.replace(['\r', '\n'], " ");
    let trimmed = flat.trim();
    if trimmed.is_empty() {
        return "New thread".into();
    }
    let count = trimmed.chars().count();
    if count > 60 {
        let head: String = trimmed.chars().take(60).collect();
        format!("{}…", head.trim_end())
    } else {
        trimmed.to_owned()
    }
}

pub fn validate_create_thread(
    name: &str,
    message: &str,
    require_message: bool,
) -> Option<&'static str> {
    let name = name.trim();
    let message = message.trim();
    if name.is_empty() {
        Some("Enter a thread name.")
    } else if name.chars().count() > MAX_THREAD_NAME_LEN {
        Some("Thread names can be up to 100 characters.")
    } else if require_message && message.is_empty() {
        Some("Enter a starter message.")
    } else if message.chars().count() > MAX_THREAD_STARTER_LEN {
        Some("Starter messages can be up to 2,000 characters.")
    } else {
        None
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct ThreadItem {
    pub channel: Channel,
    pub parent_name: String,
    pub author: String,
    pub preview: String,
    pub unread: u32,
    pub loaded_messages: usize,
}

impl ThreadItem {
    pub fn info(&self) -> Option<&ThreadInfo> {
        self.channel.thread.as_ref()
    }

    pub fn is_announcement(&self) -> bool {
        self.info().is_some_and(|t| t.announcement)
    }

    pub fn is_archived(&self) -> bool {
        self.info().is_some_and(|t| t.archived)
    }

    pub fn is_locked(&self) -> bool {
        self.info().is_some_and(|t| t.locked)
    }

    pub fn is_private(&self) -> bool {
        self.info().is_some_and(|t| t.private)
    }

    pub fn is_joined(&self) -> bool {
        self.info().is_some_and(|t| t.joined)
    }

    pub fn accessible_name(&self) -> String {
        let mut parts = vec![self.channel.name.to_string()];
        if let Some(info) = self.info() {
            if let Some(kind) = thread_kind_label(info) {
                parts.push(kind.to_owned());
            }
            if info.archived {
                parts.push("Archived".to_owned());
            }
            if info.locked {
                parts.push("Locked".to_owned());
            }
        }
        parts.join(", ")
    }
}

#[derive(Clone, Debug, Default)]
pub struct ThreadListModel {
    pub parent_id: Id,
    pub parent_name: String,
    pub is_forum: bool,
    pub can_create: bool,
    pub can_create_private: bool,
    /// When set, the bar renders in "inside thread" mode with back button & join/leave.
    pub current_thread: Option<ThreadItem>,
    pub threads: Vec<ThreadItem>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ThreadTab {
    #[default]
    Active,
    Archived,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateThreadDraft {
    pub name: String,
    pub auto_archive_minutes: u32,
    pub private: bool,
    pub starter_message: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadEvent {
    Open { id: Id },
    BackToParent { parent_id: Id },
    Join { id: Id },
    Leave { id: Id },
    Create { draft: CreateThreadDraft },
    OpenCreateDialog,
    ToggleDrawer,
    CloseDrawer,
}

fn thread_badge(
    text: &'static str,
    bg: gpui::Hsla,
    fg: gpui::Hsla,
    with_megaphone: bool,
    cx: &App,
) -> impl IntoElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .gap(px(3.))
        .px(px(5.))
        .py(px(1.))
        .rounded(px(3.))
        .bg(bg)
        .text_size(px(10.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(fg)
        .when(with_megaphone, |this| {
            this.child(symbol(ANNOUNCEMENT_GLYPH, px(10.), cx).text_color(fg))
        })
        .child(text)
}

/// Compact top strip shown above chat for parent channels with active threads
/// or inside an open thread.
pub struct ThreadBar {
    model: ThreadListModel,
}

impl EventEmitter<ThreadEvent> for ThreadBar {}

impl ThreadBar {
    pub fn new(model: ThreadListModel) -> Self {
        Self { model }
    }

    pub fn set_model(&mut self, model: ThreadListModel, cx: &mut Context<Self>) {
        self.model = model;
        cx.notify();
    }

    pub fn current_is_announcement(&self) -> bool {
        self.model
            .current_thread
            .as_ref()
            .is_some_and(ThreadItem::is_announcement)
    }

    fn render_inside_thread(
        &self,
        thread: &ThreadItem,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = theme(cx).colors;
        let info = thread.info();
        let joined = thread.is_joined();
        let replies = info.map_or(0, |t| reply_count(t, thread.loaded_messages));
        let back_label: SharedString = if self.model.is_forum {
            "← Back to forum".into()
        } else {
            format!("← Back to #{}", self.model.parent_name).into()
        };
        let parent_id = self.model.parent_id.clone();
        let thread_id = thread.channel.id.clone();

        div()
            .id("thread-bar")
            .role(Role::Toolbar)
            .aria_label("Thread bar")
            .flex()
            .items_center()
            .gap(px(6.))
            .min_h(px(28.))
            .px(px(6.))
            .py(px(3.))
            .bg(c.bar)
            .border_b_1()
            .border_color(c.line)
            .child(
                Button::new("thread-back", back_label)
                    .flat()
                    .height(px(22.))
                    .text_size(px(12.))
                    .color(c.accent)
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ThreadEvent::BackToParent {
                            parent_id: parent_id.clone(),
                        });
                    })),
            )
            .child(div().w(px(1.)).h(px(16.)).bg(c.line))
            .when(thread.is_announcement(), |row| {
                row.child(symbol(ANNOUNCEMENT_GLYPH, px(13.), cx).text_color(c.accent))
            })
            .when(!thread.is_announcement(), |row| {
                row.child(vector(Vector::Inbox, px(13.), px(13.), c.faint))
            })
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.ink)
                    .child(thread.channel.name.to_string()),
            )
            .when_some(info.and_then(thread_kind_label), |row, label| {
                let is_ann = thread.is_announcement();
                row.child(thread_badge(label, c.selection, c.accent, is_ann, cx))
            })
            .when(thread.is_archived(), |row| {
                row.child(thread_badge("Archived", c.selection, c.accent, false, cx))
            })
            .when(thread.is_locked(), |row| {
                row.child(thread_badge("Locked", c.hover, c.danger, false, cx))
            })
            .child(div().flex_1())
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .child(reply_label(replies)),
            )
            .child(
                Button::new(
                    "thread-join-toggle",
                    if joined {
                        "Leave thread"
                    } else {
                        "Join thread"
                    },
                )
                .flat()
                .height(px(22.))
                .text_size(px(12.))
                .color(if joined { c.faint } else { c.accent })
                .on_click(cx.listener(move |_, _, _, cx| {
                    if joined {
                        cx.emit(ThreadEvent::Leave {
                            id: thread_id.clone(),
                        });
                    } else {
                        cx.emit(ThreadEvent::Join {
                            id: thread_id.clone(),
                        });
                    }
                })),
            )
    }

    fn render_parent_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let mut active: Vec<&ThreadItem> = self
            .model
            .threads
            .iter()
            .filter(|t| !t.is_archived())
            .collect();
        active.sort_by_key(|a| std::cmp::Reverse(last_activity(&a.channel)));
        let overflow = active.len().saturating_sub(BAR_MAX_VISIBLE);
        let pills = active
            .into_iter()
            .take(BAR_MAX_VISIBLE)
            .enumerate()
            .map(|(i, item)| {
                let id = item.channel.id.clone();
                let ann = item.is_announcement();
                let priv_t = item.is_private();
                let name = item.channel.name.to_string();
                let unread = item.unread;
                div()
                    .id(("thread-pill", i))
                    .role(Role::Button)
                    .aria_label(item.accessible_name())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .h(px(22.))
                    .px(px(7.))
                    .rounded(px(3.))
                    .hover(move |style| style.bg(c.hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ThreadEvent::Open { id: id.clone() });
                    }))
                    .when(ann, |p| {
                        p.child(symbol(ANNOUNCEMENT_GLYPH, px(11.), cx).text_color(c.accent))
                    })
                    .when(!ann && priv_t, |p| {
                        p.child(symbol(glyph::LOCK, px(10.), cx).text_color(c.faint))
                    })
                    .when(!ann && !priv_t, |p| {
                        p.child(vector(Vector::Inbox, px(11.), px(11.), c.faint))
                    })
                    .child(
                        div()
                            .max_w(px(140.))
                            .truncate()
                            .text_size(px(12.))
                            .text_color(c.ink)
                            .child(name),
                    )
                    .when(ann, |p| {
                        p.child(thread_badge("ANN", c.selection, c.accent, false, cx))
                    })
                    .when(unread > 0, |p| {
                        p.child(
                            div()
                                .text_size(px(11.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.accent)
                                .child(unread.to_string()),
                        )
                    })
            });

        div()
            .id("thread-bar")
            .role(Role::Toolbar)
            .aria_label("Threads")
            .flex()
            .items_center()
            .gap(px(4.))
            .min_h(px(28.))
            .px(px(6.))
            .py(px(3.))
            .bg(c.bar)
            .border_b_1()
            .border_color(c.line)
            .child(
                div()
                    .px(px(4.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.faint)
                    .child("Threads"),
            )
            .children(pills)
            .when(overflow > 0, |row| {
                row.child(
                    div()
                        .text_size(px(11.))
                        .text_color(c.faint)
                        .px(px(4.))
                        .child(format!("+{overflow}")),
                )
            })
            .child(div().flex_1())
            .when(self.model.can_create, |row| {
                row.child(
                    Button::new("thread-bar-new", "+ New")
                        .flat()
                        .height(px(22.))
                        .text_size(px(11.))
                        .color(c.accent)
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(ThreadEvent::OpenCreateDialog);
                        })),
                )
            })
            .child(
                Button::new("thread-bar-drawer", "All threads")
                    .flat()
                    .height(px(22.))
                    .text_size(px(11.))
                    .on_click(cx.listener(|_, _, _, cx| {
                        cx.emit(ThreadEvent::ToggleDrawer);
                    })),
            )
    }
}

impl Render for ThreadBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        match &self.model.current_thread {
            Some(thread) => self.render_inside_thread(thread, cx).into_any_element(),
            None => self.render_parent_bar(cx).into_any_element(),
        }
    }
}

/// Drawer listing Active & Archived threads for a parent channel, with join/leave/open actions
/// and explicit announcement-thread labeling.
pub struct ThreadDrawer {
    model: ThreadListModel,
    tab: ThreadTab,
    search: Entity<InputState>,
    visible: Vec<usize>,
    list: ListState,
    focus: FocusHandle,
    _sub: Subscription,
}

impl EventEmitter<ThreadEvent> for ThreadDrawer {}

impl Focusable for ThreadDrawer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ThreadDrawer {
    pub fn new(model: ThreadListModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Filter threads…"));
        search.update(cx, |input, cx| input.focus(window, cx));
        let sub = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.rebuild(cx);
            }
        });
        let mut drawer = Self {
            model,
            tab: ThreadTab::Active,
            search,
            visible: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(64.)),
            focus: cx.focus_handle(),
            _sub: sub,
        };
        drawer.rebuild(cx);
        drawer
    }

    pub fn set_tab(&mut self, tab: ThreadTab, cx: &mut Context<Self>) {
        if self.tab != tab {
            self.tab = tab;
            self.rebuild(cx);
        }
    }

    pub fn tab(&self) -> ThreadTab {
        self.tab
    }

    pub fn visible_items(&self) -> Vec<&ThreadItem> {
        self.visible
            .iter()
            .filter_map(|&idx| self.model.threads.get(idx))
            .collect()
    }

    pub fn set_joined(&mut self, id: &Id, joined: bool, cx: &mut Context<Self>) {
        if let Some(item) = self.model.threads.iter_mut().find(|t| &t.channel.id == id)
            && let Some(info) = item.channel.thread.as_mut()
        {
            info.joined = joined;
        }
        cx.notify();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_lowercase();
        let want_archived = self.tab == ThreadTab::Archived;
        let mut indices: Vec<usize> = self
            .model
            .threads
            .iter()
            .enumerate()
            .filter(|(_, item)| {
                item.is_archived() == want_archived
                    && (query.is_empty()
                        || item.channel.name.to_lowercase().contains(&query)
                        || item.author.to_lowercase().contains(&query))
            })
            .map(|(i, _)| i)
            .collect();
        indices.sort_by(|&a, &b| {
            last_activity(&self.model.threads[b].channel)
                .cmp(&last_activity(&self.model.threads[a].channel))
        });
        self.visible = indices;
        self.list.reset(self.visible.len());
        cx.notify();
    }

    fn render_row(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let Some(&item_idx) = self.visible.get(index) else {
            return div().into_any_element();
        };
        let Some(item) = self.model.threads.get(item_idx).cloned() else {
            return div().into_any_element();
        };
        let info = item.info();
        let replies = info.map_or(0, |t| reply_count(t, item.loaded_messages));
        let rel = last_activity(&item.channel).map(|at| relative_time(at, Utc::now()));
        let joined = item.is_joined();
        let open_id = item.channel.id.clone();
        let toggle_id = item.channel.id.clone();
        let kind_label = info.and_then(thread_kind_label);

        div()
            .id(("thread-row", index))
            .role(Role::ListBoxOption)
            .aria_label(item.accessible_name())
            .w_full()
            .px(px(10.))
            .py(px(8.))
            .border_b_1()
            .border_color(c.line)
            .hover(move |style| style.bg(c.hover))
            .flex()
            .flex_col()
            .gap(px(4.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .when(item.is_announcement(), |row| {
                        row.child(symbol(ANNOUNCEMENT_GLYPH, px(13.), cx).text_color(c.accent))
                    })
                    .when(!item.is_announcement() && item.is_private(), |row| {
                        row.child(symbol(glyph::LOCK, px(12.), cx).text_color(c.faint))
                    })
                    .when(!item.is_announcement() && !item.is_private(), |row| {
                        row.child(vector(Vector::Inbox, px(13.), px(13.), c.faint))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.ink)
                            .child(item.channel.name.to_string()),
                    )
                    .when(item.unread > 0, |row| {
                        row.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(8.))
                                .border_1()
                                .border_color(c.accent)
                                .text_size(px(10.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.ink)
                                .child(item.unread.to_string()),
                        )
                    }),
            )
            .when(
                kind_label.is_some() || item.is_archived() || item.is_locked(),
                |col| {
                    col.child(
                        div()
                            .flex()
                            .flex_wrap()
                            .gap(px(4.))
                            .when_some(kind_label, |row, label| {
                                row.child(thread_badge(
                                    label,
                                    c.selection,
                                    c.accent,
                                    item.is_announcement(),
                                    cx,
                                ))
                            })
                            .when(item.is_archived(), |row| {
                                row.child(thread_badge(
                                    "Archived",
                                    c.selection,
                                    c.accent,
                                    false,
                                    cx,
                                ))
                            })
                            .when(item.is_locked(), |row| {
                                row.child(thread_badge("Locked", c.hover, c.danger, false, cx))
                            }),
                    )
                },
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(c.faint)
                            .child(format!(
                                "{} · {}{}",
                                item.author,
                                reply_label(replies),
                                rel.map_or_else(String::new, |r| format!(" · {r}"))
                            )),
                    )
                    .child(
                        Button::new(("thread-open", index), "Open")
                            .height(px(22.))
                            .text_size(px(11.))
                            .padding_x(px(8.))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ThreadEvent::Open {
                                    id: open_id.clone(),
                                });
                            })),
                    )
                    .when(!item.is_locked(), |row| {
                        row.child(
                            Button::new(
                                ("thread-join", index),
                                if joined { "Leave" } else { "Join" },
                            )
                            .flat()
                            .height(px(22.))
                            .text_size(px(11.))
                            .padding_x(px(6.))
                            .color(if joined { c.faint } else { c.accent })
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    if joined {
                                        this.set_joined(&toggle_id, false, cx);
                                        cx.emit(ThreadEvent::Leave {
                                            id: toggle_id.clone(),
                                        });
                                    } else {
                                        this.set_joined(&toggle_id, true, cx);
                                        cx.emit(ThreadEvent::Join {
                                            id: toggle_id.clone(),
                                        });
                                    }
                                },
                            )),
                        )
                    }),
            )
            .into_any_element()
    }
}

impl ThreadDrawer {
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(ThreadEvent::CloseDrawer);
        }
    }
}

impl Render for ThreadDrawer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let active_count = self
            .model
            .threads
            .iter()
            .filter(|t| !t.is_archived())
            .count();
        let archived_count = self.model.threads.len().saturating_sub(active_count);
        let tab_btn = |id: &'static str, tab: ThreadTab, label: String, cx: &mut Context<Self>| {
            let on = self.tab == tab;
            Button::new(id, label)
                .flat()
                .toggled(on)
                .height(px(24.))
                .padding_x(px(9.))
                .text_size(px(12.))
                .color(if on { c.accent } else { c.ink })
                .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
        };

        div()
            .id("thread-drawer")
            .role(Role::Region)
            .aria_label(format!("Threads in #{}", self.model.parent_name))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .border_l_1()
            .border_color(c.line)
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(8.))
                    .bg(c.bar)
                    .border_b_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(format!("Threads · #{}", self.model.parent_name)),
                    )
                    .when(self.model.can_create, |hdr| {
                        hdr.child(
                            Button::new("drawer-new-thread", "New thread")
                                .primary()
                                .height(px(24.))
                                .text_size(px(11.))
                                .padding_x(px(8.))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(ThreadEvent::OpenCreateDialog);
                                })),
                        )
                    })
                    .child(
                        Button::glyph("drawer-close", glyph::CANCEL, "Close threads")
                            .width(px(24.))
                            .height(px(24.))
                            .glyph_size(px(10.))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ThreadEvent::CloseDrawer);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .px(px(10.))
                    .py(px(7.))
                    .border_b_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .flex()
                            .gap(px(4.))
                            .child(tab_btn(
                                "threads-tab-active",
                                ThreadTab::Active,
                                format!("Active ({active_count})"),
                                cx,
                            ))
                            .child(tab_btn(
                                "threads-tab-archived",
                                ThreadTab::Archived,
                                format!("Archived ({archived_count})"),
                                cx,
                            )),
                    )
                    .child(text_field(
                        &self.search,
                        "Filter threads",
                        false,
                        window,
                        cx,
                    )),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.visible.is_empty(), |this| {
                        this.child(
                            div()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.))
                                .text_color(c.faint)
                                .child(if self.tab == ThreadTab::Active {
                                    "No active threads."
                                } else {
                                    "No archived threads."
                                }),
                        )
                    })
                    .when(!self.visible.is_empty(), |this| {
                        this.child(
                            div()
                                .id("thread-list")
                                .role(Role::ListBox)
                                .aria_label("Threads list")
                                .size_full()
                                .child(
                                    list(self.list.clone(), cx.processor(Self::render_row))
                                        .size_full(),
                                ),
                        )
                        .child(Scrollbar::new(
                            "thread-scroll",
                            ScrollSource::List(self.list.clone()),
                        ))
                    }),
            )
    }
}

/// Modal form dialog for creating a new thread.
pub struct CreateThreadDialog {
    title: SharedString,
    require_message: bool,
    allow_private: bool,
    name_input: Entity<InputState>,
    message_input: Entity<TextareaState>,
    archive: Entity<Dropdown>,
    private: bool,
    error: Option<SharedString>,
    focus: FocusHandle,
}

impl EventEmitter<ThreadEvent> for CreateThreadDialog {}

impl Focusable for CreateThreadDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CreateThreadDialog {
    pub fn new(
        title: impl Into<SharedString>,
        initial_name: impl Into<String>,
        require_message: bool,
        allow_private: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let initial_name = initial_name.into();
        let name_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Thread name");
            if !initial_name.is_empty() {
                input.set_value(initial_name, window, cx);
            }
            input
        });
        name_input.update(cx, |input, cx| input.focus(window, cx));
        let message_input =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("Optional starter message…"));
        let archive = cx.new(|cx| {
            Dropdown::new(
                "Auto-archive duration",
                ARCHIVE_DURATIONS.iter().map(|&m| archive_label(m)),
                1,
                cx,
            )
            .width(px(160.))
        });
        Self {
            title: title.into(),
            require_message,
            allow_private,
            name_input,
            message_input,
            archive,
            private: false,
            error: None,
            focus: cx.focus_handle(),
        }
    }

    pub fn set_name(
        &mut self,
        name: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let n = name.into();
        self.name_input
            .update(cx, |i, cx| i.set_value(n, window, cx));
        cx.notify();
    }

    pub fn set_private(&mut self, private: bool, cx: &mut Context<Self>) {
        if self.allow_private {
            self.private = private;
            cx.notify();
        }
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn archive_list(&self) -> &Entity<Dropdown> {
        &self.archive
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        let name = self.name_input.read(cx).value().to_string();
        let starter_message = self.message_input.read(cx).value().to_string();
        if let Some(problem) = validate_create_thread(&name, &starter_message, self.require_message)
        {
            self.error = Some(problem.into());
            cx.notify();
            return false;
        }
        let auto_archive_minutes = ARCHIVE_DURATIONS
            .get(self.archive.read(cx).selected())
            .copied()
            .unwrap_or(1440);
        self.error = None;
        cx.emit(ThreadEvent::Create {
            draft: CreateThreadDraft {
                name: name.trim().to_owned(),
                auto_archive_minutes,
                private: self.private && self.allow_private,
                starter_message: starter_message.trim().to_owned(),
            },
        });
        true
    }
}

impl CreateThreadDialog {
    /// An open auto-archive list takes its Escape before it gets here.
    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(ThreadEvent::CloseDrawer);
        }
    }
}

impl Render for CreateThreadDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        div()
            .id("create-thread-dialog")
            .role(Role::Dialog)
            .aria_label(self.title.clone())
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .w_full()
            .bg(c.panel)
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(10.))
                    .bg(c.bar)
                    .border_b_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(self.title.clone()),
                    )
                    .child(
                        Button::glyph("create-thread-close", glyph::CANCEL, "Close")
                            .width(px(24.))
                            .height(px(24.))
                            .glyph_size(px(10.))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ThreadEvent::CloseDrawer);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(14.))
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(div().text_size(px(11.)).text_color(c.faint).child("Name"))
                            .child(text_field(
                                &self.name_input,
                                "Thread name",
                                false,
                                window,
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(3.))
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(c.faint)
                                    .child("Starter message"),
                            )
                            .child(
                                div()
                                    .id("create-thread-body-scroll")
                                    .min_h(px(56.))
                                    .max_h(px(120.))
                                    .overflow_y_scroll()
                                    .p(px(4.))
                                    .bg(c.base)
                                    .border_1()
                                    .border_color(c.line)
                                    .rounded(px(2.))
                                    .child(text_area(&self.message_input, "Starter message", cx)),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_between()
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(px(3.))
                                    .child(
                                        div()
                                            .text_size(px(11.))
                                            .text_color(c.faint)
                                            .child("Auto-archive"),
                                    )
                                    .child(self.archive.clone()),
                            )
                            .child(
                                Checkbox::new(
                                    "create-thread-private",
                                    "Private thread",
                                    self.private,
                                )
                                .disabled(!self.allow_private)
                                .on_change({
                                    let entity = cx.entity();
                                    move |checked, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            this.set_private(checked, cx);
                                        });
                                    }
                                }),
                            ),
                    )
                    .when_some(self.error.clone(), |this, err| {
                        this.child(div().text_size(px(12.)).text_color(c.danger).child(err))
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(
                                Button::new("create-thread-cancel", "Cancel")
                                    .width(px(82.))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(ThreadEvent::CloseDrawer);
                                    })),
                            )
                            .child(
                                Button::new("create-thread-submit", "Create")
                                    .primary()
                                    .width(px(82.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit(cx);
                                    })),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_types::RoomKind;
    use gpui::TestAppContext;
    use std::{cell::RefCell, rc::Rc};

    fn thread_item(
        id: &str,
        name: &str,
        announcement: bool,
        archived: bool,
        private: bool,
        joined: bool,
    ) -> ThreadItem {
        let mut ch = Channel::new(id, name, RoomKind::Thread);
        ch.parent_id = Some("parent-1".into());
        ch.thread = Some(ThreadInfo {
            announcement,
            archived,
            private,
            joined,
            message_count: 5,
            auto_archive_minutes: 1440,
            ..Default::default()
        });
        ThreadItem {
            channel: ch,
            parent_name: "announcements".into(),
            author: "Mika".into(),
            preview: "Patch notes".into(),
            unread: 2,
            loaded_messages: 6,
        }
    }

    #[test]
    fn announcement_threads_are_explicitly_labeled() {
        let ann = thread_item("1", "Release 0.11", true, false, false, false);
        assert_eq!(
            thread_kind_label(ann.info().unwrap()),
            Some("Announcement thread")
        );
        assert_eq!(thread_kind_badge(ann.info().unwrap()), Some("Announcement"));
        assert!(ann.accessible_name().contains("Announcement thread"));

        let priv_t = thread_item("2", "Triage", false, false, true, true);
        assert_eq!(
            thread_kind_label(priv_t.info().unwrap()),
            Some("Private thread")
        );
        assert_eq!(thread_kind_badge(priv_t.info().unwrap()), Some("Private"));
        assert!(priv_t.accessible_name().contains("Private thread"));

        let normal = thread_item("3", "Discussion", false, false, false, false);
        assert_eq!(thread_kind_label(normal.info().unwrap()), None);
    }

    #[gpui::test]
    fn thread_drawer_and_dialog_cover_announcement_and_create(cx: &mut TestAppContext) {
        let model = ThreadListModel {
            parent_id: "parent-1".into(),
            parent_name: "announcements".into(),
            is_forum: false,
            can_create: true,
            can_create_private: true,
            current_thread: Some(thread_item("1", "Release 0.11", true, false, false, false)),
            threads: vec![
                thread_item("1", "Release 0.11", true, false, false, false),
                thread_item("2", "Old notes", false, true, false, true),
            ],
        };
        let bar_handle = cx.add_window(|_, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            ThreadBar::new(model.clone())
        });
        bar_handle
            .update(cx, |bar, _, _| assert!(bar.current_is_announcement()))
            .unwrap();

        let drawer_handle = cx.add_window(|window, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            ThreadDrawer::new(model, window, cx)
        });
        drawer_handle
            .update(cx, |drawer, _, cx| {
                assert_eq!(drawer.visible_items().len(), 1);
                assert!(drawer.visible_items()[0].is_announcement());
                drawer.set_tab(ThreadTab::Archived, cx);
                assert_eq!(drawer.visible_items().len(), 1);
                assert_eq!(&*drawer.visible_items()[0].channel.name, "Old notes");
            })
            .unwrap();

        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let dialog_handle = cx.add_window(|window, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            CreateThreadDialog::new("New thread", "", false, true, window, cx)
        });
        dialog_handle
            .update(cx, |dialog, window, cx| {
                cx.subscribe(&cx.entity(), move |_, _, ev: &ThreadEvent, _| {
                    log.borrow_mut().push(ev.clone());
                })
                .detach();
                assert!(!dialog.submit(cx));
                assert!(dialog.error().is_some());
                dialog.set_name("Design review", window, cx);
                dialog.set_private(true, cx);
                assert!(dialog.submit(cx));
            })
            .unwrap();
        assert_eq!(
            *events.borrow(),
            vec![ThreadEvent::Create {
                draft: CreateThreadDraft {
                    name: "Design review".into(),
                    auto_archive_minutes: 1440,
                    private: true,
                    starter_message: String::new(),
                },
            }]
        );
    }
}
