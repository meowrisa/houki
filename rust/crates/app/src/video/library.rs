//! The media library: favorites, recent, frequent, local files and folders in one
//! searchable grid. The C# `MediaLibrary` owns the lists and their limits; here the host
//! hands them over as sections and persists what the events say.

use super::{
    common,
    loader::{Loaded, Loader, Location, MediaItem, load_tile, shrink},
    picture::contain,
};
use crate::{messages::parts::MediaKind, theme::theme, ui::Button};
use gpui::{
    AccessibleAction, App, AppContext as _, ClickEvent, ContentMask, Context, Corners, Entity,
    EventEmitter, FocusHandle, Focusable, InteractiveElement as _, IntoElement, KeyDownEvent,
    ParentElement as _, Render, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Task, UniformListScrollHandle,
    Window, canvas, div, prelude::FluentBuilder as _, px, rgb, rgba, uniform_list,
};
use gpui_component::input::{InputEvent, InputState};
use std::collections::{HashMap, HashSet};

const TILE: (f32, f32) = (148., 110.);
const GAP: f32 = 6.;
const SIDE: f32 = 8.;
/// Tiles are decoded no larger than this: twice the tile, for sharp scaling.
const TILE_EDGE: u32 = 296;
/// Tile pictures kept at once; the least recently drawn is released.
const MAX_TILES: usize = 96;

#[derive(Clone, Debug)]
pub struct LibraryEntry {
    pub item: MediaItem,
    pub title: SharedString,
    pub tags: Vec<SharedString>,
    /// "discord", "tenor", "local"…; searched like a tag.
    pub source: SharedString,
}

impl LibraryEntry {
    pub fn new(item: MediaItem) -> Self {
        Self {
            title: item.name.clone(),
            item,
            tags: Vec::new(),
            source: SharedString::default(),
        }
    }

    /// Every term is in the title, a tag or the source, as `FilterGifs`.
    fn matches(&self, terms: &[String]) -> bool {
        terms.iter().all(|term| {
            std::iter::once(&self.title)
                .chain(&self.tags)
                .chain([&self.source])
                .any(|text| text.to_lowercase().contains(term))
        })
    }
}

/// One entry of the sidebar: Favorites, Recent, a folder…
#[derive(Clone, Debug)]
pub struct LibrarySection {
    pub id: SharedString,
    pub name: SharedString,
    pub entries: Vec<LibraryEntry>,
}

