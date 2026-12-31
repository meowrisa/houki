//! Forum and MediaForum view.
//!
//! Filters and sorts posts via [`aaacord_directory::threads::{ForumFilter, ForumSort, forum_posts}`],
//! renders pinned/locked/archived/announcement badges, tag pills, reply count, last activity,
//! and provides a New Post composer sheet with length and tag validation.

use crate::{
    composer::emoji_art,
    icons::{glyph, symbol},
    theme::theme,
    ui::{
        Avatar, Button, Checkbox, Dropdown, DropdownEvent, ScrollSource, Scrollbar, text_area,
        text_field,
    },
};
use aaacord_content::times::relative_time;
use aaacord_directory::threads::{
    ARCHIVE_DURATIONS, ForumFilter, ForumSort, PostContext, archive_label, created_at, forum_posts,
    last_activity, reply_count, reply_label, tag_label,
};
use aaacord_types::{Channel, ForumInfo, Id};
use chrono::Utc;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, ListAlignment, ListState, ParentElement as _,
    Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, list, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState, TextareaState};
use std::collections::{HashMap, HashSet};

pub const MAX_THREAD_NAME_LEN: usize = 100;
pub const MAX_STARTER_MESSAGE_LEN: usize = 2000;
pub const MAX_FORUM_TAGS: usize = 5;

/// Sort modes shown in the Forum sort selector.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum ForumViewSort {
    #[default]
    RecentActivity,
    Newest,
    MostActive,
}

impl ForumViewSort {
    pub const ALL: [ForumViewSort; 3] = [
        ForumViewSort::RecentActivity,
        ForumViewSort::Newest,
        ForumViewSort::MostActive,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ForumViewSort::RecentActivity => "Recent activity",
            ForumViewSort::Newest => "Newest",
            ForumViewSort::MostActive => "Most active",
        }
    }

    pub fn to_directory_sort(self) -> ForumSort {
        match self {
            ForumViewSort::RecentActivity | ForumViewSort::Newest => ForumSort::Latest,
            ForumViewSort::MostActive => ForumSort::Active,
        }
    }
}

/// One post card entry in a Forum or MediaForum channel.
#[derive(Clone, Debug, PartialEq)]
pub struct ForumPostItem {
    pub channel: Channel,
    pub author: String,
    pub preview: String,
    pub unread: u32,
    pub loaded_messages: usize,
    pub pinned: bool,
    /// Optional offline preview tint (MediaForum cards), never fetches remote images.
    pub media_tint: Option<u32>,
    pub media_label: Option<String>,
}

/// Plain view-model driving [`ForumView`].
#[derive(Clone, Debug, Default)]
pub struct ForumViewModel {
    pub room_id: Id,
    pub room_name: String,
    pub topic: String,
    pub is_media: bool,
    pub can_post: bool,
    pub forum: ForumInfo,
    pub posts: Vec<ForumPostItem>,
}

/// Draft emitted when submitting the New Post composer sheet.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewPostDraft {
    pub name: String,
    pub message: String,
    pub auto_archive_minutes: u32,
    pub tags: Vec<Id>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ForumEvent {
    OpenPost {
        id: Id,
    },
    CreatePost {
        draft: NewPostDraft,
    },
    FilterChanged {
        sort: ForumViewSort,
        filter: ForumFilter,
    },
}

/// Validates a new forum post draft.
pub fn validate_new_post(name: &str, message: &str, tags: &[Id]) -> Option<&'static str> {
    let name = name.trim();
    let message = message.trim();
    if name.is_empty() {
        Some("Enter a post title.")
    } else if name.chars().count() > MAX_THREAD_NAME_LEN {
        Some("Post titles can be up to 100 characters.")
    } else if message.is_empty() {
        Some("Enter a starter message for the post.")
    } else if message.chars().count() > MAX_STARTER_MESSAGE_LEN {
        Some("Enter a starter message up to 2,000 characters.")
    } else if tags.len() > MAX_FORUM_TAGS {
        Some("Choose up to 5 tags.")
    } else {
        None
    }
}

