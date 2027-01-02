//! The server and channel tree with its filter box and the account strip;
//! the rows themselves come from `aaacord_state`.

use super::commands::Cmd;
use crate::{
    art,
    calls::{
        CallCenter, CallCenterEvent, ConnectedStrip, actions as call_actions, model as call_model,
    },
    face,
    icons::{Vector, audio, glyph, symbol, vector},
    store::{Store, StoreEvent},
    theme::{Theme, color, theme},
    ui::{Avatar, Button, Presence, ScrollSource, Scrollbar, badge},
};
use aaacord_state::{
    palette::ServerGroupPalette,
    shortcuts::Action,
    sidebar::{self, Mark, Row, RowKind, SidebarInput},
};
use aaacord_types::{FRIENDS_ID, Id, NOTIFICATIONS_ID};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable as _,
    FontWeight, ImageSource, InteractiveElement as _, IntoElement, ListAlignment, ListState,
    MouseButton, ParentElement as _, Pixels, Point, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Window, div, img,
    list, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Escape, Input, InputEvent, InputState};
use std::collections::HashSet;
use std::rc::Rc;

pub enum SidebarEvent {
    Do(Cmd),
    Menu {
        row: Box<Row>,
        rows: Rc<Vec<Row>>,
        position: Point<Pixels>,
    },
    /// A row was dragged onto another.
    Drop {
        source: Box<Row>,
        target: Box<Row>,
        after: bool,
    },
    /// The filter box gave the keyboard back.
    Leave,
    /// Clicked the bottom-left identity strip to open self profile popover.
    OpenSelfProfile,
}

/// The value carried by a row drag.
#[derive(Clone)]
struct DragRow(Box<Row>);

struct Ghost(SharedString);

impl Render for Ghost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        div()
            .ml(px(12.))
            .px(px(10.))
            .py(px(3.))
            .bg(c.bar)
            .border_1()
            .border_color(c.accent)
            .rounded(px(4.))
            .font_family(theme.fonts.sidebar.clone())
            .text_size(theme.metrics.sidebar_text)
            .text_color(c.ink)
            .child(self.0.clone())
    }
}

pub struct Sidebar {
    store: Entity<Store>,
    filter: Entity<InputState>,
    rows: Rc<Vec<Row>>,
    list: ListState,
    /// The row under a drag and whether the drop goes after it.
    drop_at: Option<(usize, bool)>,
    scale: f32,
    center: Option<Entity<CallCenter>>,
    strip: Option<Entity<ConnectedStrip>>,
    _voice_events: Vec<Subscription>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<SidebarEvent> for Sidebar {}

impl Sidebar {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let hint = filter_hint(store.read(cx));
        let filter = cx.new(|cx| InputState::new(window, cx).placeholder(hint));
        let typed = cx.subscribe_in(&filter, window, |this, _, event, _, cx| match event {
            InputEvent::Change => this.rebuild(cx),
            InputEvent::PressEnter { .. } => this.open_first(cx),
            _ => {}
        });
        let changed = cx.subscribe_in(
            &store,
            window,
            |this, store, event, window, cx| match event {
                StoreEvent::Sidebar | StoreEvent::Tabs | StoreEvent::Social => this.rebuild(cx),
                StoreEvent::Settings => {
                    let hint = filter_hint(store.read(cx));
                    this.filter.update(cx, |filter, cx| {
                        filter.set_placeholder(hint, window, cx);
                    });
                    this.rebuild(cx);
                    this.list.remeasure();
                }
                _ => {}
            },
        );
        let mut this = Self {
            store,
            filter,
            rows: Rc::default(),
            list: ListState::new(0, ListAlignment::Top, px(120.)).measure_all(),
            drop_at: None,
            scale: window.scale_factor(),
            center: None,
            strip: None,
            _voice_events: Vec::new(),
            _subscriptions: vec![typed, changed],
        };
        this.rebuild(cx);
        this
    }

