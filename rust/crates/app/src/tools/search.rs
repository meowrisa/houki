//! Message Search view.
//!
//! Filters loaded messages locally with [`aaacord_content::search::MessageFilter`],
//! supports server/pins/bookmarks/activity scopes, filter chips, pagination and
//! emits [`SearchEvent::Jump`] to route to `StoreEvent::Reveal`.

use crate::messages::locale::DateLocale;
use crate::{
    theme::theme,
    ui::{Button, Dropdown, DropdownEvent, ScrollSource, Scrollbar, text_field},
};
use aaacord_content::{
    plain::{SPOILER_PREVIEW, post_preview},
    search::{MessageFilter, SearchRoom},
    times::TimestampStyle,
};
use aaacord_types::{Id, Post};
use chrono::Local;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ListAlignment, ListState,
    MouseButton, ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, Subscription, Window, div, list, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};

/// Maximum local hits kept from a single conversation search.
pub const MAX_LOCAL_HITS: usize = 500;
/// Default page size, matching Discord's search page offset step.
pub const DEFAULT_PAGE_SIZE: usize = 25;

/// Quick filter chips shown below the search bar.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FilterChip {
    pub label: &'static str,
    pub insert: &'static str,
    pub description: &'static str,
}

pub const FILTER_CHIPS: [FilterChip; 6] = [
    FilterChip {
        label: "from:",
        insert: "from:",
        description: "Filter by author name, handle, ID, or me",
    },
    FilterChip {
        label: "in:",
        insert: "in:",
        description: "Filter by channel or server name",
    },
    FilterChip {
        label: "has:",
        insert: "has:",
        description: "image, file, link, embed, reaction, or reply",
    },
    FilterChip {
        label: "before:",
        insert: "before:",
        description: "Messages before YYYY-MM-DD",
    },
    FilterChip {
        label: "after:",
        insert: "after:",
        description: "Messages after YYYY-MM-DD",
    },
    FilterChip {
        label: "pinned:",
        insert: "is:pinned ",
        description: "Only pinned messages (uses is:pinned)",
    },
];

/// Scope where a search looks.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum SearchArea {
    #[default]
    LoadedMessages,
    ChannelPins,
    Server,
    Bookmarks,
    Activity,
}

impl SearchArea {
    pub const ALL: [SearchArea; 5] = [
        SearchArea::LoadedMessages,
        SearchArea::Bookmarks,
        SearchArea::Activity,
        SearchArea::ChannelPins,
        SearchArea::Server,
    ];

    pub fn label(self) -> &'static str {
        match self {
            SearchArea::LoadedMessages => "Loaded messages",
            SearchArea::ChannelPins => "Channel pins",
            SearchArea::Server => "Discord server",
            SearchArea::Bookmarks => "Bookmarks",
            SearchArea::Activity => "Activity",
        }
    }

    pub fn instructions(self, channel_label: Option<&str>, group_name: Option<&str>) -> String {
        match self {
            SearchArea::Server => format!(
                "Search {} on Discord. Only results in visible channels are listed.",
                group_name.unwrap_or("this server")
            ),
            SearchArea::Bookmarks => {
                "Only channel and message IDs are saved. Reopen the server to jump to a bookmark."
                    .into()
            }
            SearchArea::ChannelPins => format!(
                "Pinned messages in {}. Use Search to refresh the list.",
                channel_label.unwrap_or("this channel")
            ),
            SearchArea::Activity => {
                "Recent direct messages and mentions received while connected.".into()
            }
            SearchArea::LoadedMessages => {
                "Combine words with from:me, in:general, has:image, is:pinned or before:2026-12-31. Use quotes for a phrase."
                    .into()
            }
        }
    }
}

/// One searchable message entry passed in by the host.
#[derive(Clone, Debug, PartialEq)]
pub struct SearchHit {
    /// `None` when a bookmark references an unloaded channel.
    pub room_id: Option<Id>,
    pub room_label: String,
    pub room_group: String,
    pub dm: bool,
    pub channel_id: Id,
    pub message_id: Id,
    /// `None` for unloaded bookmarks.
    pub post: Option<Post>,
}

