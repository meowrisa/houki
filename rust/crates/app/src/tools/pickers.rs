//! Offline GIF Picker and Sticker Picker views.
//!
//! Styled to match [`crate::composer::picker::EmojiPicker`] (same `c.bar` frame, tab bar,
//! `c.base` search box, sidebar + 1px divider + virtualized `list` + `Scrollbar`).
//! Nothing here reaches the network by itself. A signed-in picker asks its owner for GIFs
//! with [`GifPickerEvent::Request`] and draws them through the window's media loader.

use crate::{
    icons::{glyph, symbol},
    media::{self, Remote, Source},
    messages::{
        MediaServices,
        animation::{GifView, Origin},
    },
    theme::theme,
    ui::{Button, ScrollSource, Scrollbar, tooltip},
    video::{Loader, Location, ServiceLoader},
};
use aaacord_content::links::safe_remote_url;
use aaacord_types::Sticker;
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, ImageSource, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    StyledImage as _, Subscription, Task, Window, div, img, list, prelude::FluentBuilder as _, px,
    rgb,
};
use gpui_component::input::{
    Escape, Input, InputEvent, InputState, MoveDown, MoveLeft, MoveRight, MoveUp,
};
use std::{collections::HashSet, time::Duration};

/// Maximum number of saved favorite GIFs.
pub const MAX_FAVORITE_GIFS: usize = 200;

/// Grid dimensions matching `composer/picker.rs`.
const GIF_COLS: usize = 2;
const GIF_TILE_W: f32 = 142.;
const GIF_TILE_H: f32 = 96.;
const GIF_GAP: f32 = 8.;
const STICKER_COLS: usize = 4;
const STICKER_TILE: f32 = 70.;
const STICKER_GAP: f32 = 5.;
const SIDEBAR_W: f32 = 132.;
const DIVIDER_W: f32 = 7.;
const GRID_W: f32 = 306.;
const GRID_H: f32 = 260.;
pub const PICKER_WIDTH: f32 = SIDEBAR_W + DIVIDER_W + GRID_W + 18.;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerTab {
    Gifs,
    Stickers,
    Emoji,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NavStep {
    Left,
    Right,
    Up,
    Down,
}

/// Shared tab header matching `composer/picker.rs`.
fn tab_bar<T: 'static>(
    active: PickerTab,
    on_switch: impl Fn(&mut T, PickerTab, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> impl IntoElement {
    let c = theme(cx).colors;
    let on_switch = std::rc::Rc::new(on_switch);
    let make_tab = |id: &'static str, label: &'static str, tab: PickerTab| {
        let on = active == tab;
        let handler = on_switch.clone();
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
                this.text_color(c.ink).hover(move |style| style.bg(c.hover))
            })
            .on_click(cx.listener(move |this, _, _, cx| handler(this, tab, cx)))
            .child(label)
    };
    div()
        .flex()
        .mb(px(6.))
        .child(make_tab("picker-tab-gifs", "GIFs", PickerTab::Gifs))
        .child(make_tab(
            "picker-tab-stickers",
            "Stickers",
            PickerTab::Stickers,
        ))
        .child(make_tab("picker-tab-emoji", "Emoji", PickerTab::Emoji))
}

fn category_row<T: 'static>(
    id: usize,
    label: SharedString,
    code: &'static str,
    selected: bool,
    on_click: impl Fn(&mut T, &mut Window, &mut Context<T>) + 'static,
    cx: &mut Context<T>,
) -> impl IntoElement {
    let c = theme(cx).colors;
    div()
        .id(("picker-cat", id))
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
                .child(symbol(code, px(12.), cx).text_color(if selected {
                    c.accent
                } else {
                    c.faint
                })),
        )
        .child(div().flex_1().min_w_0().truncate().child(label))
        .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
}

fn matches_terms(query: &str, haystacks: &[&str]) -> bool {
    let terms: Vec<&str> = query.split_whitespace().collect();
    if terms.is_empty() {
        return true;
    }
    terms.iter().all(|term| {
        let needle = term.to_lowercase();
        haystacks.iter().any(|h| h.to_lowercase().contains(&needle))
    })
}

fn step_grid(from: usize, len: usize, cols: usize, step: NavStep) -> usize {
    if len == 0 {
        return 0;
    }
    let last = len - 1;
    match step {
        NavStep::Left => from.saturating_sub(1),
        NavStep::Right => (from + 1).min(last),
        NavStep::Up => from.saturating_sub(cols),
        NavStep::Down => (from + cols).min(last),
    }
}

// ---------------------------------------------------------------------------
// GIF Picker
// ---------------------------------------------------------------------------

/// One GIF tile.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GifItem {
    pub id: String,
    pub title: String,
    pub tags: Vec<String>,
    pub width: u32,
    pub height: u32,
    pub accent_color: u32,
    pub url: String,
    /// A small picture of it; empty for the demo's, which are drawn as plain tiles.
    pub preview: String,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GifTab {
    #[default]
    Trending,
    Favorites,
    Search,
}

