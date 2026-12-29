//! Context menus and the menu bar: submenus, icons, check marks and keyboard navigation.
//!
//! `MenuModel` holds the navigation rules without any UI. `MenuView` draws one menu tree,
//! `MenuBar` owns a row of titles, and `open_context_menu` floats a menu at a point.

use crate::{
    icons::{Vector, symbol, vector},
    theme::theme,
};
use gpui::{
    AnyElement, App, AppContext as _, Bounds, Context, Entity, EventEmitter, FocusHandle,
    Focusable, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _,
    Pixels, Point, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Toggled, Window, anchored, canvas, deferred, div, prelude::FluentBuilder as _,
    px,
};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, Debug)]
pub struct MenuItem {
    pub id: SharedString,
    pub label: SharedString,
    pub glyph: Option<&'static str>,
    pub shortcut: SharedString,
    pub checked: Option<bool>,
    pub enabled: bool,
    pub submenu: Vec<MenuEntry>,
}

impl MenuItem {
    pub fn new(id: impl Into<SharedString>, label: impl Into<SharedString>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            glyph: None,
            shortcut: SharedString::default(),
            checked: None,
            enabled: true,
            submenu: Vec::new(),
        }
    }
    pub fn glyph(mut self, glyph: &'static str) -> Self {
        self.glyph = Some(glyph);
        self
    }
    pub fn shortcut(mut self, shortcut: impl Into<SharedString>) -> Self {
        self.shortcut = shortcut.into();
        self
    }
    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = Some(checked);
        self
    }
    pub fn enabled(mut self, enabled: bool) -> Self {
        self.enabled = enabled;
        self
    }
    pub fn submenu(mut self, entries: Vec<MenuEntry>) -> Self {
        self.submenu = entries;
        self
    }
}

#[derive(Clone, Debug)]
pub enum MenuEntry {
    Item(MenuItem),
    Separator,
}

impl From<MenuItem> for MenuEntry {
    fn from(item: MenuItem) -> Self {
        MenuEntry::Item(item)
    }
}

/// What a key or click asks the owner of a menu to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuOutcome {
    /// Nothing to report; the key was not used.
    Ignored,
    /// The highlight or the open submenus changed.
    Changed,
    Activate(SharedString),
    Dismiss,
    /// Left or right at the edge of the tree: move along a menu bar.
    Sideways(i8),
}

/// Navigation state of an open menu tree.
#[derive(Clone, Debug)]
pub struct MenuModel {
    entries: Vec<MenuEntry>,
    /// Index of the open submenu's parent at each level.
    path: Vec<usize>,
    /// Highlighted row per open level; always `path.len() + 1` long.
    highlight: Vec<Option<usize>>,
}

impl MenuModel {
    pub fn new(entries: Vec<MenuEntry>) -> Self {
        Self {
            entries,
            path: Vec::new(),
            highlight: vec![None],
        }
    }

    pub fn depth(&self) -> usize {
        self.path.len()
    }

    pub fn path(&self) -> &[usize] {
        &self.path
    }

    pub fn highlighted(&self, level: usize) -> Option<usize> {
        self.highlight.get(level).copied().flatten()
    }

    pub fn level(&self, level: usize) -> &[MenuEntry] {
        let mut entries = self.entries.as_slice();
        for &index in self.path.iter().take(level) {
            match entries.get(index) {
                Some(MenuEntry::Item(item)) => entries = &item.submenu,
                _ => return &[],
            }
        }
        entries
    }

    fn item(&self, level: usize, index: usize) -> Option<&MenuItem> {
        match self.level(level).get(index) {
            Some(MenuEntry::Item(item)) => Some(item),
            _ => None,
        }
    }

    fn selectable(&self, level: usize) -> Vec<usize> {
        (0..self.level(level).len())
            .filter(|&index| self.item(level, index).is_some_and(|item| item.enabled))
            .collect()
    }

    /// Moves the highlight at the deepest level, skipping separators and disabled rows.
    pub fn step(&mut self, delta: i32) {
        let level = self.depth();
        let rows = self.selectable(level);
        if rows.is_empty() {
            return;
        }
        let count = rows.len() as i32;
        let next = match self
            .highlighted(level)
            .and_then(|current| rows.iter().position(|&row| row == current))
        {
            Some(at) => (at as i32 + delta).rem_euclid(count),
            None if delta > 0 => 0,
            None => count - 1,
        };
        self.highlight[level] = Some(rows[next as usize]);
    }

