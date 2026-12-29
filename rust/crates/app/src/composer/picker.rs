//! The emoji picker. A view of its own, so reactions can use it
//! as well as the composer: create it, show it where needed and subscribe to
//! [`PickerEvent`].
//!
//! Only the rows on screen are built, so artwork is asked for emoji by emoji as
//! they scroll into view.

use crate::{
    icons::{glyph, symbol},
    media,
    store::{Store, StoreEvent},
    theme::theme,
    ui::{
        MenuEvent, MenuItem, MenuView, ScrollSource, Scrollbar, context_menu_layer,
        open_context_menu, tooltip,
    },
};
use aaacord_content::emoji::{EmojiEntry, common_entries, custom_entries, entry_for};
use aaacord_state::IndexMap;
use aaacord_types::{CustomEmoji, Id};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, ImageSource, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    MouseButton, MouseDownEvent, ParentElement as _, Pixels, Point, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div, img, list,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{
    Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp,
};

/// Cells in a row.
pub const COLUMNS: usize = 7;
const CELL: f32 = 36.;
const SIDEBAR: f32 = 148.;
const GAP: f32 = 7.;
const GRID: f32 = 288.;
const HEIGHT: f32 = 260.;
/// Width of the picker including its padding and border.
pub const WIDTH: f32 = SIDEBAR + GAP + GRID + 18.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerEvent {
    /// A Unicode sequence or custom token. Its use is already recorded.
    Chosen(SharedString),
    /// Switch to GIFs, Stickers, or Emoji tab.
    SwitchTab(crate::tools::PickerTab),
    Dismissed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Category {
    All,
    Frequent,
    Favorites,
    Server(Id),
}

#[derive(Clone, Debug, PartialEq)]
enum Row {
    Heading(SharedString),
    /// A run of `entries`, at most [`COLUMNS`] long.
    Cells(std::ops::Range<usize>),
    Note(&'static str),
}

/// A movement of the keyboard selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Step {
    Left,
    Right,
    Up,
    Down,
}

/// What the grid shows: entries in display order and the rows laid over them.
#[derive(Default)]
struct Grid {
    entries: Vec<EmojiEntry>,
    rows: Vec<Row>,
}

impl Grid {
    fn section(&mut self, title: &str, entries: Vec<EmojiEntry>) {
        if entries.is_empty() {
            return;
        }
        if !title.is_empty() {
            self.rows.push(Row::Heading(title.to_owned().into()));
        }
        let start = self.entries.len();
        self.entries.extend(entries);
        let end = self.entries.len();
        self.rows.extend(
            (start..end)
                .step_by(COLUMNS)
                .map(|at| Row::Cells(at..(at + COLUMNS).min(end))),
        );
    }

    fn row_of(&self, entry: usize) -> Option<usize> {
        self.rows
            .iter()
            .position(|row| matches!(row, Row::Cells(cells) if cells.contains(&entry)))
    }

    /// The entry reached from `from`, keeping the column across sections.
    fn step(&self, from: usize, step: Step) -> usize {
        let last = self.entries.len().saturating_sub(1);
        match step {
            Step::Left => from.saturating_sub(1),
            Step::Right => (from + 1).min(last),
            Step::Up | Step::Down => {
                let Some(row) = self.row_of(from) else {
                    return from;
                };
                let column = match &self.rows[row] {
                    Row::Cells(cells) => from - cells.start,
                    _ => return from,
                };
                let cells = |row: &Row| match row {
                    Row::Cells(cells) => Some(cells.start + column.min(cells.len() - 1)),
                    _ => None,
                };
                let found = if step == Step::Up {
                    self.rows[..row].iter().rev().find_map(cells)
                } else {
                    self.rows[row + 1..].iter().find_map(cells)
                };
                found.unwrap_or(from)
            }
        }
    }
}

/// A server with emoji of its own.
struct Server {
    id: Id,
    name: SharedString,
    emojis: Vec<EmojiEntry>,
}

/// Frequently used tokens, most used first, at most 32.
fn frequent(usage: &IndexMap<String, i32>) -> Vec<EmojiEntry> {
    let mut used: Vec<_> = usage.iter().filter(|&(_, &count)| count > 0).collect();
    used.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    used.into_iter()
        .take(32)
        .map(|(token, _)| entry_for(token))
        .collect()
}

/// Counts one use, keeping the 200 most used tokens.
pub fn record_usage(usage: &mut IndexMap<String, i32>, token: &str) {
    let count = usage.entry(token.to_owned()).or_default();
    *count = count.saturating_add(1);
    if usage.len() <= 200 {
        return;
    }
    let mut stale: Vec<_> = usage.iter().map(|(t, &c)| (c, t.clone())).collect();
    stale.sort();
    for (_, token) in stale.into_iter().take(usage.len() - 200) {
        usage.shift_remove(&token);
    }
}

pub struct EmojiPicker {
    store: Entity<Store>,
    /// The group whose emoji come first.
    current: Option<Id>,
    /// GIF and sticker tabs above the search box; reactions have none.
    tabs: bool,
    search: Entity<InputState>,
    category: Category,
    servers: Vec<Server>,
    grid: Grid,
    list: ListState,
    selected: Option<usize>,
    menu: Option<(Entity<MenuView>, Subscription)>,
    #[cfg(test)]
    cells_built: std::collections::HashSet<usize>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PickerEvent> for EmojiPicker {}

impl Focusable for EmojiPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }
}

