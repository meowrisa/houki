//! The member pane of the current room.
//!
//! Rows are a virtualised list. The view redraws only when the current room,
//! its server's members or a setting changes; [`model`] says what it lists.

mod model;

#[cfg(test)]
mod tests;

pub use model::{Person, Row, direct_message};

use crate::{
    art,
    composer::logic,
    store::{Store, StoreEvent},
    theme::{self, Colors, theme},
    ui::{
        MenuEvent, MenuItem, MenuView, ScrollSource, Scrollbar, context_menu_layer,
        open_context_menu,
    },
};
use aaacord_directory::Status;
use aaacord_types::Id;
use gpui::{
    AnyElement, App, ClipboardItem, Context, Div, Entity, EventEmitter, FontWeight, Hsla,
    ImageSource, InteractiveElement as _, IntoElement, ListAlignment, ListState, MouseButton,
    MouseDownEvent, ParentElement as _, Pixels, Point, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Subscription, Window, div, img,
    list, prelude::FluentBuilder as _, px,
};

/// A normal row, and a heading between them.
const ROW: f32 = 38.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MembersEvent {
    /// Something the status bar should say.
    Notice(SharedString),
    /// Show this user's profile popout.
    Profile(Id),
}

pub struct Members {
    store: Entity<Store>,
    /// The room listed, to know when the current one changes.
    room: Option<Id>,
    rows: Vec<Row>,
    open: bool,
    list: ListState,
    menu: Option<(Entity<MenuView>, Subscription)>,
    /// What the last action did, shown under the list.
    note: Option<SharedString>,
    _subscription: Subscription,
}

impl EventEmitter<MembersEvent> for Members {}

impl Members {
    pub fn new(store: Entity<Store>, _window: &mut Window, cx: &mut Context<Self>) -> Self {
        let subscription = cx.subscribe(&store, |this, _, event, cx| this.store_changed(event, cx));
        let mut members = Self {
            store,
            room: None,
            rows: Vec::new(),
            open: false,
            list: ListState::new(0, ListAlignment::Top, px(ROW * 4.)),
            menu: None,
            note: None,
            _subscription: subscription,
        };
        members.refresh(cx);
        members
    }

    /// Whether the pane takes any space for the current room.
    pub fn visible(&self) -> bool {
        self.open
    }

    /// Headings and people, in order.
    pub fn rows(&self) -> &[Row] {
        &self.rows
    }

    fn store_changed(&mut self, event: &StoreEvent, cx: &mut Context<Self>) {
        match event {
            StoreEvent::Tabs | StoreEvent::Sidebar => {
                let current = self.store.read(cx).workspace().current_id();
                if current != self.room.as_ref() {
                    self.refresh(cx);
                }
            }
            StoreEvent::Members(group) => {
                let listed = self
                    .store
                    .read(cx)
                    .workspace()
                    .current()
                    .is_some_and(|room| {
                        room.channel.guild_id.as_ref() == Some(group) || room.group_id == *group
                    });
                if listed {
                    self.refresh(cx);
                }
            }
            StoreEvent::Settings => {
                self.refresh(cx);
                // The theme or the row size may have changed too.
                self.list.remeasure();
                cx.notify();
            }
            _ => {}
        }
    }

