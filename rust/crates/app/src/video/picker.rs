//! The capture picker: Screens and Applications, search, thumbnails, refresh and keyboard
//! selection.
//!
//! Creating a [`CapturePicker`] is the explicit user action that lists sources. It chooses a
//! source and nothing else: sharing starts only from the Go Live window.

use super::{
    common::{self, UNAVAILABLE},
    picture,
};
use crate::{
    calls::{CallCenter, CallCenterEvent},
    icons::{glyph, symbol},
    theme::theme,
    ui::Button,
};
use aaacord_session::calls::contract::CallCmd;
use aaacord_types::media::{CaptureKind, CaptureSource, Picture};
use gpui::{
    AccessibleAction, App, AppContext as _, ClickEvent, ContentMask, Context, Corners, Entity,
    EventEmitter, FocusHandle, Focusable, FontWeight, InteractiveElement as _, IntoElement,
    KeyDownEvent, ParentElement as _, Render, RenderImage, Role, ScrollStrategy, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, UniformListScrollHandle, Window,
    canvas, div, prelude::FluentBuilder as _, px, uniform_list,
};
use gpui_component::input::{InputEvent, InputState};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

/// The title and size of the window or dialog this view is made for.
pub const PICKER_TITLE: &str = "Share a screen or window - Houki";
pub const PICKER_SIZE: (f32, f32) = (780., 560.);
pub const PICKER_MIN_SIZE: (f32, f32) = (560., 380.);

/// The size asked for with every thumbnail.
pub const THUMBNAIL: (u32, u32) = (184, 104);
/// Thumbnails kept at once; the least recently drawn is released.
const MAX_THUMBNAILS: usize = 48;

const CARD: f32 = 198.;
const GAP: f32 = 10.;
const SIDE: f32 = 12.;

/// Identifies a source however its title changes.
pub(crate) type Key = (CaptureKind, isize, u32);