#[derive(Clone, Debug, Default)]
pub struct GifPickerModel {
    pub trending: Vec<GifItem>,
    /// Search with Discord instead of among `trending`.
    pub remote: bool,
    /// What is known about favorites that are neither trending nor found.
    pub known: Vec<GifItem>,
    pub favorites: Vec<String>,
    pub recent_searches: Vec<String>,
    pub initial_tab: GifTab,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GifPickerEvent {
    Selected(GifItem),
    FavoriteToggled {
        id: String,
        favorite: bool,
    },
    /// Wants what is trending (`None`) or what a search finds. Answered with
    /// [`GifPicker::loaded`].
    Request(Option<String>),
    SwitchTab(PickerTab),
    Dismissed,
}

/// How long typing rests before a search is sent.
const SEARCH_DELAY: Duration = Duration::from_millis(220);

pub struct GifPicker {
    /// The answer to `wanted`, and what went wrong with it.
    found: Vec<GifItem>,
    wanted: Option<Option<String>>,
    loading: bool,
    error: Option<SharedString>,
    waiting: Option<Task<()>>,
    /// The tile under the pointer moves.
    playing: Option<(usize, Entity<GifView>)>,
    model: GifPickerModel,
    favorites: HashSet<String>,
    tab: GifTab,
    search: Entity<InputState>,
    visible: Vec<GifItem>,
    list: ListState,
    selected: Option<usize>,
    _sub: Subscription,
}

impl EventEmitter<GifPickerEvent> for GifPicker {}

impl Focusable for GifPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }
}