impl EmojiPicker {
    pub fn new(
        store: Entity<Store>,
        current: Option<Id>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search emojis"));
        let typed = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.rebuild(false, cx);
            }
        });
        let changed = cx.subscribe(&store, |this, _, event: &StoreEvent, cx| {
            if *event == StoreEvent::Settings {
                this.rebuild(true, cx);
            }
        });
        let mut picker = Self {
            store,
            current,
            tabs: true,
            search,
            category: Category::All,
            servers: Vec::new(),
            grid: Grid::default(),
            list: ListState::new(0, ListAlignment::Top, px(CELL)),
            selected: None,
            menu: None,
            #[cfg(test)]
            cells_built: std::collections::HashSet::new(),
            _subscriptions: vec![typed, changed],
        };
        picker.collect_servers(cx);
        picker.rebuild(false, cx);
        picker
    }

    /// Hides the GIF and sticker tabs, as the picker for a reaction does.
    pub fn without_tabs(mut self) -> Self {
        self.tabs = false;
        self
    }

    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        let handle = self.focus_handle(cx);
        window.focus(&handle, cx);
    }

    /// The emoji shown, in order.
    pub fn entries(&self) -> &[EmojiEntry] {
        &self.grid.entries
    }

    pub fn selected(&self) -> Option<&EmojiEntry> {
        self.selected.and_then(|at| self.grid.entries.get(at))
    }

    /// Distinct cells built since the last rebuild, to show the grid is virtualised.
    #[cfg(test)]
    pub(crate) fn cells_built(&self) -> usize {
        self.cells_built.len()
    }

    pub fn set_category(&mut self, category: Category, cx: &mut Context<Self>) {
        self.category = category;
        self.rebuild(false, cx);
    }

    /// Whether the favorites menu is open, during which presses outside the
    /// picker belong to it.
    pub fn menu_open(&self) -> bool {
        self.menu.is_some()
    }

    fn collect_servers(&mut self, cx: &mut Context<Self>) {
        let workspace = self.store.read(cx).workspace();
        let mut groups: Vec<_> = workspace
            .groups()
            .iter()
            .filter(|g| !g.emojis.is_empty())
            .collect();
        groups.sort_by_key(|g| self.current.as_ref() != Some(&g.id));
        self.servers = groups
            .into_iter()
            .map(|g| Server {
                id: g.id.clone(),
                name: g.name.to_string().into(),
                emojis: custom_entries(&g.emojis),
            })
            .collect();
    }

    fn query(&self, cx: &App) -> String {
        self.search.read(cx).value().trim().to_owned()
    }

    /// Lays the grid out again. `keep` holds the scroll position and selection.
    fn rebuild(&mut self, keep: bool, cx: &mut Context<Self>) {
        let query = self.query(cx);
        let mut grid = Grid::default();
        if !query.is_empty() {
            for server in &self.servers {
                let found = server.emojis.iter().filter(|e| e.matches(&query));
                grid.section(&server.name, found.cloned().collect());
            }
            let common = common_entries().into_iter().filter(|e| e.matches(&query));
            grid.section("Common", common.collect());
            if grid.entries.is_empty() {
                grid.rows.push(Row::Note("No emojis found"));
            }
        } else {
            let settings = self.store.read(cx).settings();
            match &self.category {
                Category::All => {
                    for server in &self.servers {
                        grid.section(&server.name, server.emojis.clone());
                    }
                    grid.section("Common", common_entries());
                }
                Category::Frequent => {
                    grid.section("Frequently Used", frequent(&settings.emoji_usage));
                    if grid.entries.is_empty() {
                        grid.rows.push(Row::Note("No frequently used emojis yet"));
                    }
                }
                Category::Favorites => {
                    let mut seen = std::collections::HashSet::new();
                    let favorites = settings.emoji_favorites.iter();
                    let entries = favorites
                        .filter(|t| seen.insert(t.as_str()))
                        .map(|t| entry_for(t))
                        .collect();
                    grid.section("Favorites", entries);
                    if grid.entries.is_empty() {
                        grid.rows
                            .push(Row::Note("Right-click an emoji to add it to favorites"));
                    }
                }
                Category::Server(id) => {
                    if let Some(server) = self.servers.iter().find(|s| s.id == *id) {
                        grid.section(&server.name, server.emojis.clone());
                    }
                }
            }
        }
        let top = self.list.logical_scroll_top();
        self.selected = match self.selected.filter(|_| keep) {
            Some(at) => Some(at.min(grid.entries.len().saturating_sub(1))),
            None => (!query.is_empty()).then_some(0),
        }
        .filter(|_| !grid.entries.is_empty());
        self.list.reset(grid.rows.len());
        if keep {
            self.list.scroll_to(top);
        }
        self.grid = grid;
        #[cfg(test)]
        self.cells_built.clear();
        cx.notify();
    }

    /// Moves the keyboard selection, starting at the first emoji.
    pub fn step(&mut self, step: Step, cx: &mut Context<Self>) {
        if self.grid.entries.is_empty() {
            return;
        }
        let next = match self.selected {
            Some(at) => self.grid.step(at, step),
            None => 0,
        };
        self.selected = Some(next);
        if let Some(row) = self.grid.row_of(next) {
            // Keep the heading in view with the first row of its section.
            let above = row > 0 && matches!(self.grid.rows[row - 1], Row::Heading(_));
            if above {
                self.list.scroll_to_reveal_item(row - 1);
            }
            self.list.scroll_to_reveal_item(row);
        }
        cx.notify();
    }

    fn choose(&mut self, at: usize, cx: &mut Context<Self>) {
        let Some(entry) = self.grid.entries.get(at) else {
            return;
        };
        let token: SharedString = entry.token.clone().into();
        self.store.update(cx, |store, cx| {
            store.configure(cx, |settings| {
                record_usage(&mut settings.emoji_usage, &token)
            });
        });
        cx.emit(PickerEvent::Chosen(token));
    }

    /// Adds the emoji to the favorites, or removes it.
    pub fn toggle_favorite(&mut self, token: &str, cx: &mut Context<Self>) {
        let token = token.to_owned();
        self.store.update(cx, |store, cx| {
            store.configure(cx, |settings| {
                let favorites = &mut settings.emoji_favorites;
                let before = favorites.len();
                favorites.retain(|t| *t != token);
                if favorites.len() == before {
                    favorites.push(token);
                }
            });
        });
    }

    fn open_menu(
        &mut self,
        token: SharedString,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let favorite = self
            .store
            .read(cx)
            .settings()
            .emoji_favorites
            .iter()
            .any(|t| *t == *token);
        let label = if favorite {
            "Remove from favorites"
        } else {
            "Add to favorites"
        };
        let entries = vec![MenuItem::new("favorite", label).into()];
        let menu = open_context_menu(entries, position, window, cx);
        let events = cx.subscribe(&menu, move |this, _, event: &MenuEvent, cx| {
            if matches!(event, MenuEvent::Activate(_)) {
                this.toggle_favorite(&token, cx);
            }
            this.menu = None;
            cx.notify();
        });
        self.menu = Some((menu, events));
        cx.notify();
    }

    /// The label of an entry for tooltips and screen readers.
    fn label(entry: &EmojiEntry) -> SharedString {
        match &entry.custom {
            Some(custom) => format!(":{}:", custom.name).into(),
            None => entry.name.clone().into(),
        }
    }

    fn cell(&mut self, at: usize, cx: &mut Context<Self>) -> AnyElement {
        #[cfg(test)]
        {
            self.cells_built.insert(at);
        }
        let entry = &self.grid.entries[at];
        let name = Self::label(entry);
        let token: SharedString = entry.token.clone().into();
        let art = match &entry.custom {
            Some(custom) => custom_art(custom, px(24.), cx),
            None => emoji_art(&entry.token, px(24.), cx),
        };
        let c = theme(cx).colors;
        let selected = self.selected == Some(at);
        div()
            .id(("emoji", at))
            .role(Role::Button)
            .aria_label(format!("Emoji {name}"))
            .size(px(34.))
            .m(px(1.))
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .rounded(px(2.))
            .when(selected, |this| this.bg(c.selection))
            .hover(move |style| style.bg(c.hover))
            .tooltip(tooltip(name))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(at, cx)))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    this.open_menu(token.clone(), event.position, window, cx);
                }),
            )
            .child(art)
            .into_any_element()
    }

    fn row(&mut self, index: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        match self.grid.rows.get(index).cloned() {
            Some(Row::Heading(title)) => div()
                .w_full()
                .pt(px(8.))
                .pb(px(3.))
                .pl(px(2.))
                .text_size(px(11.))
                .line_height(px(15.))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(c.faint)
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .child(title)
                .into_any_element(),
            Some(Row::Cells(cells)) => {
                let cells: Vec<_> = cells.map(|at| self.cell(at, cx)).collect();
                div().flex().h(px(CELL)).children(cells).into_any_element()
            }
            Some(Row::Note(text)) => div()
                .px(px(4.))
                .pt(px(12.))
                .pb(px(4.))
                .text_size(px(12.))
                .text_color(c.faint)
                .child(text)
                .into_any_element(),
            None => div().into_any_element(),
        }
    }

    fn category_item(
        &self,
        id: usize,
        category: Category,
        label: SharedString,
        code: &'static str,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = theme(cx).colors;
        let selected = self.category == category;
        div()
            .id(("emoji-category", id))
            .role(Role::Tab)
            .aria_label(label.clone())
            .aria_selected(selected)
            .flex()
            .flex_none()
            .items_center()
            .my(px(1.))
            .px(px(6.))
            .py(px(5.))
            .rounded(px(5.))
            .when(selected, |this| this.bg(c.selection).text_color(c.accent))
            .when(!selected, |this| this.hover(move |style| style.bg(c.hover)))
            .child(
                div()
                    .w(px(18.))
                    .child(symbol(code, px(13.), cx).text_color(if selected {
                        c.accent
                    } else {
                        c.faint
                    })),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .whitespace_nowrap()
                    .overflow_hidden()
                    .text_ellipsis()
                    .child(label),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                this.set_category(category.clone(), cx);
                this.focus(window, cx);
            }))
    }

    fn tab_bar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let tab =
            |id: &'static str, label: &'static str, target: crate::tools::PickerTab, on: bool| {
                div()
                    .id(id)
                    .role(Role::Tab)
                    .aria_label(format!("{label} tab"))
                    .aria_selected(on)
                    .px(px(10.))
                    .py(px(4.))
                    .mr(px(4.))
                    .rounded(px(2.))
                    .when(on, |this| {
                        this.bg(c.selection)
                            .text_color(c.accent)
                            .font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(!on, |this| {
                        this.text_color(c.ink)
                            .cursor_pointer()
                            .hover(move |style| style.bg(c.hover))
                    })
                    .on_click(cx.listener(move |_, _, _, cx| {
                        if !on {
                            cx.emit(PickerEvent::SwitchTab(target));
                        }
                    }))
                    .child(label)
            };
        div()
            .flex()
            .mb(px(6.))
            .child(tab(
                "tab-gifs",
                "GIFs",
                crate::tools::PickerTab::Gifs,
                false,
            ))
            .child(tab(
                "tab-stickers",
                "Stickers",
                crate::tools::PickerTab::Stickers,
                false,
            ))
            .child(tab(
                "tab-emoji",
                "Emoji",
                crate::tools::PickerTab::Emoji,
                true,
            ))
    }
}