    /// Lists the current room again and redraws if the rows changed.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let (listed, sub_target, room) = {
            let store = self.store.read(cx);
            let space = store.workspace();
            let current = space.current();
            let room = space.current_id().cloned();
            let target = current.and_then(|r| {
                let guild_id = r.channel.guild_id.clone()?;
                let is_thread = r.channel.thread.is_some();
                (!space.is_demo()).then_some((guild_id, r.channel.id.clone(), is_thread))
            });
            let live_rows = current
                .and_then(|r| r.channel.guild_id.as_deref())
                .filter(|_| !space.is_demo() && store.settings().show_member_list)
                .and_then(|gid| store.live().member_rows.get(gid).cloned());
            let listed = live_rows.or_else(|| model::rows(space, current, store.settings()));
            (listed, target, room)
        };
        let open = listed.is_some();
        let rows = listed.unwrap_or_default();
        let moved = room != self.room;
        if moved && let Some((guild_id, room_id, is_thread)) = sub_target {
            self.store.update(cx, |store, cx| {
                store.live_roster_show(guild_id, room_id, is_thread, 0, 99, cx);
            });
        }
        if !moved && rows == self.rows && open == self.open {
            return;
        }
        let top = self.list.logical_scroll_top();
        self.list.reset(rows.len());
        if !moved {
            self.list.scroll_to(top);
        }
        self.room = room;
        self.rows = rows;
        self.open = open;
        self.menu = None;
        self.note = None;
        cx.notify();
    }

    fn person(&self, id: &Id) -> Option<&Person> {
        self.rows.iter().find_map(|row| match row {
            Row::Member(person) if person.id == *id => Some(person),
            _ => None,
        })
    }

    fn tell(&mut self, text: &'static str, cx: &mut Context<Self>) {
        self.note = Some(text.into());
        cx.emit(MembersEvent::Notice(text.into()));
        cx.notify();
    }

    fn open_menu(
        &mut self,
        id: Id,
        position: Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let space = self.store.read(cx).workspace();
        let writable = space.current().is_some_and(|r| r.channel.access.send);
        let direct = model::direct_message(space, &id);
        let message = direct.is_some() && direct.as_ref() != space.current_id();
        let entries = vec![
            MenuItem::new("profile", "View profile").into(),
            MenuItem::new("mention", "Mention").enabled(writable).into(),
            MenuItem::new("message", "Message").enabled(message).into(),
            MenuItem::new("copy", "Copy user ID").into(),
        ];
        let menu = open_context_menu(entries, position, window, cx);
        let events = cx.subscribe(&menu, move |this, _, event: &MenuEvent, cx| {
            if let MenuEvent::Activate(action) = event {
                this.act(action, &id, cx);
            }
            if !matches!(event, MenuEvent::Sideways(_)) {
                this.menu = None;
                cx.notify();
            }
        });
        self.menu = Some((menu, events));
        self.note = None;
        cx.notify();
    }

    /// One choice of a member's menu.
    fn act(&mut self, action: &str, id: &Id, cx: &mut Context<Self>) {
        match action {
            "profile" => cx.emit(MembersEvent::Profile(id.clone())),
            "copy" => {
                cx.write_to_clipboard(ClipboardItem::new_string(id.to_string()));
                self.tell("Copied user ID.", cx);
            }
            "mention" => self.mention(id, cx),
            "message" => {
                let target = model::direct_message(self.store.read(cx).workspace(), id);
                if let Some(target) = target {
                    self.store.update(cx, |store, cx| {
                        store.edit([StoreEvent::Tabs], cx, |space, layout| {
                            space.open(&target, layout);
                        });
                    });
                }
            }
            _ => {}
        }
    }

    /// Adds a mention to the end of the current room's draft.
    fn mention(&mut self, id: &Id, cx: &mut Context<Self>) {
        let Some(text) = self.person(id).map(model::mention) else {
            return;
        };
        let Some(room) = self.store.read(cx).workspace().current() else {
            return;
        };
        if !room.channel.access.send {
            return;
        }
        let gap = if room.draft.is_empty() || room.draft.ends_with(char::is_whitespace) {
            ""
        } else {
            " "
        };
        let draft = format!("{}{gap}{text} ", room.draft);
        if logic::length(&draft) > logic::MAX_LENGTH {
            self.tell("This message is too long.", cx);
            return;
        }
        let room = room.channel.id.clone();
        self.store.update(cx, |store, cx| {
            store.edit([StoreEvent::Composer(room.clone())], cx, |space, _| {
                if let Some(room) = space.room_mut(&room) {
                    room.draft = draft;
                    room.send_nonce = None;
                }
            });
        });
    }

    fn row(&mut self, at: usize, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let Some(row) = self.rows.get(at).cloned() else {
            return div().into_any_element();
        };
        let settings = self.store.read(cx).settings();
        let (minimal, round) = (settings.minimal_members, settings.round_avatars);
        // Vertical margins for the member row stack.
        let (side, top, bottom) = if minimal { (4., 2., 4.) } else { (8., 6., 8.) };
        let content = match row {
            Row::Heading {
                title,
                count,
                color,
                icon,
            } => heading(at, title, count, color, icon, minimal, cx),
            Row::Member(person) => self.member(at, person, minimal, round, cx),
        };
        div()
            .px(px(side))
            .when(at == 0, |this| this.pt(px(top)))
            .when(at + 1 == self.rows.len(), |this| this.pb(px(bottom)))
            .child(content)
            .into_any_element()
    }

    fn member(
        &mut self,
        at: usize,
        person: Person,
        minimal: bool,
        round: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let offline = !person.status.is_online();
        let color = member_color(person.color, c.ink, &theme);
        let (size, mark, ring, gap) = if minimal {
            (18., 6., 1., 7.)
        } else {
            (32., 10., 2., 8.)
        };
        let pixels = (size * 2.) as u32;
        let found = crate::face::picture(person.face.as_ref(), size, cx).or_else(|| {
            (!crate::media::signed_in(cx))
                .then(|| art::portrait(cx, &person.account, pixels))
                .flatten()
        });
        let picture = match found {
            Some(image) => img(ImageSource::Render(image))
                .size(px(size))
                .rounded(px(if round { size / 2. } else { 0. }))
                .object_fit(gpui::ObjectFit::Cover)
                .into_any_element(),
            None if crate::face::loading(person.face.as_ref(), size, cx) => div()
                .size(px(size))
                .rounded(px(if round { size / 2. } else { 0. }))
                .bg(c.hover)
                .into_any_element(),
            None => div()
                .size(px(size))
                .rounded(px(if round { size / 2. } else { 0. }))
                .flex()
                .items_center()
                .justify_center()
                .bg(theme.name_color(art::index(&person.account)))
                .text_color(c.base)
                .text_size(px(size * 0.45))
                .child(
                    person
                        .name
                        .chars()
                        .next()
                        .map(|c| c.to_uppercase().to_string())
                        .unwrap_or_default(),
                )
                .into_any_element(),
        };
        let avatar = div()
            .relative()
            .flex_none()
            .size(px(size))
            .mr(px(gap))
            .child(picture)
            .child(badge(person.status, mark, ring, round, c));
        let name = div()
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .text_color(color)
            .child(person.name.clone());
        let text = if minimal {
            name.flex_1()
                .text_size(theme.metrics.sidebar_text)
                .into_any_element()
        } else {
            let title = div()
                .flex()
                .items_center()
                .h(px(16.))
                .text_size(px(12.))
                .line_height(px(16.))
                .font_weight(FontWeight::SEMIBOLD)
                .child(name.flex_1())
                .when(person.bot, |this| {
                    this.child(
                        div()
                            .flex_none()
                            .ml(px(5.))
                            .px(px(4.))
                            .py(px(1.))
                            .rounded(px(4.))
                            .bg(c.selection)
                            .text_size(px(9.))
                            .line_height(px(12.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(c.accent)
                            .child("BOT"),
                    )
                });
            div()
                .flex_1()
                .min_w_0()
                .flex()
                .flex_col()
                .justify_center()
                .child(title)
                .when(!person.activity.is_empty(), |this| {
                    this.child(
                        div()
                            .whitespace_nowrap()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(c.faint)
                            .child(person.activity.clone()),
                    )
                })
                .into_any_element()
        };
        let mut spoken = format!("{}, {}", person.name, person.status.label());
        if person.bot {
            spoken.push_str(", bot");
        }
        if !person.activity.is_empty() {
            spoken = format!("{spoken}, {}", person.activity);
        }
        let height = if minimal {
            theme.metrics.sidebar_row
        } else {
            px(ROW)
        };
        let (click, press) = (person.id.clone(), person.id.clone());
        div()
            .id(("member", at))
            .role(Role::Button)
            .aria_label(spoken)
            .flex()
            .items_center()
            .h(height)
            .cursor_pointer()
            .hover(move |style| style.bg(c.hover))
            .when(offline && !theme.matched(), |this| this.opacity(0.55))
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(MembersEvent::Profile(click.clone()));
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    cx.stop_propagation();
                    this.open_menu(press.clone(), event.position, window, cx)
                }),
            )
            .child(avatar)
            .child(text)
            .into_any_element()
    }
}