impl GifPicker {
    pub fn new(model: GifPickerModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search GIFs"));
        let sub = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.refresh(cx);
            }
        });
        let favorites: HashSet<String> = model
            .favorites
            .iter()
            .take(MAX_FAVORITE_GIFS)
            .cloned()
            .collect();
        let tab = model.initial_tab;
        let mut picker = Self {
            found: Vec::new(),
            wanted: None,
            loading: false,
            error: None,
            waiting: None,
            playing: None,
            model,
            favorites,
            tab,
            search,
            visible: Vec::new(),
            list: ListState::new(0, ListAlignment::Top, px(GIF_TILE_H + GIF_GAP)),
            selected: None,
            _sub: sub,
        };
        picker.rebuild(cx);
        picker
    }

    pub fn tab(&self) -> GifTab {
        self.tab
    }

    pub fn visible(&self) -> &[GifItem] {
        &self.visible
    }

    pub fn is_favorite(&self, id: &str) -> bool {
        self.favorites.contains(id)
    }

    pub fn set_tab(&mut self, tab: GifTab, cx: &mut Context<Self>) {
        self.tab = tab;
        self.selected = None;
        self.refresh(cx);
    }

    /// Shows what is there and asks for what is not.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.model.remote && self.tab != GifTab::Favorites {
            let query = self.search.read(cx).value().trim().to_owned();
            let wanted = (!query.is_empty()).then_some(query);
            if self.wanted.as_ref() != Some(&wanted) || self.error.is_some() {
                self.error = None;
                self.found.clear();
                self.loading = wanted.is_some() || self.model.trending.is_empty();
                self.wanted = Some(wanted.clone());
                self.waiting = self.loading.then(|| {
                    let delay = if wanted.is_some() {
                        SEARCH_DELAY
                    } else {
                        Duration::ZERO
                    };
                    cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(delay).await;
                        let _ = this.update(cx, |_, cx| cx.emit(GifPickerEvent::Request(wanted)));
                    })
                });
            }
        }
        self.rebuild(cx);
    }

    /// Takes an answer. One to an earlier search changes nothing on screen.
    pub fn loaded(
        &mut self,
        query: &Option<String>,
        result: Result<Vec<GifItem>, String>,
        cx: &mut Context<Self>,
    ) {
        let current = self.wanted.as_ref() == Some(query);
        if current {
            self.loading = false;
            self.waiting = None;
        }
        match result {
            Ok(items) if query.is_none() => self.model.trending = items,
            Ok(items) if current => self.found = items,
            Err(error) if current => self.error = Some(error.into()),
            _ => return,
        }
        self.rebuild(cx);
    }

    /// Takes the saved favorites after they changed elsewhere, newest first.
    pub fn set_favorites(
        &mut self,
        favorites: Vec<String>,
        known: Vec<GifItem>,
        cx: &mut Context<Self>,
    ) {
        self.favorites = favorites.iter().cloned().collect();
        self.model.favorites = favorites;
        self.model.known = known;
        self.rebuild(cx);
    }

    /// The favorites, newest first, with what is known of each.
    fn favorite_items(&self) -> Vec<GifItem> {
        let known = || {
            let model = &self.model;
            model.trending.iter().chain(&self.found).chain(&model.known)
        };
        self.model
            .favorites
            .iter()
            .filter(|id| self.favorites.contains(*id))
            .filter_map(|id| {
                known()
                    .find(|gif| gif.id == *id)
                    .cloned()
                    .or_else(|| crate::live::models::saved_gif(id))
            })
            .collect()
    }

    pub fn set_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let q = query.into();
        self.search.update(cx, |i, cx| i.set_value(q, window, cx));
        self.refresh(cx);
    }

    pub fn toggle_favorite(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let added = if self.favorites.remove(id) {
            false
        } else if self.favorites.len() < MAX_FAVORITE_GIFS {
            self.favorites.insert(id.to_owned());
            self.model.favorites.retain(|known| known != id);
            self.model.favorites.insert(0, id.to_owned());
            true
        } else {
            return false;
        };
        cx.emit(GifPickerEvent::FavoriteToggled {
            id: id.to_owned(),
            favorite: added,
        });
        self.rebuild(cx);
        added
    }

    pub fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(item) = self.visible.get(index).cloned() {
            cx.emit(GifPickerEvent::Selected(item));
        }
    }

    fn step(&mut self, step: NavStep, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        let next = self
            .selected
            .map_or(0, |at| step_grid(at, self.visible.len(), GIF_COLS, step));
        self.selected = Some(next);
        self.list.scroll_to_reveal_item(next / GIF_COLS);
        cx.notify();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        let pool: Vec<GifItem> = match self.tab {
            GifTab::Favorites => self.favorite_items(),
            // Discord has already matched these; their titles need not hold the words.
            _ if self.model.remote && !query.is_empty() => {
                self.show(self.found.clone(), cx);
                return;
            }
            GifTab::Trending | GifTab::Search => self.model.trending.clone(),
        };
        let matching = pool
            .into_iter()
            .filter(|g| {
                if query.is_empty() {
                    return true;
                }
                let mut hay: Vec<&str> = vec![g.title.as_str()];
                hay.extend(g.tags.iter().map(String::as_str));
                matches_terms(&query, &hay)
            })
            .collect();
        self.show(matching, cx);
    }

    fn show(&mut self, items: Vec<GifItem>, cx: &mut Context<Self>) {
        self.playing = None;
        self.visible = items;
        let rows = self.visible.len().div_ceil(GIF_COLS);
        self.list.reset(rows);
        if self.selected.is_some_and(|i| i >= self.visible.len()) {
            self.selected = (!self.visible.is_empty()).then_some(0);
        }
        cx.notify();
    }

    /// The picture of a tile, once it has loaded; moving while the pointer is over it.
    fn art(&self, index: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        if let Some((at, view)) = &self.playing
            && *at == index
            && !view.read(cx).has_failed()
            && view.read(cx).is_ready()
        {
            return Some(view.clone().into_any_element());
        }
        let address: SharedString = self.visible[index].preview.clone().into();
        if address.is_empty() {
            return None;
        }
        let source = Source::Remote(address.clone());
        match media::peek(&source, cx) {
            Remote::Ready(image) => Some(
                img(ImageSource::Render(image))
                    .size_full()
                    .object_fit(gpui::ObjectFit::Cover)
                    .into_any_element(),
            ),
            Remote::Unasked => {
                // A full queue is not a failure: the next picture to arrive asks again.
                let loader = MediaServices::of(cx).loader.filter(|l| l.has_room())?;
                let picture = loader.service_picture(&address, cx);
                let task = cx.spawn(async move |_, _| picture.await.map(|loaded| loaded.image));
                media::fetch(source, task, cx);
                None
            }
            Remote::Loading | Remote::Failed => None,
        }
    }

    fn hover(&mut self, index: usize, over: bool, window: &mut Window, cx: &mut Context<Self>) {
        let on = self.playing.as_ref().map(|(at, _)| *at);
        if !over {
            if on == Some(index) {
                self.playing = None;
                cx.notify();
            }
            return;
        }
        let Some(item) = self.visible.get(index).filter(|_| on != Some(index)) else {
            return;
        };
        let moving = safe_remote_url(&item.url)
            .is_some_and(|url| url.path().to_ascii_lowercase().ends_with(".gif"));
        let loader = MediaServices::of(cx).loader;
        self.playing = loader.filter(|_| moving).map(|loader| {
            let origin = Origin(Location::Remote(item.url.clone().into()));
            let loader: Loader = Some(std::rc::Rc::new(ServiceLoader(loader)));
            let view = cx.new(|cx| GifView::new(origin, loader, window, cx));
            // Drawn in place of the still picture as soon as it can move.
            cx.observe(&view, |_, _, cx| cx.notify()).detach();
            (index, view)
        });
        cx.notify();
    }

    fn render_tile(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let art = self.art(index, cx);
        let item = &self.visible[index];
        let fav = self.favorites.contains(&item.id);
        let selected = self.selected == Some(index);
        let title = item.title.clone();
        let sized = item.width > 0 && item.height > 0;
        let dims = if sized {
            format!("{}×{}", item.width, item.height)
        } else {
            String::new()
        };
        let hint = if sized {
            format!("{title} ({dims})")
        } else {
            title.clone()
        };
        let fav_id = item.id.clone();

        div()
            .id(("gif-tile", index))
            .role(Role::Button)
            .aria_label(format!("GIF {title}"))
            .relative()
            .w(px(GIF_TILE_W))
            .h(px(GIF_TILE_H))
            .rounded(px(4.))
            .overflow_hidden()
            .bg(rgb(item.accent_color))
            .border_1()
            .border_color(if selected { c.accent } else { c.line })
            .hover(move |style| style.border_color(c.accent))
            .tooltip(tooltip(hint))
            .on_click(cx.listener(move |this, _, _, cx| this.choose(index, cx)))
            .on_hover(cx.listener(move |this, over: &bool, window, cx| {
                this.hover(index, *over, window, cx);
            }))
            .children(art.map(|art| div().absolute().inset_0().child(art)))
            .child(
                div()
                    .absolute()
                    .top(px(6.))
                    .left(px(6.))
                    .px(px(4.))
                    .py(px(1.))
                    .rounded(px(2.))
                    .bg(gpui::black().opacity(0.55))
                    .text_size(px(9.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(gpui::rgb(0xFFFFFF))
                    .child("GIF"),
            )
            .child(
                div().absolute().top(px(4.)).right(px(4.)).child(
                    Button::glyph(
                        ("gif-fav", index),
                        if fav {
                            glyph::FAVORITE_FILLED
                        } else {
                            glyph::FAVORITE
                        },
                        if fav {
                            format!("Unfavorite {title}")
                        } else {
                            format!("Favorite {title}")
                        },
                    )
                    .width(px(22.))
                    .height(px(22.))
                    .glyph_size(px(11.))
                    .color(if fav {
                        c.accent
                    } else {
                        gpui::rgb(0xE8E8EC).into()
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_favorite(&fav_id, cx);
                    })),
                ),
            )
            .child(
                div()
                    .absolute()
                    .left_0()
                    .right_0()
                    .bottom_0()
                    .px(px(6.))
                    .py(px(4.))
                    .bg(gpui::black().opacity(0.58))
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(gpui::rgb(0xFFFFFF))
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_none()
                            .text_size(px(9.))
                            .text_color(gpui::rgb(0xD0D0D8))
                            .child(dims),
                    ),
            )
            .into_any_element()
    }

    fn render_row(&mut self, row: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let start = row * GIF_COLS;
        let end = (start + GIF_COLS).min(self.visible.len());
        let tiles: Vec<_> = (start..end).map(|i| self.render_tile(i, cx)).collect();
        div()
            .flex()
            .gap(px(GIF_GAP))
            .pb(px(GIF_GAP))
            .children(tiles)
            .into_any_element()
    }
}