#[derive(Clone, Default)]
pub struct LibraryOptions {
    pub loader: Loader,
    /// `Settings::reveal_all_spoilers`.
    pub reveal_all: bool,
    pub revealed: HashSet<SharedString>,
    /// Keys of the favorites, which carry a filled star.
    pub favorites: HashSet<SharedString>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryEvent {
    /// The user chose an entry: open it in a [`Lightbox`](super::Lightbox) or player.
    Open(SharedString),
    Favorite {
        key: SharedString,
        on: bool,
    },
    /// The user revealed this spoiler; the host should remember it.
    Revealed(SharedString),
    Close,
}

struct Tile {
    loaded: Option<Loaded>,
    used: u64,
    /// Dropping it gives up the request.
    _task: Option<Task<()>>,
}

pub struct MediaLibrary {
    sections: Vec<LibrarySection>,
    section: usize,
    options: LibraryOptions,
    search: Entity<InputState>,
    grid: FocusHandle,
    scroll: UniformListScrollHandle,
    selected: Option<SharedString>,
    tiles: HashMap<SharedString, Tile>,
    clock: u64,
    columns: usize,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<LibraryEvent> for MediaLibrary {}

impl Focusable for MediaLibrary {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }
}

impl MediaLibrary {
    /// Loads nothing until a tile is drawn.
    pub fn new(
        sections: Vec<LibrarySection>,
        options: LibraryOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search"));
        let typed =
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.filtered(cx),
                    InputEvent::PressEnter { .. } => this.open_selected(cx),
                    _ => {}
                },
            );
        cx.on_release(|this: &mut Self, cx| {
            for (_, tile) in this.tiles.drain() {
                if let Some(loaded) = tile.loaded {
                    cx.drop_image(loaded.image, None);
                }
            }
        })
        .detach();
        search.update(cx, |input, cx| input.focus(window, cx));
        Self {
            sections,
            section: 0,
            options,
            search,
            grid: cx.focus_handle().tab_index(0).tab_stop(true),
            scroll: UniformListScrollHandle::new(),
            selected: None,
            tiles: HashMap::new(),
            clock: 0,
            columns: 3,
            _subscriptions: vec![typed],
        }
    }

    pub fn search(&self) -> &Entity<InputState> {
        &self.search
    }
    pub fn section(&self) -> usize {
        self.section
    }
    pub fn selected(&self) -> Option<&SharedString> {
        self.selected.as_ref()
    }
    pub fn is_favorite(&self, key: &str) -> bool {
        self.options.favorites.contains(key)
    }
    pub fn grid_focus(&self) -> &FocusHandle {
        &self.grid
    }

    /// Replaces the lists after the host has changed them.
    pub fn set_sections(
        &mut self,
        sections: Vec<LibrarySection>,
        favorites: HashSet<SharedString>,
        cx: &mut Context<Self>,
    ) {
        self.sections = sections;
        self.options.favorites = favorites;
        self.section = self.section.min(self.sections.len().saturating_sub(1));
        let present: HashSet<&SharedString> = self
            .sections
            .iter()
            .flat_map(|s| &s.entries)
            .map(|e| &e.item.key)
            .collect();
        let gone: Vec<SharedString> = self
            .tiles
            .keys()
            .filter(|k| !present.contains(k))
            .cloned()
            .collect();
        for key in gone {
            self.release(&key, None, cx);
        }
        self.filtered(cx);
    }

    pub fn show_section(&mut self, section: usize, cx: &mut Context<Self>) {
        if section < self.sections.len() && section != self.section {
            self.section = section;
            self.scroll.scroll_to_item(0, ScrollStrategy::Top);
            self.filtered(cx);
        }
    }

    pub fn covered(&self, item: &MediaItem) -> bool {
        item.is_spoiler() && !self.options.reveal_all && !self.options.revealed.contains(&item.key)
    }

    fn terms(&self, cx: &App) -> Vec<String> {
        self.search
            .read(cx)
            .value()
            .split_whitespace()
            .map(str::to_lowercase)
            .collect()
    }

    /// The entries shown, once each. A covered spoiler never answers a search: that would
    /// tell what it is.
    pub fn visible(&self, cx: &App) -> Vec<&LibraryEntry> {
        let terms = self.terms(cx);
        let mut seen = HashSet::new();
        self.sections
            .get(self.section)
            .into_iter()
            .flat_map(|s| &s.entries)
            .filter(|e| seen.insert(&e.item.key))
            .filter(|e| terms.is_empty() || (!self.covered(&e.item) && e.matches(&terms)))
            .collect()
    }

    fn filtered(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = &self.selected
            && !self.visible(cx).iter().any(|e| &e.item.key == key)
        {
            self.selected = None;
        }
        cx.notify();
    }

    fn entry(&self, key: &str) -> Option<&LibraryEntry> {
        self.sections
            .get(self.section)?
            .entries
            .iter()
            .find(|e| &*e.item.key == key)
    }

    pub fn select(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        if self.visible(cx).iter().any(|e| &e.item.key == key) {
            self.selected = Some(key.clone());
            cx.notify();
        }
    }

    /// Opens a tile, or reveals it first if it is covered.
    pub fn activate(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        let Some(entry) = self.entry(key) else {
            return;
        };
        if self.covered(&entry.item) {
            self.options.revealed.insert(key.clone());
            cx.emit(LibraryEvent::Revealed(key.clone()));
            cx.notify();
        } else {
            cx.emit(LibraryEvent::Open(key.clone()));
        }
    }

    fn open_selected(&mut self, cx: &mut Context<Self>) {
        if let Some(key) = self.selected.clone() {
            self.activate(&key, cx);
        }
    }

    pub fn toggle_favorite(&mut self, key: &SharedString, cx: &mut Context<Self>) {
        // A covered entry is not acted on: the user cannot see what they would be keeping.
        if self
            .entry(key)
            .is_none_or(|e| self.covered(&e.item) && !self.options.favorites.contains(key))
        {
            return;
        }
        let on = !self.options.favorites.remove(key);
        if on {
            self.options.favorites.insert(key.clone());
        }
        cx.emit(LibraryEvent::Favorite {
            key: key.clone(),
            on,
        });
        cx.notify();
    }

    fn release(&mut self, key: &SharedString, window: Option<&mut Window>, cx: &mut App) {
        if let Some(Tile {
            loaded: Some(loaded),
            ..
        }) = self.tiles.remove(key)
        {
            cx.drop_image(loaded.image, window);
        }
    }

    /// The picture a tile shows: the still of a video, else the picture itself.
    fn still(item: &MediaItem) -> Location {
        if item.is_video() {
            item.poster.clone()
        } else {
            item.location.clone()
        }
    }

    /// Called while a tile is painted on screen.
    fn seen(&mut self, key: &SharedString, window: &mut Window, cx: &mut Context<Self>) {
        self.clock += 1;
        if let Some(tile) = self.tiles.get_mut(key) {
            tile.used = self.clock;
            return;
        }
        let Some(item) = self.entry(key).map(|e| e.item.clone()) else {
            return;
        };
        if self.covered(&item) {
            return;
        }
        let load = if let Some(ready) = item.ready.clone() {
            shrink(ready, TILE_EDGE, cx)
        } else {
            match Self::still(&item) {
                Location::Local(path) => load_tile(path, TILE_EDGE, cx),
                Location::Remote(address) => {
                    let Some(loader) = self.options.loader.clone() else {
                        return;
                    };
                    let full = loader.picture(&address, cx);
                    cx.spawn(async move |_, cx| {
                        let loaded = full.await?;
                        cx.update(|cx| shrink(loaded, TILE_EDGE, cx)).await
                    })
                }
                Location::Missing => return,
            }
        };
        let wanted = key.clone();
        let task = cx.spawn(async move |this, cx| {
            let loaded = load.await;
            let _ = this.update(cx, |this, cx| {
                if let Some(tile) = this.tiles.get_mut(&wanted) {
                    tile.loaded = loaded;
                    cx.notify();
                }
            });
        });
        self.tiles.insert(
            key.clone(),
            Tile {
                loaded: None,
                used: self.clock,
                _task: Some(task),
            },
        );
        while self.tiles.len() > MAX_TILES {
            let Some(oldest) = self
                .tiles
                .iter()
                .filter(|(other, _)| *other != key)
                .min_by_key(|(_, tile)| tile.used)
                .map(|(other, _)| other.clone())
            else {
                break;
            };
            self.release(&oldest, Some(window), cx);
        }
    }

    fn step(&mut self, name: &str, cx: &mut Context<Self>) -> bool {
        let keys: Vec<SharedString> = self
            .visible(cx)
            .iter()
            .map(|e| e.item.key.clone())
            .collect();
        if keys.is_empty() {
            return false;
        }
        let last = keys.len() - 1;
        let columns = self.columns.max(1);
        let at = self
            .selected
            .as_ref()
            .and_then(|k| keys.iter().position(|key| key == k));
        let next = match (name, at) {
            ("left" | "right" | "up" | "down", None) => 0,
            ("left", Some(at)) => at.saturating_sub(1),
            ("right", Some(at)) => (at + 1).min(last),
            ("up", Some(at)) if at >= columns => at - columns,
            ("up", Some(at)) => at,
            ("down", Some(at)) if at + columns <= last => at + columns,
            ("down", Some(at)) if at / columns < last / columns => last,
            ("down", Some(at)) => at,
            ("home", _) => 0,
            ("end", _) => last,
            _ => return false,
        };
        self.selected = Some(keys[next].clone());
        self.scroll
            .scroll_to_item(next / columns, ScrollStrategy::Nearest);
        cx.notify();
        true
    }

    fn grid_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" | "space" => self.open_selected(cx),
            "f" => {
                if let Some(key) = self.selected.clone() {
                    self.toggle_favorite(&key, cx);
                }
            }
            other => {
                if !self.step(other, cx) {
                    return;
                }
            }
        }
        cx.stop_propagation();
    }

    fn tile(&self, entry: &LibraryEntry, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let key = entry.item.key.clone();
        let covered = self.covered(&entry.item);
        let selected = self.selected.as_ref() == Some(&key);
        let favorite = self.options.favorites.contains(&key);
        let image = (!covered)
            .then(|| self.tiles.get(&key))
            .flatten()
            .and_then(|t| t.loaded.as_ref())
            .map(|l| l.image.clone());
        let weak = cx.weak_entity();
        let seen = key.clone();
        let picture = canvas(
            |_, _, _| {},
            move |bounds, (), window, cx: &mut App| {
                if covered || !bounds.intersects(&window.content_mask().bounds) {
                    return;
                }
                if let Some(image) = &image {
                    let size = image.size(0);
                    let target = contain(
                        bounds,
                        size.width.0.max(0) as u32,
                        size.height.0.max(0) as u32,
                    );
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        let _ = window.paint_image(
                            target,
                            target,
                            Corners::default(),
                            image.clone(),
                            0,
                            false,
                        );
                    });
                }
                let (weak, seen) = (weak.clone(), seen.clone());
                window.defer(cx, move |window, cx| {
                    let _ = weak.update(cx, |this, cx| this.seen(&seen, window, cx));
                });
            },
        )
        .size_full();
        // What a screen reader hears: nothing about a covered entry.
        let named: SharedString = if covered {
            "Hidden spoiler. Press to reveal.".into()
        } else if favorite {
            format!("{}, favorite", entry.title).into()
        } else {
            entry.title.clone()
        };
        let label: Option<SharedString> = if covered {
            Some("Reveal spoiler".into())
        } else if self.tiles.get(&key).is_some_and(|t| t.loaded.is_some()) {
            None
        } else {
            Some(entry.title.clone())
        };
        let badge = !covered && matches!(entry.item.kind, MediaKind::Gif | MediaKind::GifVideo);
        let clicked = key.clone();
        let spoken = key.clone();
        let starred = key.clone();
        let spoken_weak = cx.weak_entity();
        div()
            .id(SharedString::from(format!("tile-{key}")))
            .role(Role::ListBoxOption)
            .aria_label(named)
            .aria_selected(selected)
            .relative()
            .flex_none()
            .w(px(TILE.0))
            .h(px(TILE.1))
            .overflow_hidden()
            .rounded(px(3.))
            .bg(common::stage_color())
            .border_2()
            .border_color(if selected { c.accent } else { c.line })
            .on_click(cx.listener(move |this, _: &ClickEvent, window, cx| {
                window.focus(&this.grid, cx);
                this.select(&clicked, cx);
                this.activate(&clicked, cx);
            }))
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                let _ = spoken_weak.update(cx, |this, cx| this.activate(&spoken, cx));
            })
            .child(picture)
            .children(label.map(|label| {
                div()
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(px(6.))
                    .text_size(px(11.))
                    .text_color(rgb(0xE8E9F1))
                    .child(div().max_w_full().truncate().child(label))
            }))
            .when(badge, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(4.))
                        .bottom(px(4.))
                        .px(px(4.))
                        .rounded(px(3.))
                        .bg(c.bar)
                        .text_color(c.ink)
                        .text_size(px(10.))
                        .child("GIF"),
                )
            })
            .when(!covered || favorite, |this| {
                this.child(
                    // Backed, so the star shows on a light picture too.
                    div()
                        .absolute()
                        .top(px(2.))
                        .right(px(2.))
                        .rounded(px(3.))
                        .bg(rgba(0x090A0DAB))
                        .child(
                            Button::glyph(
                                SharedString::from(format!("star-{key}")),
                                if favorite { "\u{e735}" } else { "\u{e734}" },
                                if favorite {
                                    "Remove from favorites"
                                } else {
                                    "Add to favorites"
                                },
                            )
                            .color(if favorite {
                                rgb(0xF6CD82).into()
                            } else {
                                rgb(0xE8E9F1).into()
                            })
                            .height(px(24.))
                            .width(px(24.))
                            .on_click(cx.listener(
                                move |this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.toggle_favorite(&starred, cx);
                                },
                            )),
                        ),
                )
            })
    }

    fn rows(
        &mut self,
        range: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let columns = self.columns.max(1);
        let entries: Vec<LibraryEntry> = self
            .visible(cx)
            .into_iter()
            .skip(range.start * columns)
            .take(range.len() * columns)
            .cloned()
            .collect();
        entries
            .chunks(columns)
            .map(|row| {
                let tiles: Vec<_> = row
                    .iter()
                    .map(|entry| self.tile(entry, cx).into_any_element())
                    .collect();
                div()
                    .flex()
                    .gap(px(GAP))
                    .px(px(SIDE))
                    .pb(px(GAP))
                    .children(tiles)
                    .into_any_element()
            })
            .collect()
    }
}