impl SearchHit {
    pub fn title(&self) -> String {
        let location = if self.room_id.is_none() {
            "Unloaded channel".to_owned()
        } else {
            format!("{}   /   {}", self.room_group, self.room_label)
        };
        match &self.post {
            Some(post) => format!("{location}   ·   {}", post.author),
            None => location,
        }
    }

    pub fn snippet(&self) -> String {
        match &self.post {
            None => format!("Message {}   ·   Jump to load", self.message_id),
            Some(post) if post.text.contains("||") => {
                format!("{SPOILER_PREVIEW}   ·   Jump to reveal in chat")
            }
            Some(post) => post_preview(post),
        }
    }

    pub fn time_label(&self) -> String {
        self.post
            .as_ref()
            .map(|post| {
                let local = post.at.with_timezone(&Local).naive_local();
                DateLocale::system().timestamp(
                    local,
                    TimestampStyle::ShortDateTime,
                    false,
                    post.at,
                    chrono::Utc::now(),
                )
            })
            .unwrap_or_default()
    }

    pub fn can_jump(&self) -> bool {
        self.room_id.is_some()
    }

    fn as_room(&self) -> SearchRoom<'_> {
        SearchRoom {
            id: self.room_id.as_deref().unwrap_or(&*self.channel_id),
            label: &self.room_label,
            group: &self.room_group,
            dm: self.dm,
        }
    }
}

/// Plain view-model input for [`SearchView`].
#[derive(Clone, Debug, Default)]
pub struct SearchViewModel {
    pub self_id: Id,
    pub active_channel_label: Option<String>,
    pub active_group_name: Option<String>,
    pub areas: Vec<SearchArea>,
    pub initial_area: SearchArea,
    pub initial_query: String,
    pub loaded: Vec<SearchHit>,
    pub pins: Vec<SearchHit>,
    pub bookmarks: Vec<SearchHit>,
    pub activity: Vec<SearchHit>,
    pub server_results: Vec<SearchHit>,
    pub server_total: Option<usize>,
    pub page_size: usize,
    pub status_override: Option<String>,
    pub error: Option<String>,
}

impl SearchViewModel {
    pub fn available_areas(&self) -> Vec<SearchArea> {
        if self.areas.is_empty() {
            SearchArea::ALL.to_vec()
        } else {
            self.areas.clone()
        }
    }

    pub fn effective_page_size(&self) -> usize {
        if self.page_size == 0 {
            DEFAULT_PAGE_SIZE
        } else {
            self.page_size
        }
    }
}

/// Events emitted by [`SearchView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SearchEvent {
    /// Route to `StoreEvent::Reveal { room, message }`.
    Jump {
        room: Id,
        message: Id,
    },
    /// Remove a bookmark entry from settings/layout.
    RemoveBookmark {
        channel: Id,
        message: Id,
    },
    /// Request a remote guild search page when `area == SearchArea::Server`.
    RequestServerSearch {
        query: String,
        offset: usize,
    },
    /// Request a refresh of channel pins.
    RefreshPins,
    Close,
}

/// Rewrites `pinned:` shorthand (`pinned:`, `pinned:true`, `pinned:yes`) into `is:pinned`
/// so [`aaacord_content::search::MessageFilter`] evaluates it directly.
pub fn normalize_search_query(query: &str) -> String {
    let mut out = Vec::new();
    for token in query.split_whitespace() {
        let lower = token.to_ascii_lowercase();
        if matches!(lower.as_str(), "pinned:" | "pinned:true" | "pinned:yes") {
            out.push("is:pinned");
        } else {
            out.push(token);
        }
    }
    out.join(" ")
}