impl Render for GifPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let empty_text: SharedString = match (self.tab, &self.error) {
            (GifTab::Favorites, _) if !self.favorites.is_empty() => {
                "No favorite GIFs match your search.".into()
            }
            (GifTab::Favorites, _) => "No favorite GIFs yet. Click a star to save one.".into(),
            (_, Some(error)) => error.clone(),
            _ if self.loading => "Loading GIFs…".into(),
            _ => "No GIFs match your search.".into(),
        };
        let show_recent = self.tab == GifTab::Trending
            && self.search.read(cx).value().trim().is_empty()
            && !self.model.recent_searches.is_empty();
        let recent_chips: Vec<_> = self
            .model
            .recent_searches
            .iter()
            .enumerate()
            .map(|(i, term)| {
                let q = term.clone();
                Button::new(("gif-recent", i), term.clone())
                    .flat()
                    .height(px(20.))
                    .padding_x(px(7.))
                    .text_size(px(11.))
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.set_query(q.clone(), window, cx);
                    }))
            })
            .collect();

        let search_bar = div()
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
                    .aria_label("Search GIFs")
                    .flex_1()
                    .h(px(28.))
                    .px(px(5.))
                    .py(px(0.))
                    .text_size(px(12.))
                    .text_color(c.ink),
            );

        let categories = vec![
            category_row(
                0,
                "Trending".into(),
                "\u{e8a9}",
                self.tab == GifTab::Trending,
                |this, _, cx| this.set_tab(GifTab::Trending, cx),
                cx,
            )
            .into_any_element(),
            category_row(
                1,
                format!("Favorites ({})", self.favorites.len()).into(),
                glyph::FAVORITE,
                self.tab == GifTab::Favorites,
                |this, _, cx| this.set_tab(GifTab::Favorites, cx),
                cx,
            )
            .into_any_element(),
            category_row(
                2,
                "Search".into(),
                glyph::SEARCH,
                self.tab == GifTab::Search,
                |this, window, cx| {
                    this.set_tab(GifTab::Search, cx);
                    let h = this.focus_handle(cx);
                    window.focus(&h, cx);
                },
                cx,
            )
            .into_any_element(),
        ];

        div()
            .id("gif-picker")
            .role(Role::Dialog)
            .aria_label("GIF picker")
            .w(px(PICKER_WIDTH))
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
                cx.emit(GifPickerEvent::Dismissed);
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(NavStep::Up, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(NavStep::Down, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                if this.selected.is_some() {
                    cx.stop_propagation();
                    this.step(NavStep::Left, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, _, cx| {
                if this.selected.is_some() {
                    cx.stop_propagation();
                    this.step(NavStep::Right, cx);
                }
            }))
            .child(tab_bar(
                PickerTab::Gifs,
                |_, tab, cx| cx.emit(GifPickerEvent::SwitchTab(tab)),
                cx,
            ))
            .child(search_bar)
            .child(
                div()
                    .flex()
                    .child(
                        div()
                            .id("gif-categories")
                            .role(Role::TabList)
                            .aria_label("GIF categories")
                            .flex()
                            .flex_col()
                            .w(px(SIDEBAR_W))
                            .children(categories),
                    )
                    .child(
                        div()
                            .w(px(DIVIDER_W))
                            .flex()
                            .justify_center()
                            .child(div().w(px(1.)).h_full().bg(c.line)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(GRID_W))
                            .when(show_recent, |col| {
                                col.child(
                                    div()
                                        .flex()
                                        .flex_wrap()
                                        .gap(px(3.))
                                        .pb(px(5.))
                                        .children(recent_chips),
                                )
                            })
                            .child(
                                div()
                                    .relative()
                                    .w(px(GRID_W))
                                    .h(px(if show_recent { GRID_H - 25. } else { GRID_H }))
                                    .when(self.visible.is_empty(), |box_| {
                                        box_.child(
                                            div()
                                                .p(px(10.))
                                                .text_size(px(12.))
                                                .text_color(c.faint)
                                                .child(empty_text),
                                        )
                                    })
                                    .when(!self.visible.is_empty(), |box_| {
                                        box_.child(
                                            list(self.list.clone(), cx.processor(Self::render_row))
                                                .w(px(GRID_W))
                                                .h_full(),
                                        )
                                        .child(
                                            Scrollbar::new(
                                                "gif-scroll",
                                                ScrollSource::List(self.list.clone()),
                                            ),
                                        )
                                    }),
                            ),
                    ),
            )
    }
}