/// `MemberColor`: a role colour kept readable on the pane, else `fallback`.
fn member_color(color: u32, fallback: Hsla, theme: &theme::Theme) -> Hsla {
    if color == 0 || color > 0xff_ffff {
        return fallback;
    }
    theme.role_color(theme::color(color))
}

/// `AvatarStatusBadge` over the bottom right corner of a picture.
fn badge(status: Status, size: f32, ring: f32, round: bool, c: Colors) -> Div {
    let fill = match status {
        Status::Online => c.good,
        Status::Idle => c.idle,
        Status::DoNotDisturb => c.danger,
        _ => c.faint,
    };
    let radius = if round {
        size / 2.
    } else {
        (size / 4.).clamp(1., 3.)
    };
    let cut = match status {
        Status::Online | Status::Idle => None,
        Status::DoNotDisturb => Some((size * 0.55, (size * 0.14).round().max(2.))),
        _ => Some((size * 0.55, size * 0.55)),
    };
    let mark = div()
        .size(px(size))
        .flex()
        .items_center()
        .justify_center()
        .rounded(px(radius))
        .bg(fill)
        .when_some(cut, |this, (width, height)| {
            this.child(
                div()
                    .w(px(width))
                    .h(px(height))
                    .rounded(px(if round {
                        height / 2.
                    } else {
                        (size / 8.).clamp(1., 2.)
                    }))
                    .bg(c.panel),
            )
        });
    div()
        .absolute()
        .right_0()
        .bottom_0()
        .when(round, |this| {
            this.p(px(ring)).rounded(px(size / 2. + ring)).bg(c.panel)
        })
        .child(mark)
}