    pub fn set_voice(
        &mut self,
        center: Entity<CallCenter>,
        strip: Entity<ConnectedStrip>,
        cx: &mut Context<Self>,
    ) {
        let sub = cx.subscribe(&center, |this, _, event, cx| {
            if matches!(event, CallCenterEvent::Changed) {
                this.rebuild(cx);
            }
        });
        self.center = Some(center);
        self.strip = Some(strip);
        self._voice_events = vec![sub];
        self.rebuild(cx);
    }

    #[cfg(test)]
    pub(super) fn rows(&self) -> &[Row] {
        &self.rows
    }

    #[cfg(test)]
    pub fn filter_text(&self, cx: &App) -> SharedString {
        self.filter.read(cx).value()
    }

    /// Focuses the filter box with its text selected, for Ctrl+K.
    pub fn focus_filter(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.filter.update(cx, |filter, cx| {
            filter.focus(window, cx);
            filter.select_all(window, cx);
        });
    }

    pub fn filter_focused(&self, window: &Window, cx: &App) -> bool {
        self.filter.focus_handle(cx).is_focused(window)
    }

    pub fn set_filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_string();
        self.filter
            .update(cx, |filter, cx| filter.set_value(text, window, cx));
        self.rebuild(cx);
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        let query = self.filter.read(cx).value();
        let snapshot = self.center.as_ref().map(|c| c.read(cx).snapshot().clone());
        let speakers: HashSet<Id> = snapshot
            .as_ref()
            .and_then(|s| s.call.as_ref())
            .into_iter()
            .flat_map(|call| {
                call.participants
                    .iter()
                    .filter(|p| p.speaking && !p.muted && !p.deafened)
                    .map(|p| p.id.clone())
            })
            .collect();
        let call_state = snapshot
            .as_ref()
            .and_then(|s| s.call.as_ref())
            .and_then(|call| {
                let channel = call.target.channel()?;
                if !call_model::joined(call.phase) {
                    return None;
                }
                Some(sidebar::CallState {
                    room: channel,
                    muted: call.muted || call.server_muted,
                    deafened: call.deafened || call.server_deafened,
                    speaking: call.speaking && !call.muted && !call.deafened,
                    speakers: &speakers,
                })
            });
        let store = self.store.read(cx);
        let mut input = SidebarInput::new(store.workspace(), store.settings());
        input.query = &query;
        input.live = !store.workspace().is_demo();
        input.call = call_state;
        let pings = store.pings();
        input.pings = Some(&pings);
        let mut rows = sidebar::rows(&input);
        let notif_count = store.notification_count() as u32;
        let pending_friends = store
            .live()
            .friends
            .iter()
            .filter(|f| f.kind == aaacord_types::RelationshipKind::Incoming)
            .count() as u32;
        for row in &mut rows {
            match row.kind {
                RowKind::Notifications if notif_count > 0 => row.count = notif_count,
                RowKind::Friends if pending_friends > 0 => row.count = pending_friends,
                _ => {}
            }
        }
        // Splice only what differs, so the scroll position holds still.
        let same = |a: &Row, b: &Row| a.same_entry(b);
        let head = self
            .rows
            .iter()
            .zip(&rows)
            .take_while(|(a, b)| same(a, b))
            .count();
        let tail = self.rows[head..]
            .iter()
            .rev()
            .zip(rows[head..].iter().rev())
            .take_while(|(a, b)| same(a, b))
            .count();
        if head < self.rows.len() || head < rows.len() {
            self.list
                .splice(head..self.rows.len() - tail, rows.len() - tail - head);
        }
        self.rows = Rc::new(rows);
        self.drop_at = None;
        cx.notify();
    }

    /// Enter in the filter box opens the first match.
    fn open_first(&mut self, cx: &mut Context<Self>) {
        let first = self.rows.iter().find(|row| {
            matches!(
                row.kind,
                RowKind::Channel { .. } | RowKind::Friends | RowKind::Notifications
            )
        });
        if let Some(command) = first.and_then(activation) {
            cx.emit(SidebarEvent::Do(command));
            cx.emit(SidebarEvent::Leave);
        }
    }

    fn row(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(index).cloned() else {
            return div().into_any_element();
        };
        let theme = theme(cx).clone();
        let c = theme.colors;
        let metrics = theme.metrics;
        let height = row_height(&row, &theme);
        let header = matches!(
            row.kind,
            RowKind::Section { .. } | RowKind::ServerGroup { .. }
        );
        let participant = matches!(row.kind, RowKind::Participant { .. });
        let favorite = matches!(row.kind, RowKind::Section { favorite: true, .. });
        // A favorite server header is accented: name and a faint wash of the accent.
        let tint = if theme.translucent() {
            theme.vivid_accent().opacity(0.1)
        } else {
            theme.accent_tint(c.bar)
        };
        let category = row.kind == RowKind::Category;
        let small = px((f32::from(metrics.sidebar_text) - 1.).max(10.));
        let faint_label = category || participant || row.muted || row.locked;
        let speaking = matches!(row.kind, RowKind::Participant { speaking: true, .. });
        let indent = if participant {
            26.
        } else if row.mark == Mark::Thread {
            19.
        } else {
            5.
        };
        let dragging = cx.has_active_drag();
        let drop = self.drop_at.filter(|(at, _)| dragging && *at == index);
        let highlight = row.active || drop.is_some();

        let chevron = row.expanded.map(|open| {
            let icon = if open {
                Vector::ChevronDown
            } else {
                Vector::ChevronRight
            };
            vector(icon, px(12.), px(12.), c.faint)
        });
        let icon = self.icon(&row, &theme, window, cx);
        let label: SharedString = row.label.to_string().into();

        let mut status: Vec<AnyElement> = Vec::new();
        if let RowKind::Participant {
            muted,
            deafened,
            streaming,
            speaking,
            ..
        } = row.kind
        {
            if deafened {
                status.push(
                    vector(Vector::HeadphonesOff, px(13.), px(13.), c.faint).into_any_element(),
                );
            } else if muted {
                status.push(
                    vector(Vector::MicrophoneOff, px(13.), px(13.), c.faint).into_any_element(),
                );
            }
            if streaming {
                status.push(
                    div()
                        .text_color(c.accent)
                        .child(symbol(glyph::SCREEN, px(13.), cx))
                        .into_any_element(),
                );
            }
            if speaking {
                status.push(
                    div()
                        .size(px(7.))
                        .rounded(px(4.))
                        .border_1()
                        .border_color(c.good)
                        .into_any_element(),
                );
            }
        }
        if row.locked {
            status.push(
                div()
                    .text_color(c.faint)
                    .child(symbol(glyph::LOCK, px(11.), cx))
                    .into_any_element(),
            );
        }

        let mut element = div()
            .id(SharedString::from(format!(
                "row-{}-{}",
                row.group_id.as_deref().unwrap_or(""),
                row.id
            )))
            .role(Role::TreeItem)
            .aria_label(spoken(&row))
            .aria_selected(row.active)
            .relative()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(height)
            .pl(px(indent))
            .pr(px(if participant { 5. } else { 8. }))
            .border_l_2()
            .border_color(if highlight {
                c.accent
            } else {
                gpui::transparent_black()
            })
            .font_family(theme.fonts.sidebar.clone())
            .text_size(if participant || category {
                small
            } else {
                metrics.sidebar_text
            })
            .line_height(metrics.line_height(metrics.sidebar_text))
            .text_color(c.ink)
            .when(header, |this| {
                this.bg(theme.backing(c.bar))
                    .font_weight(FontWeight::SEMIBOLD)
            })
            .when(favorite, |this| {
                let this = this.bg(tint);
                if row.muted {
                    this
                } else {
                    this.text_color(theme.vivid_accent())
                }
            })
            .when(highlight, |this| this.bg(c.selection))
            .when(!highlight, |this| {
                this.hover(move |style| style.bg(c.hover))
            })
            .when(row.locked, |this| {
                this.tooltip(crate::ui::tooltip("Channel is locked"))
            })
            .when(dragging && self.drop_at.is_some(), |this| {
                this.cursor_move()
            })
            .when(!category, |this| this.cursor_pointer())
            .focusable()
            .tab_index(0)
            .focus_visible(move |style| style.bg(c.hover))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .w(px(15.))
                    .children(chevron),
            )
            .when(!category, |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .w(px(25.))
                        .children(icon),
                )
            })
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .pb(px(1.))
                    // Categories have no icon column: their label starts where icons do.
                    .when(category, |this| {
                        this.ml(px(6.)).font_weight(FontWeight::SEMIBOLD)
                    })
                    .when(row.unread, |this| this.font_weight(FontWeight::BOLD))
                    .when(faint_label, |this| this.text_color(c.faint))
                    .when(speaking, |this| this.text_color(c.good))
                    .child(label),
            )
            .when_some(row.group_color, |this, group| {
                this.child(
                    div()
                        .flex_none()
                        .ml(px(4.))
                        .size(px(6.))
                        .rounded(px(3.))
                        .bg(color(group)),
                )
            })
            .when(!status.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(2.))
                        .ml(px(3.))
                        .children(status),
                )
            })
            .when(row.count > 0, |this| {
                this.child(badge(row.count, cx).ml(px(4.)))
            })
            .when_some(drop, |this, (_, after)| {
                this.child(
                    div()
                        .absolute()
                        .left_0()
                        .right_0()
                        .h(px(3.))
                        .bg(c.accent)
                        .map_drop(after),
                )
            });

        let click = activation(&row);
        let key_click = click.clone();
        element = element
            .on_click(cx.listener(move |_, _, _, cx| {
                if let Some(command) = &click {
                    cx.emit(SidebarEvent::Do(command.clone()));
                }
            }))
            .on_key_down(cx.listener(move |_, event, _, cx| {
                if crate::ui::is_activation_key(event)
                    && let Some(command) = &key_click
                {
                    cx.stop_propagation();
                    cx.emit(SidebarEvent::Do(command.clone()));
                }
            }));
        let menu_row = row.clone();
        element = element.on_mouse_down(
            MouseButton::Right,
            cx.listener(move |this, event: &gpui::MouseDownEvent, window, cx| {
                window.prevent_default();
                cx.stop_propagation();
                cx.emit(SidebarEvent::Menu {
                    row: Box::new(menu_row.clone()),
                    rows: this.rows.clone(),
                    position: event.position,
                });
            }),
        );
        let name: SharedString = row.label.to_string().into();
        element = element
            .on_drag(DragRow(Box::new(row.clone())), move |_, _, _, cx| {
                cx.new(|_| Ghost(name.clone()))
            })
            .on_drag_move(
                cx.listener(move |this, event: &gpui::DragMoveEvent<DragRow>, _, cx| {
                    let position = event.event.position;
                    if !event.bounds.contains(&position) {
                        if this.drop_at.is_some_and(|(at, _)| at == index) {
                            this.drop_at = None;
                            cx.notify();
                        }
                        return;
                    }
                    let source = event.drag(cx).0.clone();
                    let after = position.y > event.bounds.center().y;
                    let store = this.store.read(cx);
                    let next = this
                        .rows
                        .get(index)
                        .filter(|target| {
                            sidebar::can_reorder(
                                store.settings(),
                                store.workspace(),
                                &source,
                                target,
                            )
                        })
                        .map(|_| (index, after));
                    if next != this.drop_at {
                        this.drop_at = next;
                        cx.notify();
                    }
                }),
            )
            .on_drop(cx.listener(move |this, dragged: &DragRow, _, cx| {
                if let Some((at, after)) = this.drop_at.take()
                    && let Some(target) = this.rows.get(at)
                {
                    cx.emit(SidebarEvent::Drop {
                        source: dragged.0.clone(),
                        target: Box::new(target.clone()),
                        after,
                    });
                }
                cx.notify();
            }));
        if header {
            div().pt(px(1.)).child(element).into_any_element()
        } else {
            element.into_any_element()
        }
    }

    /// The picture of whoever a direct message or call row stands for.
    fn face(&self, row: &Row, cx: &App) -> Option<SharedString> {
        let store = self.store.read(cx);
        match &row.kind {
            RowKind::Participant { avatar, .. } => {
                face::account(&row.id, avatar).or_else(|| store.face(None, &row.id))
            }
            RowKind::Channel { kind } if kind.is_dm() => {
                match &store.workspace().room(&row.id)?.channel.recipients[..] {
                    [person] => face::account(&person.id, &person.avatar),
                    _ => None,
                }
            }
            _ => None,
        }
    }

    fn icon(&self, row: &Row, theme: &Theme, window: &Window, cx: &mut App) -> Option<AnyElement> {
        let c = theme.colors;
        let line = |icon| vector(icon, px(14.), px(14.), c.faint).into_any_element();
        let picture = |use_portrait: bool, cx: &mut App| {
            let pixels = (16. * window.scale_factor()).round() as u32;
            let face = self.face(row, cx);
            let image = use_portrait
                .then(|| art::portrait(cx, &row.label, pixels))
                .flatten()
                .or_else(|| face::picture(face.as_ref(), 16., cx));
            let loading = image.is_none() && face::loading(face.as_ref(), 16., cx);
            Avatar::new(SharedString::from(row.label.to_string()), px(16.))
                .image(image)
                .loading(loading)
                .tint(theme.name_color(art::index(&row.label)))
                .round(theme.metrics.round_avatars)
                .into_any_element()
        };
        Some(match row.mark {
            Mark::Friends => line(Vector::Friends),
            Mark::Inbox => line(Vector::Inbox),
            // The "Favorites" section and each favorite server.
            Mark::Star => symbol(glyph::FAVORITE_FILLED, px(14.), cx)
                .text_color(theme.vivid_accent())
                .into_any_element(),
            Mark::Dm => line(Vector::Dm),
            Mark::Server => {
                let face = match &row.kind {
                    RowKind::Section { icon_hash, .. } => face::server(&row.id, icon_hash),
                    _ => None,
                };
                let round = px(if theme.metrics.round_avatars { 8. } else { 3. });
                match face::picture(face.as_ref(), 16., cx) {
                    Some(image) => img(ImageSource::Render(image))
                        .size(px(16.))
                        .flex_none()
                        .rounded(round)
                        .object_fit(gpui::ObjectFit::Cover)
                        .into_any_element(),
                    None if face::loading(face.as_ref(), 16., cx) => div()
                        .size(px(16.))
                        .flex_none()
                        .rounded(round)
                        .bg(c.hover)
                        .into_any_element(),
                    None => line(Vector::Server),
                }
            }
            Mark::Hash => line(Vector::Hash),
            Mark::Voice => line(Vector::Voice),
            Mark::User => line(Vector::User),
            Mark::Thread => line(Vector::ChevronRight),
            Mark::Portrait => picture(true, cx),
            Mark::Avatar => picture(false, cx),
            Mark::None => return None,
            Mark::GroupBadge => {
                let RowKind::ServerGroup { letter, color: rgb } = &row.kind else {
                    return None;
                };
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .size(px(16.))
                    .rounded(px(4.))
                    .bg(color(*rgb))
                    .text_size(px(10.))
                    .font_weight(FontWeight::BOLD)
                    .text_color(color(ServerGroupPalette::contrast_color(&format!(
                        "#{rgb:06X}"
                    ))))
                    .child(SharedString::from(letter.to_string()))
                    .into_any_element()
            }
        })
    }

    fn footer(&self, window: &Window, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let theme = theme(cx);
        let c = theme.colors;
        let round = theme.metrics.round_avatars;
        let store = self.store.read(cx);
        let user: SharedString = store.workspace().user.to_string().into();
        let pixels = (23. * window.scale_factor()).round() as u32;
        let (own, server_muted, server_deafened) = match &self.center {
            Some(center) => {
                let center = center.read(cx);
                let call = center.snapshot().call.as_ref();
                (
                    call_actions::self_audio(store, center),
                    call.is_some_and(|c| c.server_muted),
                    call.is_some_and(|c| c.server_deafened),
                )
            }
            None => (
                call_actions::SelfAudio {
                    muted: store.settings().join_muted || store.settings().join_deafened,
                    deafened: store.settings().join_deafened,
                    can_toggle_mic: true,
                    can_toggle_deafen: true,
                    in_call: false,
                },
                false,
                false,
            ),
        };
        let mute_name = if server_muted {
            "Muted by the server"
        } else {
            own.mute_name()
        };
        let deafen_name = if server_deafened {
            "Deafened by the server"
        } else {
            own.deafen_name()
        };
        let presence = match store.settings().presence {
            aaacord_types::UserStatus::Online => Presence::Online,
            aaacord_types::UserStatus::Idle => Presence::Idle,
            aaacord_types::UserStatus::DoNotDisturb => Presence::DoNotDisturb,
            aaacord_types::UserStatus::Invisible => Presence::Offline,
        };
        let demo = store.workspace().is_demo();
        let own_face = store.face(None, store.workspace().id());
        let portrait = demo
            .then(|| art::portrait(cx, "demo", pixels))
            .flatten()
            .or_else(|| face::picture(own_face.as_ref(), 23., cx));
        let own_loading = portrait.is_none() && face::loading(own_face.as_ref(), 23., cx);
        let mute_button = Button::icon(
            "mute",
            audio(Vector::Microphone, own.muted, px(17.), cx),
            mute_name,
        )
        .toggled(own.muted)
        .disabled(!own.can_toggle_mic)
        .on_click(cx.listener(|this, _, _, cx| match &this.center {
            Some(center) => call_actions::self_mute(&this.store, center, cx),
            None => {
                this.store.update(cx, |store, cx| {
                    store.configure(cx, |s| {
                        s.join_muted = !s.join_muted;
                        if !s.join_muted {
                            s.join_deafened = false;
                        }
                    });
                });
            }
        }));
        let deafen_button = Button::icon(
            "deafen",
            audio(Vector::Headphones, own.deafened, px(17.), cx),
            deafen_name,
        )
        .toggled(own.deafened)
        .disabled(!own.can_toggle_deafen)
        .on_click(cx.listener(|this, _, _, cx| match &this.center {
            Some(center) => call_actions::self_deafen(&this.store, center, cx),
            None => {
                this.store.update(cx, |store, cx| {
                    store.configure(cx, |s| {
                        s.join_deafened = !s.join_deafened;
                        if s.join_deafened {
                            s.join_muted = true;
                        }
                    });
                });
            }
        }));
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(39.))
            .pl(px(9.))
            .pr(px(4.))
            .border_t_1()
            .border_color(c.line)
            .child(
                div()
                    .id("self-identity")
                    .role(Role::Button)
                    .aria_label("Open my profile and status")
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .cursor_pointer()
                    .rounded(px(3.))
                    .px(px(2.))
                    .py(px(2.))
                    .hover(move |style| style.bg(c.hover))
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(SidebarEvent::OpenSelfProfile)))
                    .child(
                        Avatar::new(user.clone(), px(23.))
                            .image(portrait)
                            .loading(own_loading)
                            .round(round)
                            .presence(Some(presence))
                            .backdrop(c.panel),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .ml(px(7.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(user),
                    ),
            )
            .child(mute_button)
            .child(deafen_button)
            .child(
                Button::glyph("settings", glyph::SETTINGS, "Preferences").on_click(cx.listener(
                    |_, _, _, cx| cx.emit(SidebarEvent::Do(Cmd::Run(Action::Preferences))),
                )),
            )
    }
}