// ---------------------------------------------------------------------------
// Sticker Picker
// ---------------------------------------------------------------------------

/// Lookup key for a sticker item.
pub fn sticker_key(sticker: &Sticker) -> String {
    if !sticker.local_path.is_empty() {
        format!("custom:{}", sticker.id)
    } else {
        format!("discord:{}", sticker.id)
    }
}

fn sticker_format_label(sticker: &Sticker) -> &'static str {
    if !sticker.local_path.is_empty() {
        "Custom"
    } else {
        match sticker.format {
            1 => "PNG",
            2 => "APNG",
            3 => "Lottie",
            4 => "GIF",
            _ => "Sticker",
        }
    }
}

fn sticker_tint(id: &str) -> u32 {
    const TINTS: [u32; 6] = [0x3b4d6b, 0x4b3f66, 0x2f5a55, 0x62444d, 0x5c4f35, 0x3b5360];
    let hash = id
        .bytes()
        .fold(0usize, |acc, b| acc.wrapping_add(b as usize));
    TINTS[hash % TINTS.len()]
}

#[derive(Clone, Debug, PartialEq)]
pub struct StickerPack {
    pub id: String,
    pub name: String,
    /// Server packs are always sorted ahead of standard packs.
    pub is_server: bool,
    pub stickers: Vec<Sticker>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StickerCategory {
    All,
    Favorites,
    Custom,
    Pack(String),
}

#[derive(Clone, Debug, Default)]
pub struct StickerPickerModel {
    pub packs: Vec<StickerPack>,
    pub custom: Vec<Sticker>,
    pub favorites: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum StickerPickerEvent {
    Selected(Sticker),
    FavoriteToggled { key: String, favorite: bool },
    SwitchTab(PickerTab),
    Dismissed,
}

pub struct StickerPicker {
    /// Server packs first, then standard packs.
    packs: Vec<StickerPack>,
    custom: Vec<Sticker>,
    favorites: HashSet<String>,
    category: StickerCategory,
    search: Entity<InputState>,
    visible: Vec<Sticker>,
    previewed: Option<usize>,
    list: ListState,
    _sub: Subscription,
}

impl EventEmitter<StickerPickerEvent> for StickerPicker {}

impl Focusable for StickerPicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }
}