    pub fn highlight_first(&mut self) {
        let level = self.depth();
        self.highlight[level] = self.selectable(level).first().copied();
    }

    fn open_submenu(&mut self) -> bool {
        let level = self.depth();
        let Some(index) = self.highlighted(level) else {
            return false;
        };
        let Some(item) = self.item(level, index) else {
            return false;
        };
        if !item.enabled || item.submenu.is_empty() {
            return false;
        }
        self.path.push(index);
        self.highlight.push(None);
        self.highlight_first();
        true
    }

    fn close_submenu(&mut self) -> bool {
        if self.path.pop().is_none() {
            return false;
        }
        self.highlight.pop();
        true
    }

    /// Pointer movement over a row: highlights it and opens or closes submenus to match.
    pub fn hover(&mut self, level: usize, index: usize) -> bool {
        if level > self.depth() {
            return false;
        }
        let Some(item) = self.item(level, index) else {
            return false;
        };
        let opens = item.enabled && !item.submenu.is_empty();
        let enabled = item.enabled;
        let same = self.highlighted(level) == Some(index)
            && (!opens || self.path.get(level) == Some(&index));
        if same {
            return false;
        }
        self.path.truncate(level);
        self.highlight.truncate(level + 1);
        self.highlight[level] = enabled.then_some(index);
        if opens {
            self.path.push(index);
            self.highlight.push(None);
        }
        true
    }

    /// A click or Enter on a row.
    pub fn choose(&mut self, level: usize, index: usize) -> MenuOutcome {
        let Some(item) = self.item(level, index) else {
            return MenuOutcome::Ignored;
        };
        if !item.enabled {
            return MenuOutcome::Ignored;
        }
        if item.submenu.is_empty() {
            return MenuOutcome::Activate(item.id.clone());
        }
        self.path.truncate(level);
        self.highlight.truncate(level + 1);
        self.highlight[level] = Some(index);
        self.open_submenu();
        MenuOutcome::Changed
    }

    pub fn key(&mut self, key: &str) -> MenuOutcome {
        match key {
            "down" => self.step(1),
            "up" => self.step(-1),
            "home" => self.highlight_first(),
            "end" => {
                let level = self.depth();
                self.highlight[level] = self.selectable(level).last().copied();
            }
            "right" => {
                if !self.open_submenu() {
                    return MenuOutcome::Sideways(1);
                }
            }
            "left" => {
                if !self.close_submenu() {
                    return MenuOutcome::Sideways(-1);
                }
            }
            "escape" => {
                if !self.close_submenu() {
                    return MenuOutcome::Dismiss;
                }
            }
            "enter" | "space" => {
                let level = self.depth();
                return match self.highlighted(level) {
                    Some(index) => self.choose(level, index),
                    None => MenuOutcome::Ignored,
                };
            }
            _ => return self.type_ahead(key),
        }
        MenuOutcome::Changed
    }

    /// A letter jumps to the next row that starts with it; a single match activates.
    fn type_ahead(&mut self, key: &str) -> MenuOutcome {
        let mut letters = key.chars();
        let (Some(letter), None) = (letters.next(), letters.next()) else {
            return MenuOutcome::Ignored;
        };
        let level = self.depth();
        let matches: Vec<usize> = self
            .selectable(level)
            .into_iter()
            .filter(|&index| {
                self.item(level, index).is_some_and(|item| {
                    item.label
                        .chars()
                        .next()
                        .is_some_and(|first| first.to_lowercase().eq(letter.to_lowercase()))
                })
            })
            .collect();
        let Some(&first) = matches.first() else {
            return MenuOutcome::Ignored;
        };
        if matches.len() == 1 {
            return self.choose(level, first);
        }
        let after = self.highlighted(level);
        let next = matches
            .iter()
            .copied()
            .find(|&index| after.is_none_or(|current| index > current))
            .unwrap_or(first);
        self.highlight[level] = Some(next);
        MenuOutcome::Changed
    }
}

/// Emitted by `MenuView` and `MenuBar`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MenuEvent {
    Activate(SharedString),
    Dismiss,
    Sideways(i8),
}

type Regions = Rc<RefCell<Vec<Bounds<Pixels>>>>;