pub(crate) fn key(source: &CaptureSource) -> Key {
    (source.kind, source.handle, source.process)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerTab {
    Screens,
    Applications,
}

impl PickerTab {
    fn kind(self) -> CaptureKind {
        match self {
            PickerTab::Screens => CaptureKind::Monitor,
            PickerTab::Applications => CaptureKind::Window,
        }
    }
    fn label(self) -> &'static str {
        match self {
            PickerTab::Screens => "Screens",
            PickerTab::Applications => "Applications",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PickerEvent {
    Chosen(CaptureSource),
    Cancelled,
}

pub struct CapturePicker {
    center: Entity<CallCenter>,
    search: Entity<InputState>,
    grid: FocusHandle,
    tabs: [FocusHandle; 2],
    scroll: UniformListScrollHandle,
    tab: PickerTab,
    sources: Vec<CaptureSource>,
    /// A list was asked for, and an answer has arrived.
    listed: bool,
    arrived: bool,
    selected: Option<Key>,
    lost: bool,
    thumbnails: HashMap<Key, (Arc<RenderImage>, u64)>,
    requested: HashSet<Key>,
    unavailable: HashSet<Key>,
    clock: u64,
    columns: usize,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<PickerEvent> for CapturePicker {}

impl Focusable for CapturePicker {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.search.read(cx).focus_handle(cx)
    }
}

impl CapturePicker {
    /// Lists the sources once, if there is an engine, and puts the caret in the search box.
    pub fn new(center: Entity<CallCenter>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search =
            cx.new(|cx| InputState::new(window, cx).placeholder("Search screens and windows"));
        let typed =
            cx.subscribe_in(
                &search,
                window,
                |this, _, event: &InputEvent, _, cx| match event {
                    InputEvent::Change => this.filtered(cx),
                    InputEvent::PressEnter { .. } => this.confirm(cx),
                    _ => {}
                },
            );
        let heard = cx.subscribe_in(
            &center,
            window,
            |this, _, event: &CallCenterEvent, window, cx| match event {
                CallCenterEvent::Sources => this.apply(cx),
                CallCenterEvent::Thumbnail { source, picture } => {
                    this.thumbnail(source, picture.as_ref(), window, cx)
                }
                CallCenterEvent::Changed => this.changed(cx),
                _ => {}
            },
        );
        // As the C# picker: coming back to it lists again, so closed windows go away.
        let activated = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() && this.arrived {
                this.list(cx);
            }
        });
        cx.on_release(|this: &mut Self, cx| {
            for (_, (image, _)) in this.thumbnails.drain() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let tabs = [cx.focus_handle(), cx.focus_handle()];
        let grid = cx.focus_handle().tab_index(0).tab_stop(true);
        let mut this = Self {
            center,
            search,
            grid,
            tabs,
            scroll: UniformListScrollHandle::new(),
            tab: PickerTab::Screens,
            sources: Vec::new(),
            listed: false,
            arrived: false,
            selected: None,
            lost: false,
            thumbnails: HashMap::new(),
            requested: HashSet::new(),
            unavailable: HashSet::new(),
            clock: 0,
            columns: 3,
            _subscriptions: vec![typed, heard, activated],
        };
        this.list(cx);
        this.search.update(cx, |input, cx| input.focus(window, cx));
        this
    }

    fn available(&self, cx: &App) -> bool {
        self.center.read(cx).available()
    }

    fn list(&mut self, cx: &mut Context<Self>) {
        if self
            .center
            .update(cx, |center, _| center.send(CallCmd::ListSources))
        {
            self.listed = true;
        }
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        if !self.available(cx) {
            self.listed = false;
            self.arrived = false;
            self.sources.clear();
            self.selected = None;
            cx.notify();
        } else if !self.listed {
            self.list(cx);
            cx.notify();
        }
    }

    /// Lists again and lets the visible thumbnails be asked for anew.
    pub fn refresh(&mut self, cx: &mut Context<Self>) {
        self.requested.clear();
        self.unavailable.clear();
        self.list(cx);
        cx.notify();
    }

    /// The system has a chooser of its own, so there is one entry and nothing to filter.
    fn chooser(&self) -> bool {
        self.sources.iter().any(CaptureSource::is_chooser)
    }

    fn apply(&mut self, cx: &mut Context<Self>) {
        let mut sources = self.center.read(cx).sources().to_vec();
        sources.sort_by_key(|s| s.kind != CaptureKind::Monitor);
        self.sources = sources;
        self.arrived = true;
        let present: HashSet<Key> = self.sources.iter().map(key).collect();
        let gone: Vec<Key> = self
            .thumbnails
            .keys()
            .filter(|k| !present.contains(k))
            .copied()
            .collect();
        for k in gone {
            if let Some((image, _)) = self.thumbnails.remove(&k) {
                cx.drop_image(image, None);
            }
        }
        self.requested.retain(|k| present.contains(k));
        self.unavailable.retain(|k| present.contains(k));
        // A source that closed is never replaced by another one.
        if self.selected.is_some_and(|k| !present.contains(&k)) {
            self.selected = None;
            self.lost = !self.chooser();
        }
        // The only choice is ready for Enter.
        if let Some(only) = self.sources.iter().find(|s| s.is_chooser()) {
            self.tab = match only.kind {
                CaptureKind::Monitor => PickerTab::Screens,
                CaptureKind::Window => PickerTab::Applications,
            };
            self.selected = Some(key(only));
        }
        cx.notify();
    }

    fn thumbnail(
        &mut self,
        source: &CaptureSource,
        picture: Option<&Picture>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let k = key(source);
        if !self.sources.iter().any(|s| key(s) == k) {
            return;
        }
        let Some(image) = picture.and_then(picture::render_image) else {
            if !self.thumbnails.contains_key(&k) {
                self.unavailable.insert(k);
                cx.notify();
            }
            return;
        };
        self.clock += 1;
        if let Some((old, _)) = self.thumbnails.insert(k, (image, self.clock)) {
            cx.drop_image(old, Some(window));
        }
        self.unavailable.remove(&k);
        while self.thumbnails.len() > MAX_THUMBNAILS {
            let Some(oldest) = self
                .thumbnails
                .iter()
                .filter(|(other, _)| **other != k)
                .min_by_key(|(_, (_, used))| *used)
                .map(|(other, _)| *other)
            else {
                break;
            };
            if let Some((image, _)) = self.thumbnails.remove(&oldest) {
                cx.drop_image(image, Some(window));
            }
            // It may be asked for again when it next shows.
            self.requested.remove(&oldest);
        }
        cx.notify();
    }

    /// Called while a card is painted on screen.
    fn seen(&mut self, source: &CaptureSource, cx: &mut Context<Self>) {
        let k = key(source);
        if self.requested.contains(&k) {
            return;
        }
        let command = CallCmd::Thumbnail {
            source: source.clone(),
            max: THUMBNAIL,
        };
        if self.center.update(cx, |center, _| center.send(command)) {
            self.requested.insert(k);
        }
    }

    pub fn tab(&self) -> PickerTab {
        self.tab
    }

    pub fn set_tab(&mut self, tab: PickerTab, cx: &mut Context<Self>) {
        if tab == self.tab {
            return;
        }
        self.tab = tab;
        self.scroll.scroll_to_item(0, ScrollStrategy::Top);
        // Only what is shown can be confirmed.
        self.filtered(cx);
    }

    /// The search box, for the host that wants to put text in it.
    pub fn search(&self) -> &Entity<InputState> {
        &self.search
    }

    /// The sources on the current tab that match the search.
    pub fn visible(&self, cx: &App) -> Vec<CaptureSource> {
        let query = self.search.read(cx).value().trim().to_lowercase();
        self.sources
            .iter()
            .filter(|s| s.kind == self.tab.kind())
            .filter(|s| {
                query.is_empty()
                    || s.title.to_lowercase().contains(&query)
                    || s.detail.to_lowercase().contains(&query)
            })
            .cloned()
            .collect()
    }

    fn filtered(&mut self, cx: &mut Context<Self>) {
        if let Some(k) = self.selected
            && !self.visible(cx).iter().any(|s| key(s) == k)
        {
            self.selected = None;
        }
        cx.notify();
    }

    /// The source a confirmation would choose.
    pub fn selected(&self, cx: &App) -> Option<CaptureSource> {
        let k = self.selected?;
        self.visible(cx).into_iter().find(|s| key(s) == k)
    }

    pub fn select(&mut self, source: &CaptureSource, cx: &mut Context<Self>) {
        let k = key(source);
        if self.visible(cx).iter().any(|s| key(s) == k) {
            self.selected = Some(k);
            self.lost = false;
            cx.notify();
        }
    }

    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        if let Some(source) = self.selected(cx) {
            cx.emit(PickerEvent::Chosen(source));
        }
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(PickerEvent::Cancelled);
    }

    fn step(&mut self, key_name: &str, cx: &mut Context<Self>) -> bool {
        let visible = self.visible(cx);
        if visible.is_empty() {
            return false;
        }
        let last = visible.len() - 1;
        let at = self
            .selected
            .and_then(|k| visible.iter().position(|s| key(s) == k));
        let next = match (key_name, at) {
            ("left" | "right" | "up" | "down", None) => 0,
            ("left", Some(at)) => at.saturating_sub(1),
            ("right", Some(at)) => (at + 1).min(last),
            ("up", Some(at)) if at >= self.columns => at - self.columns,
            ("up", Some(at)) => at,
            ("down", Some(at)) if at + self.columns <= last => at + self.columns,
            // The last row may be short.
            ("down", Some(at)) if at / self.columns < last / self.columns => last,
            ("down", Some(at)) => at,
            ("home", _) => 0,
            ("end", _) => last,
            _ => return false,
        };
        self.selected = Some(key(&visible[next]));
        self.lost = false;
        self.scroll
            .scroll_to_item(next / self.columns.max(1), ScrollStrategy::Nearest);
        cx.notify();
        true
    }

    fn grid_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "enter" => {
                cx.stop_propagation();
                self.confirm(cx);
            }
            other => {
                if self.step(other, cx) {
                    cx.stop_propagation();
                }
            }
        }
    }

    fn tab_button(&self, tab: PickerTab, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let on = self.tab == tab;
        let count = self.sources.iter().filter(|s| s.kind == tab.kind()).count();
        let handle = self.tabs[tab as usize].clone().tab_index(0).tab_stop(true);
        let label: SharedString = tab.label().into();
        div()
            .id(("picker-tab", tab as usize))
            .role(Role::Tab)
            .aria_label(format!("{label}, {count}"))
            .aria_selected(on)
            .track_focus(&handle)
            .flex()
            .items_center()
            .gap(px(6.))
            .h(px(30.))
            .px(px(10.))
            .border_b_2()
            .border_color(if on { c.accent } else { c.bar })
            .text_size(px(12.))
            .font_weight(FontWeight::SEMIBOLD)
            .text_color(if on { c.ink } else { c.faint })
            .hover(move |s| s.bg(c.hover))
            .focus_visible(move |s| s.bg(c.selection))
            .on_click(cx.listener(move |this, _, _, cx| this.set_tab(tab, cx)))
            .on_a11y_action(AccessibleAction::Click, {
                let weak = cx.weak_entity();
                move |_, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.set_tab(tab, cx));
                }
            })
            .child(label)
            .child(
                div()
                    .text_color(c.faint)
                    .font_weight(FontWeight::NORMAL)
                    .child(count.to_string()),
            )
    }

    fn card(&self, source: CaptureSource, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        let k = key(&source);
        let selected = self.selected == Some(k);
        let image = self.thumbnails.get(&k).map(|(image, _)| image.clone());
        let chooser = source.is_chooser();
        let missing = image.is_none() && self.unavailable.contains(&k);
        // Nothing to draw before the system has been asked.
        let wanted = !chooser && !self.requested.contains(&k);
        let weak = cx.weak_entity();
        let seen = source.clone();
        let thumb = canvas(
            |_, _, _| {},
            move |bounds, (), window, cx: &mut App| {
                let mask = window.content_mask().bounds;
                if !bounds.intersects(&mask) {
                    return;
                }
                if let Some(image) = &image {
                    let size = image.size(0);
                    let target = picture::cover(
                        bounds,
                        size.width.0.max(0) as u32,
                        size.height.0.max(0) as u32,
                    );
                    window.with_content_mask(Some(ContentMask { bounds }), |window| {
                        let _ = window.paint_image(
                            bounds.intersect(&target),
                            target,
                            Corners::default(),
                            image.clone(),
                            0,
                            false,
                        );
                    });
                }
                if wanted {
                    let (weak, seen) = (weak.clone(), seen.clone());
                    cx.defer(move |cx| {
                        let _ = weak.update(cx, |this, cx| this.seen(&seen, cx));
                    });
                }
            },
        )
        .size_full();
        let (named, detail): (String, String) = if chooser {
            (source.title.to_string(), "Opens a system dialog".into())
        } else {
            let kind = common::kind_word(&source);
            (
                format!("{kind} {}, {}", source.title, source.detail),
                source.detail.to_string(),
            )
        };
        let clicked = source.clone();
        let spoken = source.clone();
        let weak = cx.weak_entity();
        div()
            .id(("source", source.handle as usize))
            .role(Role::ListBoxOption)
            .aria_label(named)
            .aria_selected(selected)
            .flex_none()
            .w(px(CARD))
            .rounded(px(4.))
            .bg(if selected { c.selection } else { c.bar })
            .map(|this| {
                if selected {
                    this.border_2().border_color(c.accent).p(px(5.))
                } else {
                    this.border_1()
                        .border_color(c.line)
                        .p(px(6.))
                        .hover(move |s| s.bg(c.hover))
                }
            })
            .on_click(cx.listener(move |this, event: &ClickEvent, window, cx| {
                window.focus(&this.grid, cx);
                this.select(&clicked, cx);
                // One entry is nothing to weigh up: a click opens the system's chooser.
                if clicked.is_chooser() || event.click_count() >= 2 {
                    this.confirm(cx);
                }
            }))
            .on_a11y_action(AccessibleAction::Click, move |_, _, cx| {
                let _ = weak.update(cx, |this, cx| this.select(&spoken, cx));
            })
            .child(
                div()
                    .relative()
                    .w(px(THUMBNAIL.0 as f32))
                    .h(px(THUMBNAIL.1 as f32))
                    .rounded(px(3.))
                    .overflow_hidden()
                    .bg(common::stage_color())
                    .child(thumb)
                    .when(chooser, |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    symbol(glyph::SCREEN, px(32.), cx)
                                        .text_color(gpui::rgb(0x8B8D9C)),
                                ),
                        )
                    })
                    .when(missing, |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .text_size(px(11.))
                                .text_color(gpui::rgb(0x8B8D9C))
                                .child("Preview unavailable"),
                        )
                    }),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .mt(px(6.))
                    .px(px(1.))
                    .gap(px(6.))
                    .when(!chooser && source.kind == CaptureKind::Monitor, |this| {
                        this.child(symbol(glyph::SCREEN, px(16.), cx).text_color(c.faint))
                    })
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .child(
                                div()
                                    .text_size(px(12.))
                                    .line_height(px(16.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .truncate()
                                    .child(SharedString::from(source.title.to_string())),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .line_height(px(15.))
                                    .text_color(c.faint)
                                    .truncate()
                                    .child(SharedString::from(detail)),
                            ),
                    ),
            )
    }

    fn rows(
        &mut self,
        range: std::ops::Range<usize>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<gpui::AnyElement> {
        let visible = self.visible(cx);
        let columns = self.columns.max(1);
        range
            .map(|row| {
                let cards: Vec<_> = visible
                    .iter()
                    .skip(row * columns)
                    .take(columns)
                    .cloned()
                    .map(|source| self.card(source, cx).into_any_element())
                    .collect();
                div()
                    .flex()
                    .gap(px(GAP))
                    .px(px(SIDE))
                    .pb(px(GAP))
                    .children(cards)
                    .into_any_element()
            })
            .collect()
    }

    fn empty_text(&self, matches: usize, cx: &App) -> Option<&'static str> {
        if !self.available(cx) {
            Some(UNAVAILABLE)
        } else if !self.arrived {
            Some("Looking for screens and windows…")
        } else if matches == 0 {
            Some("No screens or windows found.")
        } else {
            None
        }
    }

    fn hint(&self, matches: usize) -> SharedString {
        const ACTION: &str = "Double-click or press Enter to share";
        if self.lost {
            return "That source closed. Choose another.".into();
        }
        if self.chooser() {
            return "Choose what to share in the system dialog".into();
        }
        let total = self
            .sources
            .iter()
            .filter(|s| s.kind == self.tab.kind())
            .count();
        let noun = if total == 1 { "source" } else { "sources" };
        if total == 0 {
            ACTION.into()
        } else if matches == total {
            format!("{total} {noun} · {ACTION}").into()
        } else {
            format!("{matches} of {total} sources · {ACTION}").into()
        }
    }
}