fn heading(
    at: usize,
    title: SharedString,
    count: usize,
    color: u32,
    icon: SharedString,
    minimal: bool,
    cx: &App,
) -> AnyElement {
    let theme = theme(cx);
    let c = theme.colors;
    let line = div()
        .id(("member-heading", at))
        .role(Role::Heading)
        .aria_label(format!("{title}, {count}"))
        .flex()
        .items_center()
        .when(minimal, |this| {
            this.h(theme.metrics.sidebar_row + px(6.))
                .px(px(4.))
                .bg(c.bar)
        })
        .when(!minimal, |this| this.pt(px(8.)).pb(px(3.)))
        .text_size(px(11.))
        .line_height(px(15.))
        .when(!icon.is_empty(), |this| {
            this.child(div().flex_none().mr(px(4.)).text_size(px(13.)).child(icon))
        })
        .child(
            div()
                .flex_1()
                .min_w_0()
                .whitespace_nowrap()
                .overflow_hidden()
                .text_ellipsis()
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(member_color(color, c.faint, theme))
                .child(title),
        )
        .child(
            div()
                .flex_none()
                .ml(px(6.))
                .text_color(c.faint)
                .child(model::count_label(count)),
        );
    if minimal {
        div().pt(px(2.)).child(line).into_any_element()
    } else {
        line.into_any_element()
    }
}

impl Render for Members {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.open {
            return div().into_any_element();
        }
        let theme = theme(cx).clone();
        let c = theme.colors;
        let settings = self.store.read(cx).settings();
        let widest = if settings.minimal_members { 190. } else { 220. };
        let sidebar = if settings.show_sidebar { 165. } else { 0. };
        // `FitSidebar`: the chat keeps at least 310 px.
        let width = (window.viewport_size().width.as_f32() - sidebar - 310.).clamp(154., widest);
        let scroll = self.list.clone();
        div()
            .id("members")
            .role(Role::List)
            .aria_label("Channel members")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(width))
            .h_full()
            .bg(theme.surface(c.panel))
            .border_l_1()
            .border_color(c.line)
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .child(list(self.list.clone(), cx.processor(Self::row)).size_full())
                    .child(Scrollbar::new("members-scroll", ScrollSource::List(scroll))),
            )
            .children(self.note.clone().map(|note| {
                div()
                    .flex_none()
                    .px(px(8.))
                    .py(px(3.))
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .child(note)
            }))
            .children(
                self.menu
                    .as_ref()
                    .map(|(menu, _)| context_menu_layer(menu, cx)),
            )
            .into_any_element()
    }
}