/// One open menu tree. It takes keyboard focus and gives it back when it closes.
pub struct MenuView {
    model: MenuModel,
    position: Point<Pixels>,
    focus: FocusHandle,
    restore: Option<FocusHandle>,
    closed: bool,
    /// Panel bounds of the last frame, so a press on a submenu is not "outside".
    panels: Regions,
    /// Bounds that must not dismiss the menu, such as menu bar titles.
    keep_open: Regions,
    _focus_out: Subscription,
}

impl EventEmitter<MenuEvent> for MenuView {}

impl Focusable for MenuView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MenuView {
    pub fn new(
        entries: Vec<MenuEntry>,
        position: Point<Pixels>,
        restore: Option<FocusHandle>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let focus_out = cx.on_focus_out(&focus, window, |this, _, window, cx| {
            this.close(MenuEvent::Dismiss, false, window, cx);
        });
        Self {
            model: MenuModel::new(entries),
            position,
            focus,
            restore,
            closed: false,
            panels: Regions::default(),
            keep_open: Regions::default(),
            _focus_out: focus_out,
        }
    }

    pub fn model(&self) -> &MenuModel {
        &self.model
    }

    pub fn position(&self) -> Point<Pixels> {
        self.position
    }

    fn close(
        &mut self,
        event: MenuEvent,
        restore: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.closed {
            return;
        }
        self.closed = true;
        if restore && let Some(handle) = &self.restore {
            window.focus(handle, cx);
        }
        cx.emit(event);
    }