/// A server's emoji, or its initial while there is no picture.
pub fn custom_art(emoji: &CustomEmoji, size: Pixels, cx: &mut App) -> AnyElement {
    let holder = div()
        .size(size)
        .flex()
        .flex_none()
        .items_center()
        .justify_center();
    match crate::face::emoji(emoji).and_then(|source| media::get(&source, cx)) {
        Some(image) => holder.child(crate::motion::picture(image, size)),
        None => holder.text_size(size * 0.54).child(
            emoji
                .name
                .chars()
                .next()
                .map(|c| c.to_uppercase().to_string())
                .unwrap_or_default(),
        ),
    }
    .into_any_element()
}

/// Artwork for a Unicode emoji, or the font's glyph until it is decoded.
pub fn emoji_art(emoji: &str, size: Pixels, cx: &mut App) -> AnyElement {
    match media::emoji(emoji, cx) {
        Some(image) => img(ImageSource::Render(image))
            .size(size)
            .flex_none()
            .into_any_element(),
        None => div()
            .font_family("Segoe UI Emoji")
            .text_size(size * 0.82)
            .line_height(size)
            .whitespace_nowrap()
            .child(SharedString::from(emoji.to_owned()))
            .into_any_element(),
    }
}

impl Render for EmojiPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let servers: Vec<_> = self
            .servers
            .iter()
            .map(|s| (s.id.clone(), s.name.clone()))
            .collect();
        let mut categories = vec![
            self.category_item(0, Category::All, "All".into(), glyph::EMOJI, cx)
                .into_any_element(),
            self.category_item(
                1,
                Category::Frequent,
                "Frequently Used".into(),
                "\u{e81c}",
                cx,
            )
            .into_any_element(),
            self.category_item(
                2,
                Category::Favorites,
                "Favorites".into(),
                glyph::FAVORITE,
                cx,
            )
            .into_any_element(),
        ];
        for (at, (id, name)) in servers.into_iter().enumerate() {
            let item = self.category_item(3 + at, Category::Server(id), name, "\u{e774}", cx);
            categories.push(item.into_any_element());
        }

        let search = div()
            .flex()
            .items_center()
            .h(px(30.))
            .mb(px(6.))
            .bg(c.base)
            .border_1()
            .border_color(c.line)
            .rounded(px(4.))
            .child(
                div()
                    .pl(px(7.))
                    .child(symbol(glyph::SEARCH, px(12.), cx).text_color(c.faint)),
            )
            .child(
                Input::new(&self.search)
                    .appearance(false)
                    .aria_label("Search emojis")
                    .flex_1()
                    .h(px(28.))
                    .px(px(5.))
                    .py(px(0.))
                    .text_size(px(12.))
                    .text_color(c.ink),
            );

        let grid = div()
            .relative()
            .w(px(GRID))
            .h(px(HEIGHT))
            .child(
                list(self.list.clone(), cx.processor(Self::row))
                    .w(px(CELL * COLUMNS as f32 + 18.))
                    .h_full(),
            )
            .child(Scrollbar::new(
                "emoji-scroll",
                ScrollSource::List(self.list.clone()),
            ));

        div()
            .id("emoji-picker")
            .role(Role::Dialog)
            .aria_label("Emoji picker")
            .w(px(WIDTH))
            .p(px(8.))
            .bg(c.bar)
            .border_1()
            .border_color(c.line)
            .rounded(px(8.))
            .occlude()
            .font_family(theme.fonts.ui.clone())
            .text_size(px(12.))
            .line_height(px(16.))
            .text_color(c.ink)
            .capture_action(cx.listener(|_, _: &Escape, _, cx| {
                cx.stop_propagation();
                cx.emit(PickerEvent::Dismissed);
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(Step::Up, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(Step::Down, cx);
            }))
            // Left and right move the caret until a cell is selected.
            .capture_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                if this.selected.is_some() {
                    cx.stop_propagation();
                    this.step(Step::Left, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, _, cx| {
                if this.selected.is_some() {
                    cx.stop_propagation();
                    this.step(Step::Right, cx);
                }
            }))
            .capture_action(
                cx.listener(|this, _: &gpui_component::input::Enter, _, cx| {
                    cx.stop_propagation();
                    if this.search.read(cx).is_composing() {
                        return;
                    }
                    if let Some(at) = this.selected {
                        this.choose(at, cx);
                    }
                }),
            )
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(PickerEvent::Dismissed);
                }
            }))
            .when(self.tabs, |this| this.child(self.tab_bar(cx)))
            .child(search)
            .child(
                div()
                    .flex()
                    .child(
                        div()
                            .id("emoji-categories")
                            .role(Role::TabList)
                            .aria_label("Emoji categories")
                            .flex()
                            .flex_col()
                            .w(px(SIDEBAR))
                            .max_h(px(HEIGHT))
                            .overflow_y_scroll()
                            .children(categories),
                    )
                    .child(
                        div()
                            .w(px(GAP))
                            .flex()
                            .justify_center()
                            .child(div().w(px(1.)).h_full().bg(c.line)),
                    )
                    .child(grid),
            )
            .children(
                self.menu
                    .as_ref()
                    .map(|(menu, _)| context_menu_layer(menu, cx)),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn entries(count: usize) -> Vec<EmojiEntry> {
        common_entries().into_iter().take(count).collect()
    }

    #[test]
    fn rows_wrap_at_seven_and_vertical_steps_keep_the_column() {
        let mut grid = Grid::default();
        grid.section("A", entries(9));
        grid.section("B", entries(3));
        grid.section("empty", Vec::new());
        assert_eq!(
            grid.rows,
            [
                Row::Heading("A".into()),
                Row::Cells(0..7),
                Row::Cells(7..9),
                Row::Heading("B".into()),
                Row::Cells(9..12),
            ]
        );
        assert_eq!(grid.step(5, Step::Down), 8);
        assert_eq!(grid.step(8, Step::Down), 10);
        assert_eq!(grid.step(11, Step::Down), 11);
        assert_eq!(grid.step(10, Step::Up), 8);
        assert_eq!(grid.step(1, Step::Up), 1);
        assert_eq!(grid.step(0, Step::Left), 0);
        assert_eq!(grid.step(11, Step::Right), 11);
    }

    #[test]
    fn usage_keeps_the_most_used_two_hundred() {
        let mut usage = IndexMap::new();
        for i in 0..200 {
            usage.insert(format!("t{i:03}"), 2);
        }
        record_usage(&mut usage, "new");
        assert_eq!(usage.len(), 200);
        assert!(!usage.contains_key("new"));
        record_usage(&mut usage, "t000");
        assert_eq!(usage["t000"], 3);
        assert_eq!(&*frequent(&usage)[0].token, "t000");
        assert_eq!(frequent(&usage).len(), 32);
    }
}