impl StickerPicker {
    pub fn new(mut model: StickerPickerModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        model.packs.sort_by_key(|p| !p.is_server);
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search stickers"));
        let sub = cx.subscribe_in(&search, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::Change) {
                this.rebuild(cx);
            }
        });
        let favorites: HashSet<String> = model.favorites.into_iter().collect();
        let mut picker = Self {
            packs: model.packs,
            custom: model.custom,
            favorites,
            category: StickerCategory::All,
            search,
            visible: Vec::new(),
            previewed: None,
            list: ListState::new(0, ListAlignment::Top, px(STICKER_TILE + STICKER_GAP)),
            _sub: sub,
        };
        picker.rebuild(cx);
        picker
    }

    /// Ordered packs with server packs first.
    pub fn packs(&self) -> &[StickerPack] {
        &self.packs
    }

    pub fn visible(&self) -> &[Sticker] {
        &self.visible
    }

    pub fn is_favorite(&self, key: &str) -> bool {
        self.favorites.contains(key)
    }

    pub fn set_category(&mut self, category: StickerCategory, cx: &mut Context<Self>) {
        self.category = category;
        self.previewed = None;
        self.rebuild(cx);
    }

    pub fn set_query(
        &mut self,
        query: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let q = query.into();
        self.search.update(cx, |i, cx| i.set_value(q, window, cx));
        self.rebuild(cx);
    }

    pub fn toggle_favorite(&mut self, key: &str, cx: &mut Context<Self>) -> bool {
        let added = if self.favorites.remove(key) {
            false
        } else {
            self.favorites.insert(key.to_owned());
            true
        };
        cx.emit(StickerPickerEvent::FavoriteToggled {
            key: key.to_owned(),
            favorite: added,
        });
        self.rebuild(cx);
        added
    }

    pub fn choose(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some(sticker) = self.visible.get(index).cloned() {
            cx.emit(StickerPickerEvent::Selected(sticker));
        }
    }

    fn all_stickers(&self) -> Vec<Sticker> {
        let mut out = Vec::new();
        for pack in &self.packs {
            out.extend(pack.stickers.iter().cloned());
        }
        out.extend(self.custom.iter().cloned());
        out
    }

    fn step(&mut self, step: NavStep, cx: &mut Context<Self>) {
        if self.visible.is_empty() {
            return;
        }
        let next = self.previewed.map_or(0, |at| {
            step_grid(at, self.visible.len(), STICKER_COLS, step)
        });
        self.previewed = Some(next);
        self.list.scroll_to_reveal_item(next / STICKER_COLS);
        cx.notify();
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.search.read(cx).value().trim().to_owned();
        let pool: Vec<Sticker> = match &self.category {
            StickerCategory::All => self.all_stickers(),
            StickerCategory::Custom => self.custom.clone(),
            StickerCategory::Favorites => self
                .all_stickers()
                .into_iter()
                .filter(|s| self.favorites.contains(&sticker_key(s)))
                .collect(),
            StickerCategory::Pack(id) => self
                .packs
                .iter()
                .find(|p| p.id == *id)
                .map(|p| p.stickers.clone())
                .unwrap_or_default(),
        };
        let mut seen = HashSet::new();
        self.visible = pool
            .into_iter()
            .filter(|s| seen.insert(sticker_key(s)))
            .filter(|s| {
                if query.is_empty() {
                    return true;
                }
                let mut hay: Vec<&str> = vec![&*s.name, &*s.pack];
                hay.extend(s.tags.iter().map(|t| t.as_ref()));
                matches_terms(&query, &hay)
            })
            .collect();
        self.previewed = (!self.visible.is_empty()).then_some(
            self.previewed
                .unwrap_or(0)
                .min(self.visible.len().saturating_sub(1)),
        );
        self.list.reset(self.visible.len().div_ceil(STICKER_COLS));
        cx.notify();
    }

    fn render_tile(&mut self, index: usize, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let sticker = &self.visible[index];
        let key = sticker_key(sticker);
        let fav = self.favorites.contains(&key);
        let selected = self.previewed == Some(index);
        let name = sticker.name.to_string();
        let fmt = sticker_format_label(sticker);
        let tint = sticker_tint(&sticker.id);

        div()
            .id(("sticker-tile", index))
            .role(Role::Button)
            .aria_label(format!("Sticker {name}"))
            .relative()
            .size(px(STICKER_TILE))
            .rounded(px(4.))
            .bg(rgb(tint))
            .border_1()
            .border_color(if selected { c.accent } else { c.line })
            .hover(move |style| style.border_color(c.accent))
            .tooltip(tooltip(format!("{name} · {}", sticker.pack)))
            .flex()
            .flex_col()
            .items_center()
            .justify_center()
            .gap(px(2.))
            .px(px(4.))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.previewed = Some(index);
                this.choose(index, cx);
            }))
            .on_hover(cx.listener(move |this, hovered: &bool, _, cx| {
                if *hovered && this.previewed != Some(index) {
                    this.previewed = Some(index);
                    cx.notify();
                }
            }))
            .child(
                div().absolute().top(px(2.)).right(px(2.)).child(
                    Button::glyph(
                        ("sticker-fav", index),
                        if fav {
                            glyph::FAVORITE_FILLED
                        } else {
                            glyph::FAVORITE
                        },
                        if fav {
                            format!("Unfavorite {name}")
                        } else {
                            format!("Favorite {name}")
                        },
                    )
                    .width(px(18.))
                    .height(px(18.))
                    .glyph_size(px(9.))
                    .color(if fav { c.accent } else { c.faint })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_favorite(&key, cx);
                    })),
                ),
            )
            .child(
                div()
                    .text_size(px(9.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(gpui::rgb(0xD8D8E4))
                    .child(fmt),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(px(10.))
                    .text_color(gpui::rgb(0xFFFFFF))
                    .text_center()
                    .child(name),
            )
            .into_any_element()
    }

    fn render_row(&mut self, row: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let start = row * STICKER_COLS;
        let end = (start + STICKER_COLS).min(self.visible.len());
        let tiles: Vec<_> = (start..end).map(|i| self.render_tile(i, cx)).collect();
        div()
            .flex()
            .gap(px(STICKER_GAP))
            .pb(px(STICKER_GAP))
            .children(tiles)
            .into_any_element()
    }
}