impl Render for CapturePicker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let chooser = self.chooser();
        // The search box is not drawn for a chooser, so the keys have to go to the grid.
        if chooser && self.search.read(cx).focus_handle(cx).is_focused(window) {
            window.focus(&self.grid, cx);
        }
        let matches = self.visible(cx).len();
        let columns = self.columns.max(1);
        let empty = self.empty_text(matches, cx);
        let available = self.available(cx);
        let can_confirm = self.selected(cx).is_some();
        let grid = self.grid.clone();
        let weak = cx.weak_entity();
        // The column count follows the width the grid was given.
        let measure = canvas(
            move |bounds, _, cx| {
                let width = bounds.size.width.as_f32();
                let fit = (((width - 2. * SIDE + GAP) / (CARD + GAP)) as usize).max(1);
                if fit != columns {
                    let weak = weak.clone();
                    cx.defer(move |cx| {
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

        div()
            .id("capture-picker")
            .role(Role::Group)
            .aria_label("Choose what to share")
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink)
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if event.keystroke.modifiers.modified() {
                    return;
                }
                match event.keystroke.key.as_str() {
                    "escape" => this.cancel(cx),
                    // From the search box into the grid.
                    "down" if this.search.read(cx).focus_handle(cx).is_focused(window) => {
                        window.focus(&this.grid, cx);
                        this.step("down", cx);
                    }
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .when(!chooser, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(6.))
                        .px(px(10.))
                        .py(px(8.))
                        .bg(c.bar)
                        .child(
                            common::search_box(&self.search, "Search sources", window, cx).flex_1(),
                        )
                        .child(
                            Button::glyph("picker-refresh", glyph::REFRESH, "Refresh sources")
                                .disabled(!available)
                                .width(px(32.))
                                .on_click(cx.listener(|this, _, _, cx| this.refresh(cx))),
                        ),
                )
                .child(
                    div()
                        .id("picker-tabs")
                        .role(Role::TabList)
                        .flex()
                        .flex_none()
                        .px(px(8.))
                        .bg(c.bar)
                        .border_b_1()
                        .border_color(c.line)
                        .child(self.tab_button(PickerTab::Screens, cx))
                        .child(self.tab_button(PickerTab::Applications, cx)),
                )
            })
            .child(
                div()
                    .id("picker-grid")
                    .role(Role::ListBox)
                    .aria_label("Capture sources")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .pt(px(SIDE))
                    .bg(c.base)
                    .track_focus(&grid)
                    .on_key_down(cx.listener(Self::grid_key))
                    .child(measure)
                    .child(
                        uniform_list(
                            "picker-rows",
                            if empty.is_some() {
                                0
                            } else {
                                matches.div_ceil(columns)
                            },
                            cx.processor(Self::rows),
                        )
                        .track_scroll(&self.scroll)
                        .size_full(),
                    )
                    .children(empty.map(|text| {
                        div()
                            .id("picker-empty")
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p(px(24.))
                            .text_color(c.faint)
                            .child(text)
                    })),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .px(px(12.))
                    .py(px(8.))
                    .bg(c.bar)
                    .border_t_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(c.faint)
                            .child(self.hint(matches)),
                    )
                    .child(
                        Button::new("picker-cancel", "Cancel")
                            .width(px(78.))
                            .height(px(30.))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        Button::new("picker-confirm", if chooser { "Choose" } else { "Share" })
                            .primary()
                            .width(px(86.))
                            .height(px(30.))
                            .disabled(!can_confirm)
                            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                    ),
            )
    }
}