/// Appends a chip token cleanly, preserving trailing spaces when the chip expects a value.
pub fn append_chip(current: &str, chip: FilterChip) -> String {
    let trimmed = current.trim_end();
    if trimmed.is_empty() {
        chip.insert.to_owned()
    } else if chip.insert.ends_with(' ') && trimmed.contains(chip.insert.trim()) {
        current.to_owned()
    } else {
        format!("{trimmed} {}", chip.insert)
    }
}

/// Runs the local [`MessageFilter`] against `source`, keeping newest first and capped at `limit`.
pub fn filter_hits(
    source: &[SearchHit],
    area: SearchArea,
    raw_query: &str,
    self_id: &str,
    limit: usize,
) -> Vec<SearchHit> {
    let normalized = normalize_search_query(raw_query.trim());
    let filter = MessageFilter::new(&normalized, self_id);
    let mut hits: Vec<SearchHit> = source
        .iter()
        .filter(|hit| {
            if filter.is_empty() {
                return true;
            }
            match &hit.post {
                Some(post) => filter.matches(hit.as_room(), post, &Local),
                None if area == SearchArea::Bookmarks => hit
                    .room_label
                    .to_lowercase()
                    .contains(&normalized.to_lowercase()),
                None => false,
            }
        })
        .cloned()
        .collect();
    if area == SearchArea::LoadedMessages {
        hits.sort_by(|a, b| {
            let ta = a.post.as_ref().map(|p| p.at);
            let tb = b.post.as_ref().map(|p| p.at);
            tb.cmp(&ta)
        });
    }
    hits.truncate(limit);
    hits
}