/// What a click on a row does.
pub(super) fn activation(row: &Row) -> Option<Cmd> {
    Some(match row.kind {
        RowKind::Friends => Cmd::Open(Id::from(FRIENDS_ID)),
        RowKind::Notifications => Cmd::Open(Id::from(NOTIFICATIONS_ID)),
        RowKind::Channel { kind } if kind.is_voice() => Cmd::JoinVoice(row.id.clone()),
        RowKind::Channel { .. } => Cmd::Open(row.id.clone()),
        RowKind::Participant { ref room, .. } => Cmd::Open(room.clone()),
        RowKind::Section { .. } | RowKind::ServerGroup { .. } | RowKind::Category => {
            Cmd::ToggleFold(row.id.clone())
        }
    })
}

pub(super) fn row_height(row: &Row, theme: &Theme) -> Pixels {
    let base = theme.metrics.sidebar_row;
    match row.kind {
        RowKind::Section { .. } | RowKind::ServerGroup { .. } => base + px(6.),
        RowKind::Participant { .. } => base - px(2.),
        _ => base,
    }
}

/// The accessible name, which also says what the picture and marks show.
fn spoken(row: &Row) -> SharedString {
    let mut name = row.label.to_string();
    let server = matches!(&row.kind, RowKind::Channel { kind } if !kind.is_dm()) || row.is_server();
    match row.count {
        0 if row.unread => name.push_str(", unread"),
        0 => {}
        1 if server => name.push_str(", 1 mention"),
        count if server => name.push_str(&format!(", {count} mentions")),
        count => name.push_str(&format!(", {count} unread")),
    }
    if row.muted {
        name.push_str(", notifications muted");
    }
    if row.locked {
        name.push_str(", locked");
    }
    if let RowKind::Participant {
        muted,
        deafened,
        streaming,
        speaking,
        ..
    } = row.kind
    {
        if deafened {
            name.push_str(", deafened");
        } else if muted {
            name.push_str(", microphone muted");
        }
        if streaming {
            name.push_str(", live");
        }
        if speaking {
            name.push_str(", speaking");
        }
    }
    name.into()
}