/// Filters and orders `posts` through `aaacord_directory::threads::forum_posts`.
pub fn sorted_filtered_posts<'a>(
    posts: &'a [ForumPostItem],
    forum: &ForumInfo,
    query: &str,
    tag: Option<&Id>,
    sort: ForumViewSort,
) -> (Vec<Channel>, Vec<&'a ForumPostItem>) {
    let channels: Vec<Channel> = posts.iter().map(|p| p.channel.clone()).collect();
    let by_id: HashMap<&str, &ForumPostItem> = posts.iter().map(|p| (&*p.channel.id, p)).collect();
    let filter = ForumFilter {
        query: query.to_owned(),
        tag: tag.cloned(),
        sort: sort.to_directory_sort(),
    };
    let mut ordered: Vec<&ForumPostItem> =
        forum_posts(&channels, Some(forum), &filter, |channel| {
            by_id
                .get(&*channel.id)
                .map_or_else(PostContext::default, |item| PostContext {
                    author: &item.author,
                    preview: &item.preview,
                    loaded_messages: item.loaded_messages,
                })
        })
        .into_iter()
        .filter_map(|channel| by_id.get(&*channel.id).copied())
        .collect();
    if sort == ForumViewSort::Newest {
        ordered.sort_by_key(|a| std::cmp::Reverse(created_at(&a.channel.id)));
    }
    // Pinned posts stay at the top while keeping the chosen order inside each group.
    ordered.sort_by_key(|item| !item.pinned);
    (channels, ordered)
}