pub struct SearchView {
    model: SearchViewModel,
    areas: Vec<SearchArea>,
    area: SearchArea,
    scope: Entity<Dropdown>,
    query_input: Entity<InputState>,
    results: Vec<SearchHit>,
    page: usize,
    page_size: usize,
    selected: Option<usize>,
    list: ListState,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SearchEvent> for SearchView {}

impl Focusable for SearchView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SearchView {
    pub fn new(model: SearchViewModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let areas = model.available_areas();
        let initial_index = areas
            .iter()
            .position(|&a| a == model.initial_area)
            .unwrap_or(0);
        let area = areas
            .get(initial_index)
            .copied()
            .unwrap_or(SearchArea::LoadedMessages);
        let page_size = model.effective_page_size();
        let scope = cx.new(|cx| {
            Dropdown::new(
                "Search area",
                areas.iter().map(|a| a.label()),
                initial_index,
                cx,
            )
            .width(px(155.))
        });
        let initial_query = model.initial_query.clone();
        let query_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("Search messages");
            if !initial_query.is_empty() {
                input.set_value(initial_query, window, cx);
            }
            input
        });
        let scope_sub = cx.subscribe(&scope, |this, _, event: &DropdownEvent, cx| {
            if let Some(&next_area) = this.areas.get(event.0) {
                this.set_area(next_area, cx);
            }
        });
        let input_sub = cx.subscribe_in(
            &query_input,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.run_search(cx);
                }
            },
        );
        let mut view = Self {
            model,
            areas,
            area,
            scope,
            query_input,
            results: Vec::new(),
            page: 0,
            page_size,
            selected: None,
            list: ListState::new(0, ListAlignment::Top, px(52.)),
            focus: cx.focus_handle(),
            _subscriptions: vec![scope_sub, input_sub],
        };
        view.recompute_results(cx);
        view
    }

    pub fn area(&self) -> SearchArea {
        self.area
    }

    pub fn results(&self) -> &[SearchHit] {
        &self.results
    }

    pub fn page(&self) -> usize {
        self.page
    }

    pub fn total_pages(&self) -> usize {
        let total = self.total_count();
        total.max(1).div_ceil(self.page_size)
    }

    pub fn total_count(&self) -> usize {
        if self.area == SearchArea::Server {
            self.model.server_total.unwrap_or(self.results.len())
        } else {
            self.results.len()
        }
    }

    pub fn page_slice(&self) -> &[SearchHit] {
        if self.area == SearchArea::Server {
            return &self.results;
        }
        let start = self.page.saturating_mul(self.page_size);
        let end = (start + self.page_size).min(self.results.len());
        if start >= self.results.len() {
            &[]
        } else {
            &self.results[start..end]
        }
    }

    pub fn selected_hit(&self) -> Option<&SearchHit> {
        self.selected.and_then(|idx| self.page_slice().get(idx))
    }

    pub fn query(&self, cx: &App) -> String {
        self.query_input.read(cx).value().to_string()
    }

    pub fn set_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let q = query.into();
        self.query_input.update(cx, |input, cx| {
            input.set_value(q, window, cx);
        });
        self.run_search(cx);
    }

    pub fn apply_chip(&mut self, chip: FilterChip, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.query(cx);
        let next = append_chip(&current, chip);
        self.query_input.update(cx, |input, cx| {
            input.set_value(next, window, cx);
            input.focus(window, cx);
        });
        if chip.insert.ends_with(' ') {
            self.run_search(cx);
        } else {
            cx.notify();
        }
    }

    pub fn set_area(&mut self, area: SearchArea, cx: &mut Context<Self>) {
        self.area = area;
        self.page = 0;
        self.selected = None;
        self.recompute_results(cx);
    }

    pub fn replace_model(&mut self, model: SearchViewModel, cx: &mut Context<Self>) {
        self.page_size = model.effective_page_size();
        self.model = model;
        self.recompute_results(cx);
    }

    pub fn run_search(&mut self, cx: &mut Context<Self>) {
        self.page = 0;
        self.selected = None;
        if self.area == SearchArea::Server {
            let query = self.query(cx).trim().to_owned();
            if !query.is_empty() {
                cx.emit(SearchEvent::RequestServerSearch { query, offset: 0 });
            }
        } else if self.area == SearchArea::ChannelPins {
            cx.emit(SearchEvent::RefreshPins);
        }
        self.recompute_results(cx);
    }

    pub fn prev_page(&mut self, cx: &mut Context<Self>) {
        if self.page == 0 {
            return;
        }
        self.page -= 1;
        self.selected = None;
        if self.area == SearchArea::Server {
            let query = self.query(cx).trim().to_owned();
            cx.emit(SearchEvent::RequestServerSearch {
                query,
                offset: self.page * self.page_size,
            });
        }
        self.reset_list();
        cx.notify();
    }

    pub fn next_page(&mut self, cx: &mut Context<Self>) {
        if self.page + 1 >= self.total_pages() {
            return;
        }
        self.page += 1;
        self.selected = None;
        if self.area == SearchArea::Server {
            let query = self.query(cx).trim().to_owned();
            cx.emit(SearchEvent::RequestServerSearch {
                query,
                offset: self.page * self.page_size,
            });
        }
        self.reset_list();
        cx.notify();
    }

    pub fn select(&mut self, index: usize, cx: &mut Context<Self>) {
        if index < self.page_slice().len() {
            self.selected = Some(index);
            self.list.scroll_to_reveal_item(index);
            cx.notify();
        }
    }

    pub fn jump_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(hit) = self.selected_hit()
            && let Some(room) = hit.room_id.clone()
        {
            cx.emit(SearchEvent::Jump {
                room,
                message: hit.message_id.clone(),
            });
        }
    }

    pub fn remove_selected_bookmark(&mut self, cx: &mut Context<Self>) {
        if self.area != SearchArea::Bookmarks {
            return;
        }
        if let Some(hit) = self.selected_hit().cloned() {
            self.model
                .bookmarks
                .retain(|b| !(b.channel_id == hit.channel_id && b.message_id == hit.message_id));
            cx.emit(SearchEvent::RemoveBookmark {
                channel: hit.channel_id,
                message: hit.message_id,
            });
            self.recompute_results(cx);
        }
    }

    fn recompute_results(&mut self, cx: &mut Context<Self>) {
        let query = self.query(cx);
        self.results = match self.area {
            SearchArea::Server => self.model.server_results.clone(),
            SearchArea::LoadedMessages => filter_hits(
                &self.model.loaded,
                self.area,
                &query,
                &self.model.self_id,
                MAX_LOCAL_HITS,
            ),
            SearchArea::ChannelPins => filter_hits(
                &self.model.pins,
                self.area,
                &query,
                &self.model.self_id,
                MAX_LOCAL_HITS,
            ),
            SearchArea::Bookmarks => filter_hits(
                &self.model.bookmarks,
                self.area,
                &query,
                &self.model.self_id,
                MAX_LOCAL_HITS,
            ),
            SearchArea::Activity => filter_hits(
                &self.model.activity,
                self.area,
                &query,
                &self.model.self_id,
                MAX_LOCAL_HITS,
            ),
        };
        let max_page = self.total_pages().saturating_sub(1);
        if self.page > max_page {
            self.page = max_page;
        }
        self.reset_list();
        cx.notify();
    }

    fn reset_list(&mut self) {
        self.list.reset(self.page_slice().len());
    }

    fn status_text(&self) -> String {
        if let Some(error) = &self.model.error {
            return error.clone();
        }
        if let Some(status) = &self.model.status_override {
            return status.clone();
        }
        let total = self.total_count();
        if total == 0 {
            return "No matches".into();
        }
        if total == MAX_LOCAL_HITS && self.area == SearchArea::LoadedMessages {
            return format!("Showing the newest {MAX_LOCAL_HITS} matches");
        }
        if total > self.page_size {
            let start = self.page * self.page_size + 1;
            let end = (start + self.page_slice().len()).saturating_sub(1);
            return format!("{start}–{end} of {total} messages");
        }
        if total == 1 {
            "1 message".into()
        } else {
            format!("{total} messages")
        }
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => {
                cx.stop_propagation();
                cx.emit(SearchEvent::Close);
            }
            "down" => {
                let len = self.page_slice().len();
                if len > 0 {
                    cx.stop_propagation();
                    let next = self.selected.map_or(0, |i| (i + 1).min(len - 1));
                    self.select(next, cx);
                }
            }
            "up" => {
                let len = self.page_slice().len();
                if len > 0 {
                    cx.stop_propagation();
                    let next = self.selected.map_or(0, |i| i.saturating_sub(1));
                    self.select(next, cx);
                }
            }
            "enter" if self.selected.is_some() => {
                cx.stop_propagation();
                self.jump_selected(cx);
            }
            _ => {}
        }
    }

    fn render_row(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let Some(hit) = self.page_slice().get(index).cloned() else {
            return div().into_any_element();
        };
        let selected = self.selected == Some(index);
        let title = hit.title();
        let snippet = hit.snippet();
        let time = hit.time_label();
        div()
            .id(("search-hit", index))
            .role(Role::ListBoxOption)
            .aria_label(format!("{title}. {snippet}"))
            .aria_selected(selected)
            .w_full()
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(c.line)
            .bg(if selected {
                c.selection
            } else {
                gpui::Hsla::transparent_black()
            })
            .hover(move |style| style.bg(if selected { c.selection } else { c.hover }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &gpui::MouseDownEvent, _, cx| {
                    this.select(index, cx);
                    if event.click_count >= 2 {
                        this.jump_selected(cx);
                    }
                }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mb(px(2.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .text_color(c.accent)
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(c.faint)
                            .child(time),
                    ),
            )
            .child(
                div()
                    .w_full()
                    .text_size(px(13.))
                    .line_height(px(18.))
                    .max_h(px(36.))
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_color(c.ink)
                    .child(snippet),
            )
            .into_any_element()
    }
}

impl Render for SearchView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let instructions = self.area.instructions(
            self.model.active_channel_label.as_deref(),
            self.model.active_group_name.as_deref(),
        );
        let can_jump = self.selected_hit().is_some_and(SearchHit::can_jump);
        let has_selection = self.selected_hit().is_some();
        let total_pages = self.total_pages();
        let show_paging = self.total_count() > self.page_size;
        let status = self.status_text();
        let status_color = if self.model.error.is_some() {
            c.danger
        } else {
            c.ink
        };

        let chips = FILTER_CHIPS.iter().copied().enumerate().map(|(i, chip)| {
            Button::new(("search-chip", i), chip.label)
                .height(px(20.))
                .text_size(px(11.))
                .padding_x(px(7.))
                .tooltip(chip.description)
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.apply_chip(chip, window, cx);
                }))
        });

        let top_bar = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_h(px(40.))
            .px(px(9.))
            .py(px(7.))
            .bg(c.bar)
            .border_b_1()
            .border_color(c.line)
            .child(self.scope.clone())
            .child(div().flex_1().min_w_0().child(text_field(
                &self.query_input,
                "Search messages",
                false,
                window,
                cx,
            )))
            .child(
                Button::new("search-go", "Search")
                    .width(px(78.))
                    .on_click(cx.listener(|this, _, _, cx| this.run_search(cx))),
            );

        let info_bar = div()
            .flex()
            .flex_col()
            .gap(px(5.))
            .px(px(10.))
            .py(px(6.))
            .bg(c.panel)
            .border_b_1()
            .border_color(c.line)
            .child(
                div()
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .text_color(c.faint)
                    .child(SharedString::from(instructions)),
            )
            .child(div().flex().flex_wrap().gap(px(4.)).children(chips));

        let body = div()
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .bg(c.panel)
            .when(self.page_slice().is_empty(), |this| {
                this.child(
                    div()
                        .size_full()
                        .flex()
                        .items_center()
                        .justify_center()
                        .text_size(px(13.))
                        .text_color(c.faint)
                        .child(
                            if self.area == SearchArea::Server && self.query(cx).trim().is_empty() {
                                "Press Search to send the query to Discord."
                            } else {
                                "No matching messages"
                            },
                        ),
                )
            })
            .when(!self.page_slice().is_empty(), |this| {
                this.child(
                    div()
                        .id("search-results")
                        .role(Role::ListBox)
                        .aria_label("Matching messages")
                        .size_full()
                        .child(list(self.list.clone(), cx.processor(Self::render_row)).size_full()),
                )
                .child(Scrollbar::new(
                    "search-scroll",
                    ScrollSource::List(self.list.clone()),
                ))
            });

        let bottom_bar = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .min_h(px(40.))
            .px(px(10.))
            .py(px(6.))
            .bg(c.bar)
            .border_t_1()
            .border_color(c.line)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(status_color)
                    .child(status),
            )
            .when(show_paging, |this| {
                this.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .child(
                            Button::new("search-prev", "Prev")
                                .width(px(54.))
                                .disabled(self.page == 0)
                                .on_click(cx.listener(|this, _, _, cx| this.prev_page(cx))),
                        )
                        .child(
                            div()
                                .px(px(4.))
                                .text_size(px(11.))
                                .text_color(c.faint)
                                .child(format!("{} / {total_pages}", self.page + 1)),
                        )
                        .child(
                            Button::new("search-next", "Next")
                                .width(px(54.))
                                .disabled(self.page + 1 >= total_pages)
                                .on_click(cx.listener(|this, _, _, cx| this.next_page(cx))),
                        ),
                )
            })
            .when(self.area == SearchArea::Bookmarks, |this| {
                this.child(
                    Button::new("search-remove", "Remove")
                        .width(px(72.))
                        .disabled(!has_selection)
                        .on_click(cx.listener(|this, _, _, cx| this.remove_selected_bookmark(cx))),
                )
            })
            .child(
                Button::new("search-jump", "Jump")
                    .width(px(76.))
                    .disabled(!can_jump)
                    .on_click(cx.listener(|this, _, _, cx| this.jump_selected(cx))),
            )
            .child(
                Button::new("search-close", "Close")
                    .width(px(64.))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SearchEvent::Close))),
            );

        div()
            .id("search-view")
            .role(Role::Dialog)
            .aria_label("Find messages")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(top_bar)
            .child(info_bar)
            .child(body)
            .child(bottom_bar)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::{Duration, Utc};
    use gpui::TestAppContext;
    use std::{cell::RefCell, rc::Rc};

    fn make_hit(
        id: &str,
        author: &str,
        room_label: &str,
        room_group: &str,
        text: &str,
        minutes_ago: i64,
        pinned: bool,
    ) -> SearchHit {
        let mut post = Post::new(
            id,
            author.to_lowercase(),
            author,
            text,
            Utc::now() - Duration::minutes(minutes_ago),
        );
        post.pinned = pinned;
        SearchHit {
            room_id: Some(format!("{room_group}/{room_label}").into()),
            room_label: room_label.into(),
            room_group: room_group.into(),
            dm: room_group == "Direct Messages",
            channel_id: format!("ch-{room_label}").into(),
            message_id: id.into(),
            post: Some(post),
        }
    }

    #[test]
    fn query_normalization_and_chips_work_with_content_search() {
        assert_eq!(normalize_search_query("pinned: hello"), "is:pinned hello");
        assert_eq!(normalize_search_query("pinned:true"), "is:pinned");
        assert_eq!(
            append_chip("from:Mika", FILTER_CHIPS[5]),
            "from:Mika is:pinned "
        );
        assert_eq!(
            append_chip("from:Mika is:pinned", FILTER_CHIPS[5]),
            "from:Mika is:pinned"
        );

        let hits = vec![
            make_hit("1", "Mika", "#pixel-art", "Studio", "Frame 18", 20, true),
            make_hit("2", "Rowan", "#general", "Studio", "Build notes", 10, false),
            make_hit(
                "3",
                "Mika",
                "Mika",
                "Direct Messages",
                "Secret ||spoiler|| text",
                5,
                false,
            ),
        ];
        let by_author = filter_hits(&hits, SearchArea::LoadedMessages, "from:Mika", "me", 500);
        assert_eq!(by_author.len(), 2);
        assert_eq!(&*by_author[0].message_id, "3");
        assert!(by_author[0].snippet().contains(SPOILER_PREVIEW));

        let pinned = filter_hits(&hits, SearchArea::LoadedMessages, "pinned:", "me", 500);
        assert_eq!(pinned.len(), 1);
        assert_eq!(&*pinned[0].message_id, "1");

        let in_channel = filter_hits(
            &hits,
            SearchArea::LoadedMessages,
            "in:general build",
            "me",
            500,
        );
        assert_eq!(in_channel.len(), 1);
        assert_eq!(&*in_channel[0].message_id, "2");
    }

    #[gpui::test]
    fn search_view_paginates_and_emits_jump_event(cx: &mut TestAppContext) {
        let loaded: Vec<SearchHit> = (0..5)
            .map(|i| {
                make_hit(
                    &format!("m{i}"),
                    "Mika",
                    "#pixel-art",
                    "Studio",
                    &format!("Message {i}"),
                    i64::from(i) * 5,
                    i == 0,
                )
            })
            .collect();
        let model = SearchViewModel {
            self_id: "me".into(),
            loaded,
            page_size: 2,
            ..Default::default()
        };
        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let handle = cx.add_window(|window, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            SearchView::new(model, window, cx)
        });
        handle
            .update(cx, |v, _, cx| {
                cx.subscribe(&cx.entity(), move |_, _, event: &SearchEvent, _| {
                    log.borrow_mut().push(event.clone());
                })
                .detach();
                assert_eq!(v.results().len(), 5);
                assert_eq!(v.total_pages(), 3);
                assert_eq!(v.page_slice().len(), 2);
                v.next_page(cx);
                assert_eq!(v.page(), 1);
                assert_eq!(&*v.page_slice()[0].message_id, "m2");
                v.select(0, cx);
                v.jump_selected(cx);
                v.prev_page(cx);
                assert_eq!(v.page(), 0);
            })
            .unwrap();
        assert_eq!(
            *events.borrow(),
            vec![SearchEvent::Jump {
                room: "Studio/#pixel-art".into(),
                message: "m2".into(),
            }]
        );
    }
}