    fn apply(&mut self, outcome: MenuOutcome, window: &mut Window, cx: &mut Context<Self>) {
        match outcome {
            MenuOutcome::Ignored => {}
            MenuOutcome::Changed => cx.notify(),
            MenuOutcome::Activate(id) => self.close(MenuEvent::Activate(id), true, window, cx),
            MenuOutcome::Dismiss => self.close(MenuEvent::Dismiss, true, window, cx),
            MenuOutcome::Sideways(delta) => cx.emit(MenuEvent::Sideways(delta)),
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        if modifiers.control || modifiers.alt || modifiers.platform {
            return;
        }
        let outcome = self.model.key(&event.keystroke.key);
        if outcome != MenuOutcome::Ignored {
            cx.stop_propagation();
        }
        self.apply(outcome, window, cx);
    }

    fn panel(&self, level: usize, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let highlighted = self.model.highlighted(level);
        let open_child = self.model.path().get(level).copied();
        let mut rows: Vec<AnyElement> = Vec::new();
        for (index, entry) in self.model.level(level).iter().enumerate() {
            let MenuEntry::Item(item) = entry else {
                rows.push(
                    div()
                        .h(px(1.))
                        .mx(px(4.))
                        .my(px(3.))
                        .bg(c.line)
                        .into_any_element(),
                );
                continue;
            };
            let has_submenu = !item.submenu.is_empty();
            let checked = item.checked == Some(true);
            let mut row = div()
                .id(("menu-item", level * 1000 + index))
                .role(if item.checked.is_some() {
                    Role::MenuItemCheckBox
                } else {
                    Role::MenuItem
                })
                .aria_label(item.label.clone())
                .relative()
                .flex()
                .items_center()
                .h(px(22.))
                .px(px(8.))
                .rounded(px(2.))
                .when_some(item.checked, |row, on| {
                    row.aria_toggled(if on { Toggled::True } else { Toggled::False })
                })
                .when(has_submenu, |row| {
                    row.aria_expanded(open_child == Some(index))
                })
                .when(!item.shortcut.is_empty(), |row| {
                    row.aria_keyshortcuts(item.shortcut.clone())
                })
                .when(highlighted == Some(index), |row| {
                    row.bg(c.hover).aria_selected(true)
                })
                .when(!item.enabled, |row| row.opacity(0.45))
                .child(
                    div()
                        .w(px(20.))
                        .flex()
                        .justify_center()
                        .when(checked, |this| {
                            this.child(vector(Vector::MenuCheck, px(11.), px(9.), c.ink))
                        })
                        .when(!checked, |this| {
                            this.when_some(item.glyph, |this, glyph| {
                                this.child(symbol(glyph, px(13.), cx))
                            })
                        }),
                )
                .child(
                    div()
                        .flex_1()
                        .whitespace_nowrap()
                        .ml(px(2.))
                        .mr(px(12.))
                        .child(item.label.clone()),
                )
                .when(!item.shortcut.is_empty(), |row| {
                    row.child(
                        div()
                            .ml(px(12.))
                            .whitespace_nowrap()
                            .text_color(c.faint)
                            .child(item.shortcut.clone()),
                    )
                })
                .when(has_submenu, |row| {
                    row.child(div().ml(px(10.)).child(vector(
                        Vector::SubmenuArrow,
                        px(6.),
                        px(10.),
                        c.faint,
                    )))
                })
                .on_mouse_move(cx.listener(move |this, _, _, cx| {
                    if this.model.hover(level, index) {
                        cx.notify();
                    }
                }))
                .on_click(cx.listener(move |this, _, window, cx| {
                    let outcome = this.model.choose(level, index);
                    this.apply(outcome, window, cx);
                }))
                .on_a11y_action(gpui::AccessibleAction::Click, {
                    let entity = cx.entity();
                    move |_, window, cx| {
                        entity.update(cx, |this, cx| {
                            let outcome = this.model.choose(level, index);
                            this.apply(outcome, window, cx);
                        });
                    }
                });
            if open_child == Some(index) {
                let child = self.panel(level + 1, cx);
                row = row.child(
                    div().absolute().top(px(-4.)).left_full().ml(px(5.)).child(
                        deferred(anchored().snap_to_window_with_margin(px(4.)).child(child))
                            .with_priority(3 + level),
                    ),
                );
            }
            rows.push(row.into_any_element());
        }

        let regions = self.panels.clone();
        div()
            .id(("menu", level))
            .role(Role::Menu)
            .occlude()
            .flex()
            .flex_col()
            .min_w(px(150.))
            .p(px(3.))
            .bg(c.bar)
            .border_1()
            .border_color(c.line)
            .font_family(theme.fonts.ui.clone())
            .text_size(px(12.))
            .line_height(px(16.))
            .text_color(c.ink)
            .cursor_default()
            .child(
                canvas(
                    move |bounds, _, _| regions.borrow_mut().push(bounds),
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .children(rows)
            .into_any_element()
    }
}

impl Render for MenuView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.panels.borrow_mut().clear();
        let panels = self.panels.clone();
        let keep_open = self.keep_open.clone();
        div()
            .key_context("Menu")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down_out(cx.listener(
                move |this, event: &gpui::MouseDownEvent, window, cx| {
                    let inside = panels
                        .borrow()
                        .iter()
                        .chain(keep_open.borrow().iter())
                        .any(|bounds| bounds.contains(&event.position));
                    if !inside {
                        // Focus goes to whatever was pressed.
                        this.close(MenuEvent::Dismiss, false, window, cx);
                    }
                },
            ))
            .child(self.panel(0, cx))
    }
}

/// Creates a menu at `position`. The caller keeps the entity, renders it with
/// `context_menu_layer`, subscribes for `MenuEvent`, and drops it on `Activate` or `Dismiss`.
pub fn open_context_menu(
    entries: Vec<MenuEntry>,
    position: Point<Pixels>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<MenuView> {
    let restore = window.focused(cx);
    cx.new(|cx| MenuView::new(entries, position, restore, window, cx))
}

pub fn context_menu_layer(menu: &Entity<MenuView>, cx: &App) -> impl IntoElement {
    deferred(
        anchored()
            .position(menu.read(cx).position)
            .snap_to_window_with_margin(px(4.))
            .child(menu.clone()),
    )
    .with_priority(2)
}

/// Builds one menu title's entries each time it opens, so checks and states are current.
pub type MenuProvider = Rc<dyn Fn(&App) -> Vec<MenuEntry>>;

struct OpenTitle {
    index: usize,
    view: Entity<MenuView>,
    _events: Subscription,
}

/// The row of menu titles under the caption. Alt+letter and F10 open it from anywhere in
/// the window.
pub struct MenuBar {
    titles: Vec<(SharedString, MenuProvider)>,
    focus: Vec<FocusHandle>,
    open: Option<OpenTitle>,
    regions: Regions,
    restore: Option<FocusHandle>,
    _keys: Subscription,
}

impl EventEmitter<MenuEvent> for MenuBar {}

impl MenuBar {
    pub fn new(
        titles: Vec<(&'static str, MenuProvider)>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let handle = window.window_handle();
        let weak = cx.weak_entity();
        let keys = cx.intercept_keystrokes(move |event, window, cx| {
            if window.window_handle() != handle {
                return;
            }
            let stroke = &event.keystroke;
            let Some(bar) = weak.upgrade() else { return };
            let letter = stroke.modifiers.alt
                && !stroke.modifiers.control
                && !stroke.modifiers.platform
                && stroke.key.len() == 1;
            let f10 = stroke.key == "f10" && !stroke.modifiers.modified();
            if !letter && !f10 {
                return;
            }
            let used = bar.update(cx, |bar, cx| {
                let index = if f10 {
                    Some(0)
                } else {
                    bar.mnemonic(&stroke.key)
                };
                if let Some(index) = index {
                    bar.open(index, true, window, cx);
                }
                index.is_some()
            });
            if used {
                cx.stop_propagation();
            }
        });
        let focus = titles
            .iter()
            .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
            .collect();
        Self {
            titles: titles
                .into_iter()
                .map(|(title, provider)| (SharedString::from(title), provider))
                .collect(),
            focus,
            open: None,
            regions: Regions::default(),
            restore: None,
            _keys: keys,
        }
    }

    pub fn open_index(&self) -> Option<usize> {
        self.open.as_ref().map(|open| open.index)
    }

    pub fn open_menu(&self) -> Option<Entity<MenuView>> {
        self.open.as_ref().map(|open| open.view.clone())
    }

    fn mnemonic(&self, key: &str) -> Option<usize> {
        // "Voice" uses O, because View owns V.
        let wanted = key.to_ascii_lowercase();
        self.titles.iter().position(|(title, _)| {
            let letter = if title.as_ref() == "Voice" {
                "o".to_string()
            } else {
                title
                    .chars()
                    .take(1)
                    .collect::<String>()
                    .to_ascii_lowercase()
            };
            letter == wanted
        })
    }

    pub fn open(
        &mut self,
        index: usize,
        keyboard: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some((_, provider)) = self.titles.get(index) else {
            return;
        };
        let entries = provider(cx);
        if self.open.is_none() {
            self.restore = window.focused(cx);
        }
        // Dropping the old view first keeps its focus-out from closing the new one.
        self.open = None;
        let restore = self.restore.clone();
        let keep_open = self.regions.clone();
        let view = cx.new(|cx| {
            let mut view = MenuView::new(entries, Point::default(), restore, window, cx);
            view.keep_open = keep_open;
            if keyboard {
                view.model.highlight_first();
            }
            view
        });
        let events = cx.subscribe_in(&view, window, |this, _, event: &MenuEvent, window, cx| {
            match event {
                MenuEvent::Activate(id) => {
                    this.open = None;
                    cx.emit(MenuEvent::Activate(id.clone()));
                }
                MenuEvent::Dismiss => {
                    this.open = None;
                    cx.emit(MenuEvent::Dismiss);
                }
                MenuEvent::Sideways(delta) => {
                    if let Some(current) = this.open_index() {
                        let count = this.titles.len() as i32;
                        let next = (current as i32 + i32::from(*delta)).rem_euclid(count) as usize;
                        this.open(next, true, window, cx);
                    }
                }
            }
            cx.notify();
        });
        self.open = Some(OpenTitle {
            index,
            view,
            _events: events,
        });
        cx.notify();
    }

    pub fn close(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.open.take().is_some() {
            if let Some(handle) = &self.restore {
                window.focus(handle, cx);
            }
            cx.notify();
        }
    }
}

impl Render for MenuBar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        self.regions.borrow_mut().clear();
        let open = self.open_index();
        let keyboard = window.last_input_was_keyboard();
        let titles = self.titles.iter().enumerate().map(|(index, (title, _))| {
            let regions = self.regions.clone();
            let focused = keyboard && self.focus[index].is_focused(window);
            div()
                .id(("menu-title", index))
                .role(Role::MenuItem)
                .aria_label(title.clone())
                .aria_expanded(open == Some(index))
                .track_focus(&self.focus[index])
                .relative()
                .flex()
                .items_center()
                .h(px(26.))
                .px(px(9.))
                .when(focused, |this| this.bg(c.hover))
                .when(open == Some(index), |this| this.bg(c.selection))
                .when(open.is_none(), |this| {
                    this.hover(move |style| style.bg(c.hover))
                })
                .child(
                    canvas(
                        move |bounds, _, _| regions.borrow_mut().push(bounds),
                        |_, _, _, _| {},
                    )
                    .absolute()
                    .size_full(),
                )
                .child(title.clone())
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        window.prevent_default();
                        if this.open_index() == Some(index) {
                            this.close(window, cx);
                        } else {
                            this.open(index, false, window, cx);
                        }
                    }),
                )
                .on_mouse_move(cx.listener(move |this, _, window, cx| {
                    if this.open_index().is_some_and(|current| current != index) {
                        this.open(index, false, window, cx);
                    }
                }))
                .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space" | "down")
                        && !event.keystroke.modifiers.modified()
                    {
                        cx.stop_propagation();
                        this.open(index, true, window, cx);
                    }
                }))
                .when(open == Some(index), |this| {
                    this.when_some(self.open_menu(), |this, menu| {
                        this.child(
                            div().absolute().left_0().top_full().child(
                                deferred(anchored().snap_to_window_with_margin(px(4.)).child(menu))
                                    .with_priority(2),
                            ),
                        )
                    })
                })
        });
        div()
            .id("menu-bar")
            .role(Role::MenuBar)
            .flex()
            .items_center()
            .font_family(theme.fonts.ui.clone())
            .text_size(px(12.))
            .line_height(px(16.))
            .text_color(c.ink)
            .children(titles.collect::<Vec<_>>())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<MenuEntry> {
        vec![
            MenuItem::new("copy", "Copy").into(),
            MenuItem::new("off", "Cut").enabled(false).into(),
            MenuEntry::Separator,
            MenuItem::new("status", "Set status")
                .submenu(vec![
                    MenuItem::new("online", "Online").into(),
                    MenuItem::new("idle", "Idle").into(),
                ])
                .into(),
            MenuItem::new("delete", "Delete").into(),
        ]
    }

    #[test]
    fn arrows_skip_separators_and_disabled_rows_and_wrap() {
        let mut menu = MenuModel::new(sample());
        menu.key("down");
        assert_eq!(menu.highlighted(0), Some(0));
        menu.key("down");
        assert_eq!(menu.highlighted(0), Some(3));
        menu.key("down");
        menu.key("down");
        assert_eq!(menu.highlighted(0), Some(0));
        menu.key("up");
        assert_eq!(menu.highlighted(0), Some(4));
    }

    #[test]
    fn right_opens_and_left_or_escape_closes_a_submenu() {
        let mut menu = MenuModel::new(sample());
        menu.key("down");
        menu.key("down");
        assert_eq!(menu.key("right"), MenuOutcome::Changed);
        assert_eq!((menu.depth(), menu.highlighted(1)), (1, Some(0)));
        menu.key("down");
        assert_eq!(menu.key("enter"), MenuOutcome::Activate("idle".into()));
        assert_eq!(menu.key("escape"), MenuOutcome::Changed);
        assert_eq!(menu.depth(), 0);
        assert_eq!(menu.key("escape"), MenuOutcome::Dismiss);
    }

    #[test]
    fn sideways_keys_leave_the_tree() {
        let mut menu = MenuModel::new(sample());
        menu.key("down");
        assert_eq!(menu.key("right"), MenuOutcome::Sideways(1));
        assert_eq!(menu.key("left"), MenuOutcome::Sideways(-1));
    }

    #[test]
    fn disabled_rows_never_activate() {
        let mut menu = MenuModel::new(sample());
        assert_eq!(menu.choose(0, 1), MenuOutcome::Ignored);
        assert_eq!(menu.choose(0, 2), MenuOutcome::Ignored);
    }

    #[test]
    fn hovering_opens_and_closes_submenus() {
        let mut menu = MenuModel::new(sample());
        assert!(menu.hover(0, 3));
        assert_eq!(menu.depth(), 1);
        assert!(menu.hover(1, 1));
        assert_eq!(menu.highlighted(1), Some(1));
        assert!(menu.hover(0, 0));
        assert_eq!(menu.depth(), 0);
    }

    #[test]
    fn type_ahead_cycles_and_a_single_match_activates() {
        let mut menu = MenuModel::new(sample());
        assert_eq!(menu.key("s"), MenuOutcome::Changed);
        assert_eq!(menu.depth(), 1);
        menu.key("escape");
        assert_eq!(menu.key("d"), MenuOutcome::Activate("delete".into()));
        assert_eq!(menu.key("z"), MenuOutcome::Ignored);
    }
}