impl Render for StickerPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let mut categories = vec![
            category_row(
                0,
                "All Stickers".into(),
                glyph::EMOJI,
                self.category == StickerCategory::All,
                |this, _, cx| this.set_category(StickerCategory::All, cx),
                cx,
            )
            .into_any_element(),
        ];
        for (i, pack) in self.packs.iter().cloned().enumerate() {
            let icon = if pack.is_server {
                "\u{e774}"
            } else {
                "\u{e8a9}"
            };
            let label: SharedString = pack.name.clone().into();
            let id = pack.id.clone();
            let selected = matches!(&self.category, StickerCategory::Pack(p) if p == &id);
            categories.push(
                category_row(
                    1 + i,
                    label,
                    icon,
                    selected,
                    move |this, _, cx| this.set_category(StickerCategory::Pack(id.clone()), cx),
                    cx,
                )
                .into_any_element(),
            );
        }
        let base = 1 + self.packs.len();
        categories.push(
            category_row(
                base,
                "Favorites".into(),
                glyph::FAVORITE,
                self.category == StickerCategory::Favorites,
                |this, _, cx| this.set_category(StickerCategory::Favorites, cx),
                cx,
            )
            .into_any_element(),
        );
        categories.push(
            category_row(
                base + 1,
                "Custom".into(),
                glyph::ADD,
                self.category == StickerCategory::Custom,
                |this, _, cx| this.set_category(StickerCategory::Custom, cx),
                cx,
            )
            .into_any_element(),
        );

        let search_bar = div()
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
                    .aria_label("Search stickers")
                    .flex_1()
                    .h(px(28.))
                    .px(px(5.))
                    .py(px(0.))
                    .text_size(px(12.))
                    .text_color(c.ink),
            );

        let preview = self.previewed.and_then(|i| self.visible.get(i)).cloned();
        let preview_bar = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .h(px(44.))
            .mt(px(6.))
            .px(px(6.))
            .bg(c.base)
            .border_t_1()
            .border_color(c.line)
            .map(|bar| match preview {
                Some(sticker) => {
                    let key = sticker_key(&sticker);
                    let fav = self.favorites.contains(&key);
                    let fmt = sticker_format_label(&sticker);
                    let tint = sticker_tint(&sticker.id);
                    bar.child(
                        div()
                            .size(px(30.))
                            .flex_none()
                            .rounded(px(3.))
                            .bg(rgb(tint))
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(px(9.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(gpui::rgb(0xFFFFFF))
                            .child(fmt),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(12.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c.ink)
                                    .child(sticker.name.to_string()),
                            )
                            .child(
                                div()
                                    .truncate()
                                    .text_size(px(11.))
                                    .text_color(c.faint)
                                    .child(format!("from {} · {fmt}", sticker.pack)),
                            ),
                    )
                    .child(
                        Button::glyph(
                            "sticker-preview-fav",
                            if fav {
                                glyph::FAVORITE_FILLED
                            } else {
                                glyph::FAVORITE
                            },
                            if fav {
                                "Remove from favorites"
                            } else {
                                "Add to favorites"
                            },
                        )
                        .width(px(24.))
                        .height(px(24.))
                        .color(if fav { c.accent } else { c.faint })
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.toggle_favorite(&key, cx);
                        })),
                    )
                }
                None => bar.child(
                    div()
                        .text_size(px(11.))
                        .text_color(c.faint)
                        .child("Hover a sticker to preview"),
                ),
            });

        div()
            .id("sticker-picker")
            .role(Role::Dialog)
            .aria_label("Sticker picker")
            .w(px(PICKER_WIDTH))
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
                cx.emit(StickerPickerEvent::Dismissed);
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                cx.stop_propagation();
                this.step(NavStep::Up, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                cx.stop_propagation();
                this.step(NavStep::Down, cx);
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                if this.previewed.is_some() {
                    cx.stop_propagation();
                    this.step(NavStep::Left, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveRight, _, cx| {
                if this.previewed.is_some() {
                    cx.stop_propagation();
                    this.step(NavStep::Right, cx);
                }
            }))
            .child(tab_bar(
                PickerTab::Stickers,
                |_, tab, cx| cx.emit(StickerPickerEvent::SwitchTab(tab)),
                cx,
            ))
            .child(search_bar)
            .child(
                div()
                    .flex()
                    .child(
                        div()
                            .id("sticker-categories")
                            .role(Role::TabList)
                            .aria_label("Sticker packs")
                            .flex()
                            .flex_col()
                            .w(px(SIDEBAR_W))
                            .max_h(px(GRID_H))
                            .overflow_y_scroll()
                            .children(categories),
                    )
                    .child(
                        div()
                            .w(px(DIVIDER_W))
                            .flex()
                            .justify_center()
                            .child(div().w(px(1.)).h_full().bg(c.line)),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .w(px(GRID_W))
                            .child(
                                div()
                                    .relative()
                                    .w(px(GRID_W))
                                    .h(px(GRID_H - 50.))
                                    .when(self.visible.is_empty(), |box_| {
                                        box_.child(
                                            div()
                                                .p(px(10.))
                                                .text_size(px(12.))
                                                .text_color(c.faint)
                                                .child("No stickers found."),
                                        )
                                    })
                                    .when(!self.visible.is_empty(), |box_| {
                                        box_.child(
                                            list(self.list.clone(), cx.processor(Self::render_row))
                                                .w(px(GRID_W))
                                                .h_full(),
                                        )
                                        .child(
                                            Scrollbar::new(
                                                "sticker-scroll",
                                                ScrollSource::List(self.list.clone()),
                                            ),
                                        )
                                    }),
                            )
                            .child(preview_bar),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::{cell::RefCell, rc::Rc};

    #[gpui::test]
    fn gif_picker_selects_and_toggles_favorites(cx: &mut TestAppContext) {
        let model = GifPickerModel {
            remote: false,
            known: Vec::new(),
            trending: vec![
                GifItem {
                    id: "g1".into(),
                    title: "Train dusk".into(),
                    tags: vec!["train".into(), "pixel".into()],
                    width: 320,
                    height: 180,
                    accent_color: 0x3a4c6e,
                    url: "https://example.invalid/1.gif".into(),
                    preview: "".into(),
                },
                GifItem {
                    id: "g2".into(),
                    title: "Cat nod".into(),
                    tags: vec!["cat".into()],
                    width: 240,
                    height: 240,
                    accent_color: 0x5c4260,
                    url: "https://example.invalid/2.gif".into(),
                    preview: "".into(),
                },
            ],
            favorites: vec!["g1".into()],
            recent_searches: vec!["pixel".into()],
            initial_tab: GifTab::Trending,
        };
        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let handle = cx.add_window(|window, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            GifPicker::new(model, window, cx)
        });
        handle
            .update(cx, |picker, window, cx| {
                cx.subscribe(&cx.entity(), move |_, _, ev: &GifPickerEvent, _| {
                    log.borrow_mut().push(ev.clone());
                })
                .detach();
                assert_eq!(picker.visible().len(), 2);
                assert!(picker.is_favorite("g1"));
                assert!(picker.toggle_favorite("g2", cx));
                assert!(!picker.toggle_favorite("g1", cx));
                picker.set_tab(GifTab::Favorites, cx);
                assert_eq!(picker.visible().len(), 1);
                assert_eq!(picker.visible()[0].id, "g2");
                picker.set_tab(GifTab::Trending, cx);
                picker.set_query("cat", window, cx);
                assert_eq!(picker.visible().len(), 1);
                picker.choose(0, cx);
            })
            .unwrap();
        assert!(events.borrow().iter().any(|ev| matches!(
            ev,
            GifPickerEvent::FavoriteToggled { id, favorite: true } if id == "g2"
        )));
        assert!(events.borrow().iter().any(|ev| matches!(
            ev,
            GifPickerEvent::Selected(item) if item.id == "g2"
        )));
    }

    #[gpui::test]
    fn sticker_picker_orders_server_packs_first_and_filters(cx: &mut TestAppContext) {
        let model = StickerPickerModel {
            packs: vec![
                StickerPack {
                    id: "std".into(),
                    name: "Standard Pack".into(),
                    is_server: false,
                    stickers: vec![Sticker {
                        id: "10".into(),
                        name: "Wave".into(),
                        pack: "Standard Pack".into(),
                        pack_id: "std".into(),
                        tags: vec!["hi".into()],
                        format: 1,
                        local_path: "".into(),
                    }],
                },
                StickerPack {
                    id: "srv".into(),
                    name: "Nightshift".into(),
                    is_server: true,
                    stickers: vec![Sticker {
                        id: "20".into(),
                        name: "Train".into(),
                        pack: "Nightshift".into(),
                        pack_id: "srv".into(),
                        tags: vec!["pixel".into()],
                        format: 3,
                        local_path: "".into(),
                    }],
                },
            ],
            custom: Vec::new(),
            favorites: Vec::new(),
        };
        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let handle = cx.add_window(|window, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            StickerPicker::new(model, window, cx)
        });
        handle
            .update(cx, |picker, window, cx| {
                cx.subscribe(&cx.entity(), move |_, _, ev: &StickerPickerEvent, _| {
                    log.borrow_mut().push(ev.clone());
                })
                .detach();
                assert_eq!(picker.packs()[0].id, "srv", "server packs come first");
                assert!(picker.toggle_favorite("discord:20", cx));
                picker.set_category(StickerCategory::Favorites, cx);
                assert_eq!(picker.visible().len(), 1);
                picker.set_category(StickerCategory::All, cx);
                picker.set_query("wave", window, cx);
                assert_eq!(picker.visible().len(), 1);
                picker.choose(0, cx);
            })
            .unwrap();
        assert!(events.borrow().iter().any(|ev| matches!(
            ev,
            StickerPickerEvent::Selected(s) if &*s.id == "10"
        )));
    }
}