fn filter_hint(store: &Store) -> SharedString {
    let chord = Action::Switch.chord(store.settings());
    if chord.is_empty() {
        "Find a channel".into()
    } else {
        format!("Find a channel     {chord}").into()
    }
}

trait MapDrop: Sized {
    /// Places the drop line above or below its row.
    fn map_drop(self, after: bool) -> Self;
}

impl MapDrop for gpui::Div {
    fn map_drop(self, after: bool) -> Self {
        if after { self.bottom_0() } else { self.top_0() }
    }
}

impl gpui::Focusable for Sidebar {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.filter.focus_handle(cx)
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        let family = theme.fonts.ui.clone();
        let surface = theme.surface(c.panel);
        if window.scale_factor() != self.scale {
            self.scale = window.scale_factor();
            self.list.remeasure();
        }
        let filter = div()
            .id("filter")
            .flex_none()
            .px(px(5.))
            .py(px(5.))
            .border_b_1()
            .border_color(c.line)
            // The box keeps Escape for itself unless caught on the way down.
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                cx.stop_propagation();
                if this.filter.read(cx).value().is_empty() {
                    cx.emit(SidebarEvent::Leave);
                } else {
                    this.set_filter("", window, cx);
                }
            }))
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(26.))
                    .bg(c.base)
                    .font_family(family)
                    .child(symbol(glyph::SEARCH, px(12.), cx).ml(px(9.)).mr(px(5.)))
                    .child(
                        Input::new(&self.filter)
                            .appearance(false)
                            .aria_label("Find a channel")
                            .flex_1()
                            .min_w_0()
                            .h(px(24.))
                            .px(px(0.))
                            .py(px(0.))
                            .text_size(px(12.))
                            .text_color(c.ink),
                    ),
            );
        let entity = cx.entity().downgrade();
        let rows = list(self.list.clone(), move |index, window, cx| {
            entity
                .update(cx, |this, cx| this.row(index, window, cx))
                .unwrap_or_else(|_| div().into_any_element())
        })
        .size_full();
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(surface)
            .child(filter)
            .child(
                div()
                    .id("sidebar-tree")
                    .role(Role::Tree)
                    .aria_label("Servers and channels")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(rows)
                    .child(Scrollbar::new(
                        "sidebar-scroll",
                        ScrollSource::List(self.list.clone()),
                    )),
            )
            .children(self.strip.clone())
            .child(self.footer(window, cx))
    }
}
