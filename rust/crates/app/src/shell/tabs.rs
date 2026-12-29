//! The tab strip: select, close, reorder by dragging and cycle with the wheel.

use super::commands::Cmd;
use crate::{
    icons::glyph,
    store::{Store, StoreEvent},
    theme::theme,
    ui::{Button, tab, tooltip},
};
use aaacord_state::shortcuts::Action;
use aaacord_types::Id;
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    MouseButton, ParentElement as _, Pixels, Point, Render, Role, ScrollDelta, ScrollEvent,
    ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    div, prelude::FluentBuilder as _, px,
};

pub enum TabsEvent {
    Do(Cmd),
    Menu { id: Id, position: Point<Pixels> },
}

#[derive(Clone)]
pub(super) struct DragTab(pub(super) Id);

struct Ghost(SharedString);

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        div()
            .px(px(10.))
            .py(px(6.))
            .bg(c.bar)
            .border_1()
            .border_color(c.accent)
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(self.0.clone())
    }
}

pub struct Tabs {
    store: Entity<Store>,
    scroll: ScrollHandle,
    /// Wheel travel not yet worth a whole step.
    wheel: f32,
    _events: Subscription,
}

impl EventEmitter<TabsEvent> for Tabs {}

impl Tabs {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&store, |this, store, event, cx| match event {
            StoreEvent::Tabs | StoreEvent::Settings => {
                this.reveal_current(store.read(cx));
                cx.notify();
            }
            // Unread counts and names.
            StoreEvent::Sidebar => cx.notify(),
            _ => {}
        });
        let this = Self {
            store,
            scroll: ScrollHandle::new(),
            wheel: 0.,
            _events: events,
        };
        this.reveal_current(this.store.read(cx));
        this
    }

    fn reveal_current(&self, store: &Store) {
        let space = store.workspace();
        if let Some(at) = space
            .current_id()
            .and_then(|current| space.tabs().iter().position(|tab| tab == current))
        {
            self.scroll.scroll_to_item(at);
        }
    }

    fn wheel(&mut self, event: &ScrollEvent, cx: &mut Context<Self>) {
        if !self.store.read(cx).settings().cycle_with_wheel {
            return;
        }
        cx.stop_propagation();
        let travel = match event.delta {
            ScrollDelta::Lines(lines) => lines.y + lines.x,
            ScrollDelta::Pixels(pixels) => f32::from(pixels.y + pixels.x) / 40.,
        };
        self.wheel += travel;
        if self.wheel.abs() >= 1. {
            let action = if self.wheel > 0. {
                Action::PrevTab
            } else {
                Action::NextTab
            };
            self.wheel = 0.;
            cx.emit(TabsEvent::Do(Cmd::Run(action)));
        }
    }
}

impl Render for Tabs {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let store = self.store.read(cx);
        let settings = store.settings();
        let space = store.workspace();
        let (close, middle, strong, cycles) = (
            settings.close_buttons,
            settings.middle_click_close,
            settings.strong_selection,
            settings.cycle_with_wheel,
        );
        let tabs: Vec<_> = space
            .tabs()
            .iter()
            .filter_map(|id| space.tab(id))
            .map(|room| {
                let id = room.channel.id.clone();
                let group = room.group_name.to_string();
                let label: SharedString = room.label().to_string().into();
                let spoken: SharedString = if group.is_empty() {
                    label.clone()
                } else {
                    format!("{group}   /   {label}").into()
                };
                (
                    id,
                    label,
                    spoken,
                    room.unread,
                    space.current_id() == Some(&room.channel.id),
                )
            })
            .collect();
        let tabs = tabs
            .into_iter()
            .enumerate()
            .map(|(at, (id, label, spoken, unread, selected))| {
                let (select, shut) = (id.clone(), id.clone());
                let weak = cx.entity().downgrade();
                let closer = weak.clone();
                let element = tab(
                    SharedString::from(format!("tab-{id}")),
                    label.clone(),
                    selected,
                )
                .unread(unread)
                .closable(close)
                .middle_close(middle)
                .strong(strong)
                .on_select(move |_, cx| {
                    let _ = weak.update(cx, |_, cx| {
                        cx.emit(TabsEvent::Do(Cmd::Open(select.clone())));
                    });
                })
                .on_close(move |_, cx| {
                    let _ = closer.update(cx, |_, cx| {
                        cx.emit(TabsEvent::Do(Cmd::Close(shut.clone())));
                    });
                });
                let menu_id = id.clone();
                let dragged = id.clone();
                let onto = at;
                div()
                    .id(SharedString::from(format!("tab-slot-{id}")))
                    .flex()
                    .flex_none()
                    .h_full()
                    .tooltip(tooltip(spoken))
                    .on_mouse_down(
                        MouseButton::Right,
                        cx.listener(move |_, event: &gpui::MouseDownEvent, window, cx| {
                            window.prevent_default();
                            cx.emit(TabsEvent::Menu {
                                id: menu_id.clone(),
                                position: event.position,
                            });
                        }),
                    )
                    .on_drag(DragTab(dragged), move |_, _, _, cx| {
                        cx.new(|_| Ghost(label.clone()))
                    })
                    .drag_over::<DragTab>(move |style, _, _, _| style.bg(c.selection))
                    .on_drop(cx.listener(move |this, dragged: &DragTab, _, cx| {
                        let from = this
                            .store
                            .read(cx)
                            .workspace()
                            .tabs()
                            .iter()
                            .position(|tab| *tab == dragged.0);
                        if let Some(from) = from.filter(|from| *from != onto) {
                            let step = onto as isize - from as isize;
                            cx.emit(TabsEvent::Do(Cmd::ShiftTab(dragged.0.clone(), step)));
                        }
                    }))
                    .child(element)
            })
            .collect::<Vec<_>>();
        div()
            .id("tab-bar")
            .role(Role::TabList)
            .aria_label("Open conversations")
            .flex()
            .size_full()
            .bg(theme(cx).surface(c.base))
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| this.wheel(event, cx)))
            .child(
                div()
                    .id("tab-strip")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .track_scroll(&self.scroll)
                    .map(|strip| {
                        if cycles {
                            // The wheel switches tabs instead of scrolling.
                            strip.overflow_hidden()
                        } else {
                            strip.overflow_x_scroll()
                        }
                    })
                    .children(tabs),
            )
            .child(
                Button::glyph("new-tab", glyph::ADD, "Open channel")
                    .height(px(33.))
                    .on_click(
                        cx.listener(|_, _, _, cx| cx.emit(TabsEvent::Do(Cmd::Run(Action::Switch)))),
                    ),
            )
    }
}