pub struct ForumView {
    model: ForumViewModel,
    sort: ForumViewSort,
    tag_filter: Option<Id>,
    search: Entity<InputState>,
    sort_dropdown: Entity<Dropdown>,
    visible_ids: Vec<Id>,
    list: ListState,
    composer_open: bool,
    draft_title: Entity<InputState>,
    draft_body: Entity<TextareaState>,
    draft_archive: Entity<Dropdown>,
    draft_tags: HashSet<Id>,
    draft_error: Option<SharedString>,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ForumEvent> for ForumView {}

impl Focusable for ForumView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ForumView {
    pub fn new(model: ForumViewModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search or create a post…"));
        let sort_dropdown = cx.new(|cx| {
            Dropdown::new(
                "Sort posts",
                ForumViewSort::ALL.iter().map(|s| s.label()),
                0,
                cx,
            )
            .width(px(142.))
        });
        let draft_title = cx.new(|cx| InputState::new(window, cx).placeholder("Post title"));
        let draft_body =
            cx.new(|cx| TextareaState::new(window, cx).placeholder("Write the starter message…"));
        let draft_archive = cx.new(|cx| {
            Dropdown::new(
                "Auto-archive duration",
                ARCHIVE_DURATIONS.iter().map(|&m| archive_label(m)),
                1,
                cx,
            )
            .width(px(140.))
        });
        let search_sub = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.rebuild(true, cx);
            }
        });
        let sort_sub = cx.subscribe(&sort_dropdown, |this, _, event: &DropdownEvent, cx| {
            if let Some(&sort) = ForumViewSort::ALL.get(event.0) {
                this.set_sort(sort, cx);
            }
        });
        let mut view = Self {
            model,
            sort: ForumViewSort::RecentActivity,
            tag_filter: None,
            search,
            sort_dropdown,
            visible_ids: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(92.)),
            composer_open: false,
            draft_title,
            draft_body,
            draft_archive,
            draft_tags: HashSet::new(),
            draft_error: None,
            focus: cx.focus_handle(),
            _subscriptions: vec![search_sub, sort_sub],
        };
        view.rebuild(false, cx);
        view
    }

    pub fn sort(&self) -> ForumViewSort {
        self.sort
    }

    pub fn tag_filter(&self) -> Option<&Id> {
        self.tag_filter.as_ref()
    }

    pub fn visible_ids(&self) -> &[Id] {
        &self.visible_ids
    }

    pub fn composer_open(&self) -> bool {
        self.composer_open
    }

    pub fn set_sort(&mut self, sort: ForumViewSort, cx: &mut Context<Self>) {
        if self.sort == sort {
            return;
        }
        self.sort = sort;
        self.rebuild(true, cx);
    }

    pub fn set_tag_filter(&mut self, tag: Option<Id>, cx: &mut Context<Self>) {
        self.tag_filter = if self.tag_filter == tag { None } else { tag };
        self.rebuild(true, cx);
    }

    pub fn set_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let q = query.into();
        self.search
            .update(cx, |input, cx| input.set_value(q, window, cx));
        self.rebuild(true, cx);
    }

    pub fn set_composer_open(&mut self, open: bool, cx: &mut Context<Self>) {
        self.composer_open = open && self.model.can_post;
        self.draft_error = None;
        cx.notify();
    }

    pub fn toggle_draft_tag(&mut self, tag_id: Id, cx: &mut Context<Self>) {
        if self.draft_tags.contains(&tag_id) {
            self.draft_tags.remove(&tag_id);
        } else {
            self.draft_tags.insert(tag_id);
        }
        cx.notify();
    }

    pub fn set_draft(
        &mut self,
        title: impl Into<String>,
        message: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let t = title.into();
        let m = message.into();
        self.draft_title
            .update(cx, |input, cx| input.set_value(t, window, cx));
        self.draft_body
            .update(cx, |input, cx| input.set_value(m, window, cx));
        cx.notify();
    }

    pub fn draft_error(&self) -> Option<&str> {
        self.draft_error.as_deref()
    }

    pub fn submit_new_post(&mut self, cx: &mut Context<Self>) -> bool {
        let name = self.draft_title.read(cx).value().to_string();
        let message = self.draft_body.read(cx).value().to_string();
        let tags: Vec<Id> = self
            .model
            .forum
            .tags
            .iter()
            .filter(|t| self.draft_tags.contains(&t.id))
            .map(|t| t.id.clone())
            .collect();
        if let Some(problem) = validate_new_post(&name, &message, &tags) {
            self.draft_error = Some(problem.into());
            cx.notify();
            return false;
        }
        let duration = ARCHIVE_DURATIONS
            .get(self.draft_archive.read(cx).selected())
            .copied()
            .unwrap_or(1440);
        self.draft_error = None;
        self.composer_open = false;
        cx.emit(ForumEvent::CreatePost {
            draft: NewPostDraft {
                name: name.trim().to_owned(),
                message: message.trim().to_owned(),
                auto_archive_minutes: duration,
                tags,
            },
        });
        cx.notify();
        true
    }

    fn current_filter(&self, cx: &App) -> ForumFilter {
        ForumFilter {
            query: self.search.read(cx).value().to_string(),
            tag: self.tag_filter.clone(),
            sort: self.sort.to_directory_sort(),
        }
    }

    fn rebuild(&mut self, emit: bool, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().to_string();
        let (_, ordered) = sorted_filtered_posts(
            &self.model.posts,
            &self.model.forum,
            &query,
            self.tag_filter.as_ref(),
            self.sort,
        );
        self.visible_ids = ordered.into_iter().map(|p| p.channel.id.clone()).collect();
        self.list.reset(self.visible_ids.len());
        if emit {
            let filter = self.current_filter(cx);
            cx.emit(ForumEvent::FilterChanged {
                sort: self.sort,
                filter,
            });
        }
        cx.notify();
    }

    fn post_by_id(&self, id: &Id) -> Option<&ForumPostItem> {
        self.model.posts.iter().find(|p| &p.channel.id == id)
    }

    fn render_badge(&self, text: &'static str, bg: gpui::Hsla, fg: gpui::Hsla) -> impl IntoElement {
        div()
            .px(px(5.))
            .py(px(1.))
            .rounded(px(3.))
            .bg(bg)
            .text_size(px(10.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(fg)
            .child(text)
    }

    fn render_card(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let Some(id) = self.visible_ids.get(index).cloned() else {
            return div().into_any_element();
        };
        let Some(item) = self.post_by_id(&id).cloned() else {
            return div().into_any_element();
        };
        let info = item.channel.thread.as_ref();
        let archived = info.is_some_and(|t| t.archived);
        let locked = info.is_some_and(|t| t.locked);
        let announcement = info.is_some_and(|t| t.announcement);
        let replies = info.map_or(0, |t| reply_count(t, item.loaded_messages));
        let activity = last_activity(&item.channel).map(|at| relative_time(at, Utc::now()));
        let tags: Vec<(SharedString, SharedString)> = info
            .map(|t| {
                t.applied_tags
                    .iter()
                    .filter_map(|tid| self.model.forum.tags.iter().find(|tag| &tag.id == tid))
                    .map(|tag| {
                        (
                            SharedString::from(tag.emoji_name.to_string()),
                            SharedString::from(tag.name.to_string()),
                        )
                    })
                    .collect()
            })
            .unwrap_or_default();
        let show_chips = !tags.is_empty() || item.pinned || archived || locked || announcement;
        let open_id = item.channel.id.clone();

        let body = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .gap(px(4.))
            .when(show_chips, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.))
                        .children(tags.into_iter().map(|(emoji, label)| {
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.))
                                .px(px(6.))
                                .py(px(1.))
                                .rounded(px(3.))
                                .bg(c.selection)
                                .text_size(px(11.))
                                .text_color(c.accent)
                                .when(!emoji.is_empty(), |pill| {
                                    pill.child(emoji_art(&emoji, px(12.), cx))
                                })
                                .child(label)
                        }))
                        .when(item.pinned, |row| {
                            row.child(self.render_badge("Pinned", c.hover, c.accent))
                        })
                        .when(announcement, |row| {
                            row.child(self.render_badge("Announcement", c.selection, c.accent))
                        })
                        .when(archived, |row| {
                            row.child(self.render_badge("Archived", c.selection, c.accent))
                        })
                        .when(locked, |row| {
                            row.child(self.render_badge("Locked", c.hover, c.danger))
                        }),
                )
            })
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
                            .text_size(px(14.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.ink)
                            .child(item.channel.name.to_string()),
                    )
                    .when(item.unread > 0, |row| {
                        row.child(
                            div()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(3.))
                                .bg(theme(cx).accent_colors().accent)
                                .text_size(px(9.))
                                .font_weight(FontWeight::BOLD)
                                .text_color(theme(cx).on_fill())
                                .child("NEW"),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        Avatar::new(item.author.clone(), px(18.))
                            .tint(c.accent)
                            .round(false),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .child(
                                div()
                                    .flex()
                                    .gap(px(4.))
                                    .min_w_0()
                                    .child(
                                        div()
                                            .flex_none()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(c.ink)
                                            .child(format!("{}:", item.author)),
                                    )
                                    .child(
                                        div()
                                            .flex_1()
                                            .min_w_0()
                                            .truncate()
                                            .text_color(c.faint)
                                            .child(item.preview.clone()),
                                    ),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .child(reply_label(replies))
                    .when_some(activity, |row, rel| row.child("·").child(rel)),
            );

        div()
            .px(px(12.))
            .pb(px(6.))
            .child(
                div()
                    .id(("forum-post", index))
                    .role(Role::Button)
                    .aria_label(format!("Post {}", item.channel.name))
                    .flex()
                    .items_center()
                    .gap(px(10.))
                    .p(px(10.))
                    .bg(c.bar)
                    .border_1()
                    .border_color(c.line)
                    .rounded(px(4.))
                    .hover(move |style| style.bg(c.hover))
                    .on_click(cx.listener(move |_, _, _, cx| {
                        cx.emit(ForumEvent::OpenPost {
                            id: open_id.clone(),
                        });
                    }))
                    .child(body)
                    .when(self.model.is_media, |card| {
                        let tint = gpui::rgb(item.media_tint.unwrap_or(0x3a4659));
                        card.child(
                            div()
                                .flex_none()
                                .w(px(108.))
                                .h(px(72.))
                                .rounded(px(3.))
                                .bg(tint)
                                .border_1()
                                .border_color(c.line)
                                .flex()
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .gap(px(2.))
                                .child(
                                    div()
                                        .text_size(px(10.))
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .text_color(c.ink)
                                        .child(
                                            item.media_label
                                                .clone()
                                                .unwrap_or_else(|| "MEDIA".into()),
                                        ),
                                )
                                .child(
                                    div()
                                        .text_size(px(9.))
                                        .text_color(c.faint)
                                        .child("Offline preview"),
                                ),
                        )
                    }),
            )
            .into_any_element()
    }

    fn render_composer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let tags: Vec<_> = self
            .model
            .forum
            .tags
            .iter()
            .enumerate()
            .map(|(i, tag)| {
                let id = tag.id.clone();
                let checked = self.draft_tags.contains(&id);
                let entity = cx.entity();
                let emoji = tag.emoji_name.to_string();
                let name = tag.name.to_string();
                let box_label = if emoji.is_empty() {
                    name.clone()
                } else {
                    String::new()
                };
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        Checkbox::new(("post-tag", i), box_label, checked).on_change(
                            move |_, _, cx| {
                                let id = id.clone();
                                entity.update(cx, |this, cx| {
                                    this.toggle_draft_tag(id, cx);
                                });
                            },
                        ),
                    )
                    .when(!emoji.is_empty(), |row| {
                        row.child(emoji_art(&emoji, px(13.), cx))
                            .child(div().text_size(px(12.)).text_color(c.ink).child(name))
                    })
            })
            .collect();

        div()
            .id("forum-new-post-sheet")
            .role(Role::Dialog)
            .aria_label("New post")
            .mx(px(12.))
            .mb(px(8.))
            .p(px(12.))
            .bg(c.bar)
            .border_1()
            .border_color(c.accent)
            .rounded(px(4.))
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .text_size(px(13.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.ink)
                            .child("New post"),
                    )
                    .child(
                        Button::glyph("new-post-close", glyph::CANCEL, "Close composer")
                            .height(px(24.))
                            .width(px(24.))
                            .glyph_size(px(10.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_composer_open(false, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.))
                    .child(div().text_size(px(11.)).text_color(c.faint).child("Title"))
                    .child(text_field(
                        &self.draft_title,
                        "Post title",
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
                            .id("forum-draft-body-scroll")
                            .min_h(px(64.))
                            .max_h(px(120.))
                            .overflow_y_scroll()
                            .p(px(4.))
                            .bg(c.base)
                            .border_1()
                            .border_color(c.line)
                            .rounded(px(2.))
                            .child(text_area(&self.draft_body, "Starter message", cx)),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(c.faint)
                            .child("Auto-archive"),
                    )
                    .child(self.draft_archive.clone()),
            )
            .when(!tags.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(px(4.))
                        .child(
                            div()
                                .text_size(px(11.))
                                .text_color(c.faint)
                                .child("Tags (up to 5)"),
                        )
                        .child(div().flex().flex_wrap().gap(px(10.)).children(tags)),
                )
            })
            .when_some(self.draft_error.clone(), |this, err| {
                this.child(div().text_size(px(12.)).text_color(c.danger).child(err))
            })
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(6.))
                    .child(
                        Button::new("new-post-cancel", "Cancel")
                            .width(px(74.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_composer_open(false, cx);
                            })),
                    )
                    .child(
                        Button::new("new-post-submit", "Post")
                            .primary()
                            .width(px(74.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.submit_new_post(cx);
                            })),
                    ),
            )
    }
}