impl Render for MediaLibrary {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let matches = self.visible(cx).len();
        let columns = self.columns.max(1);
        let weak = cx.weak_entity();
        let measure = canvas(
            move |bounds, window, cx| {
                let width = bounds.size.width.as_f32();
                let fit = (((width - 2. * SIDE + GAP) / (TILE.0 + GAP)) as usize).max(1);
                if fit != columns {
                    let weak = weak.clone();
                    window.defer(cx, move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.columns = fit;
                            cx.notify();
                        });
                    });
                }
            },
            |_, (), _, _| {},
        )
        .absolute()
        .size_full();
        let empty = (matches == 0).then(|| {
            if self.terms(cx).is_empty() {
                "Nothing here yet."
            } else {
                "No matches."
            }
        });
        let sections: Vec<_> = self
            .sections
            .iter()
            .enumerate()
            .map(|(index, section)| {
                Button::new(("library-section", index), section.name.clone())
                    .flat()
                    .toggled(index == self.section)
                    .height(px(28.))
                    .on_click(cx.listener(move |this, _, _, cx| this.show_section(index, cx)))
            })
            .collect();
        div()
            .id("media-library")
            .role(Role::Group)
            .aria_label("Media library")
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        if this.search.read(cx).value().is_empty() {
                            cx.emit(LibraryEvent::Close);
                        } else {
                            this.search
                                .update(cx, |input, cx| input.set_value("", window, cx));
                            this.filtered(cx);
                        }
                    }
                    "down" if this.search.read(cx).focus_handle(cx).is_focused(window) => {
                        window.focus(&this.grid, cx);
                        this.step("down", cx);
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(
                common::search_box(&self.search, "Search library", window, cx)
                    .flex_none()
                    .m(px(8.)),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .border_t_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .id("library-sections")
                            .role(Role::Group)
                            .aria_label("Library sections")
                            .flex()
                            .flex_none()
                            .flex_col()
                            .w(px(130.))
                            .p(px(4.))
                            .gap(px(2.))
                            .overflow_y_scroll()
                            .bg(c.bar)
                            .children(sections),
                    )
                    .child(
                        div()
                            .id("library-grid")
                            .role(Role::ListBox)
                            .aria_label("Media")
                            .relative()
                            .flex_1()
                            .min_w_0()
                            .pt(px(SIDE))
                            .bg(c.base)
                            .track_focus(&self.grid)
                            .on_key_down(cx.listener(Self::grid_key))
                            .child(measure)
                            .child(
                                uniform_list(
                                    "library-rows",
                                    matches.div_ceil(columns),
                                    cx.processor(Self::rows),
                                )
                                .track_scroll(&self.scroll)
                                .size_full(),
                            )
                            .children(empty.map(|text| {
                                div()
                                    .id("library-empty")
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .text_color(c.faint)
                                    .child(text)
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .justify_between()
                    .items_center()
                    .px(px(12.))
                    .py(px(4.))
                    .bg(c.bar)
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(format!(
                        "{matches} {}",
                        if matches == 1 { "item" } else { "items" }
                    ))
                    .child("Enter to open · F to favorite"),
            )
    }
}