impl Render for ForumView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let all_selected = self.tag_filter.is_none();
        let tag_chips: Vec<_> = self
            .model
            .forum
            .tags
            .iter()
            .enumerate()
            .map(|(i, tag)| {
                let id = tag.id.clone();
                let selected = self.tag_filter.as_ref() == Some(&id);
                let label = tag_label(tag);
                let emoji = tag.emoji_name.to_string();
                let name = tag.name.to_string();
                div()
                    .id(("forum-tag", i))
                    .role(Role::Button)
                    .aria_label(label.clone())
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(4.))
                    .h(px(24.))
                    .px(px(9.))
                    .rounded(px(2.))
                    .bg(if selected {
                        c.selection
                    } else {
                        gpui::Hsla::transparent_black()
                    })
                    .hover(move |style| style.bg(if selected { c.selection } else { c.hover }))
                    .text_size(px(12.))
                    .text_color(if selected { c.accent } else { c.ink })
                    .when(!emoji.is_empty(), |chip| {
                        chip.child(emoji_art(&emoji, px(13.), cx))
                    })
                    .child(name)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.set_tag_filter(Some(id.clone()), cx);
                    }))
            })
            .collect();

        let empty_msg = self.current_filter(cx).empty_message();

        div()
            .id("forum-view")
            .role(Role::Region)
            .aria_label(if self.model.is_media {
                "Media forum"
            } else {
                "Forum"
            })
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .bg(theme.dock_panel())
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(6.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .h(px(30.))
                            .px(px(8.))
                            .bg(c.base)
                            .border_1()
                            .border_color(c.line)
                            .rounded(px(2.))
                            .child(symbol(glyph::SEARCH, px(12.), cx).text_color(c.faint))
                            .child(
                                gpui_component::input::Input::new(&self.search)
                                    .appearance(false)
                                    .aria_label("Search or create a post")
                                    .flex_1()
                                    .h(px(26.))
                                    .px(px(0.))
                                    .py(px(0.))
                                    .text_size(px(13.))
                                    .text_color(c.ink),
                            ),
                    )
                    .child(
                        Button::new("forum-new-post", "New Post")
                            .primary()
                            .height(px(28.))
                            .disabled(!self.model.can_post)
                            .tooltip(if self.model.can_post {
                                "Create a new post"
                            } else {
                                "You don’t have permission to post here."
                            })
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.set_composer_open(!this.composer_open, cx);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.))
                    .px(px(12.))
                    .pb(px(8.))
                    .child(self.sort_dropdown.clone())
                    .when(!tag_chips.is_empty(), |bar| {
                        bar.child(div().w(px(1.)).h(px(18.)).mx(px(4.)).bg(c.line))
                            .child(
                                Button::new("forum-tag-all", "All")
                                    .flat()
                                    .toggled(all_selected)
                                    .height(px(24.))
                                    .padding_x(px(9.))
                                    .text_size(px(12.))
                                    .color(if all_selected { c.accent } else { c.ink })
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.set_tag_filter(None, cx);
                                    })),
                            )
                            .children(tag_chips)
                    }),
            )
            .when(self.composer_open, |this| {
                this.child(self.render_composer(window, cx))
            })
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .when(self.visible_ids.is_empty(), |this| {
                        this.child(
                            div()
                                .size_full()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(12.))
                                .text_color(c.faint)
                                .child(empty_msg),
                        )
                    })
                    .when(!self.visible_ids.is_empty(), |this| {
                        this.child(
                            list(self.list.clone(), cx.processor(Self::render_card)).size_full(),
                        )
                        .child(Scrollbar::new(
                            "forum-scroll",
                            ScrollSource::List(self.list.clone()),
                        ))
                    }),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_directory::threads::new_snowflake;
    use aaacord_types::{ForumTag, RoomKind, ThreadInfo};
    use chrono::Duration;
    use gpui::TestAppContext;
    use std::{cell::RefCell, rc::Rc};

    fn post(
        mins_created: i64,
        mins_last: i64,
        name: &str,
        author: &str,
        tags: &[&str],
        replies: u32,
        pinned: bool,
    ) -> ForumPostItem {
        let now = Utc::now();
        let id = new_snowflake(now - Duration::minutes(mins_created), replies as u64 + 1);
        let last_id = new_snowflake(now - Duration::minutes(mins_last), 99);
        let mut ch = Channel::new(id, name, RoomKind::Thread);
        ch.last_id = Some(last_id.into());
        ch.thread = Some(ThreadInfo {
            message_count: replies,
            applied_tags: tags.iter().map(|t| (*t).into()).collect(),
            ..Default::default()
        });
        ForumPostItem {
            channel: ch,
            author: author.into(),
            preview: format!("Preview for {name}"),
            unread: 0,
            loaded_messages: replies as usize + 1,
            pinned,
            media_tint: None,
            media_label: None,
        }
    }

    fn fixture() -> ForumViewModel {
        ForumViewModel {
            room_id: "forum-1".into(),
            room_name: "showcase".into(),
            topic: "Share builds".into(),
            is_media: false,
            can_post: true,
            forum: ForumInfo {
                tags: vec![
                    ForumTag {
                        id: "t-art".into(),
                        name: "Pixel Art".into(),
                        ..Default::default()
                    },
                    ForumTag {
                        id: "t-audio".into(),
                        name: "Audio".into(),
                        ..Default::default()
                    },
                ],
                ..Default::default()
            },
            posts: vec![
                post(120, 30, "Old busy post", "Mika", &["t-art"], 42, false),
                post(10, 10, "Brand new", "Rowan", &["t-audio"], 2, false),
                post(60, 2, "Recently active", "Tess", &["t-art"], 7, false),
                post(240, 200, "Pinned guide", "Nico", &["t-art"], 5, true),
            ],
        }
    }

    #[test]
    fn forum_filtering_sorting_and_validation() {
        let model = fixture();
        let (_, recent) = sorted_filtered_posts(
            &model.posts,
            &model.forum,
            "",
            None,
            ForumViewSort::RecentActivity,
        );
        assert_eq!(&*recent[0].channel.name, "Pinned guide");
        assert_eq!(&*recent[1].channel.name, "Recently active");
        assert_eq!(&*recent[2].channel.name, "Brand new");

        let (_, newest) =
            sorted_filtered_posts(&model.posts, &model.forum, "", None, ForumViewSort::Newest);
        assert_eq!(&*newest[0].channel.name, "Pinned guide");
        assert_eq!(&*newest[1].channel.name, "Brand new");

        let (_, active) = sorted_filtered_posts(
            &model.posts,
            &model.forum,
            "",
            None,
            ForumViewSort::MostActive,
        );
        assert_eq!(&*active[1].channel.name, "Old busy post");

        let art_id: Id = "t-art".into();
        let (_, tagged) = sorted_filtered_posts(
            &model.posts,
            &model.forum,
            "mika",
            Some(&art_id),
            ForumViewSort::RecentActivity,
        );
        assert_eq!(tagged.len(), 1);
        assert_eq!(&*tagged[0].channel.name, "Old busy post");

        assert!(validate_new_post("", "hi", &[]).is_some());
        assert!(validate_new_post("ok", "", &[]).is_some());
        let six_tags: Vec<Id> = (0..6).map(|i| format!("t{i}").into()).collect();
        assert!(validate_new_post("ok", "hi", &six_tags).is_some());
        assert!(validate_new_post("ok", "hi", &six_tags[..5]).is_none());
    }

    #[gpui::test]
    fn forum_view_filters_and_submits_new_post(cx: &mut TestAppContext) {
        let model = fixture();
        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let window = cx.add_window(|window, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            ForumView::new(model, window, cx)
        });
        window
            .update(cx, |v, window, cx| {
                cx.subscribe(&cx.entity(), move |_, _, event: &ForumEvent, _| {
                    log.borrow_mut().push(event.clone());
                })
                .detach();
                v.set_tag_filter(Some("t-audio".into()), cx);
                assert_eq!(v.visible_ids().len(), 1);
                v.set_composer_open(true, cx);
                assert!(!v.submit_new_post(cx));
                assert!(v.draft_error().is_some());
                v.set_draft("Shader notes", "Testing dithering.", window, cx);
                v.toggle_draft_tag("t-art".into(), cx);
                assert!(v.submit_new_post(cx));
                assert!(!v.composer_open());
            })
            .unwrap();
        assert!(events.borrow().iter().any(|ev| matches!(
            ev,
            ForumEvent::CreatePost { draft } if draft.name == "Shader notes" && draft.tags.len() == 1
        )));
    }
}
