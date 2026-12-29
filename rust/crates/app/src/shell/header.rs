//! The room header: breadcrumb, topic and actions.

use super::commands::Cmd;
use crate::{
    calls::{CallCenter, CallCenterEvent, start_call_button},
    icons::glyph,
    store::{Store, StoreEvent},
    theme::theme,
    ui::Button,
};
use aaacord_state::{Room, shortcuts::Action};
#[cfg(test)]
use aaacord_types::Post;
use aaacord_types::RoomKind;
use chrono::{DateTime, Local};
use gpui::{
    Context, Entity, EventEmitter, IntoElement, ParentElement as _, Render, SharedString,
    Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};

pub enum HeaderEvent {
    Do(Cmd),
}

/// A click handler that asks the shell for `command`.
fn emit(
    command: Cmd,
    cx: &mut Context<Header>,
) -> impl Fn(&gpui::ClickEvent, &mut Window, &mut gpui::App) + 'static + use<> {
    let header = cx.entity().downgrade();
    move |_, _, cx| {
        let _ = header.update(cx, |_, cx| cx.emit(HeaderEvent::Do(command.clone())));
    }
}

pub struct Header {
    store: Entity<Store>,
    center: Option<Entity<CallCenter>>,
    pins_open: bool,
    room: Option<aaacord_types::Id>,
    _events: Subscription,
    _voice_events: Option<Subscription>,
}

impl EventEmitter<HeaderEvent> for Header {}

/// The loaded, still existing pinned messages of a room, newest first.
#[cfg(test)]
pub fn pinned(room: &Room) -> impl Iterator<Item = &Post> {
    room.messages
        .iter()
        .rev()
        .map(|post| &**post)
        .filter(|post| post.pinned && !post.deleted)
}

/// One line of a message, for previews.
#[cfg(test)]
pub fn preview(post: &Post) -> String {
    let line = post.text.lines().find(|line| !line.trim().is_empty());
    let text = match line {
        Some(line) => line.trim(),
        None if !post.attachments.is_empty() || post.landscape => "Attachment",
        None if !post.stickers.is_empty() => "Sticker",
        None => "Message",
    };
    let mut chars = text.chars();
    let mut out: String = chars.by_ref().take(160).collect();
    if chars.next().is_some() {
        out.push('…');
    }
    out
}

pub(super) fn when(at: DateTime<Local>, now: DateTime<Local>, clock24: bool) -> String {
    let time = if clock24 { "%H:%M" } else { "%-I:%M %p" };
    if at.date_naive() == now.date_naive() {
        at.format(time).to_string()
    } else {
        at.format(&format!("%-d %b, {time}")).to_string()
    }
}

/// The line under the caption: where this room is and what it is about.
pub fn breadcrumb(room: Option<&Room>) -> String {
    let Some(room) = room else {
        return "Workspace".into();
    };
    let group = &*room.group_name;
    let topic = &*room.channel.topic;
    match (group.is_empty(), topic.is_empty()) {
        (true, true) => room.label().to_string(),
        (true, false) => topic.replace('\n', " "),
        (false, true) => group.to_string(),
        (false, false) => format!("{group}    /    {}", topic.replace('\n', " ")),
    }
}

/// Whether this room has a member list to show.
pub fn has_members(room: &Room) -> bool {
    !room.is_page() && (room.channel.guild_id.is_some() || room.channel.kind == RoomKind::GroupDm)
}

/// Whether this room supports Discord threads (guild text, announcement, forum, or thread).
pub fn has_threads(room: &Room) -> bool {
    matches!(
        room.channel.kind,
        RoomKind::Text
            | RoomKind::Announcement
            | RoomKind::Forum
            | RoomKind::MediaForum
            | RoomKind::Thread
    )
}

impl Header {
    pub fn new(store: Entity<Store>, cx: &mut Context<Self>) -> Self {
        let events = cx.subscribe(&store, |this, store, event, cx| match event {
            StoreEvent::Tabs => {
                let room = store.read(cx).workspace().current_id().cloned();
                if room != this.room {
                    this.room = room;
                }
                cx.notify();
            }
            StoreEvent::Sidebar | StoreEvent::Settings => cx.notify(),
            StoreEvent::Messages { room, .. } if this.room.as_ref() == Some(room) => cx.notify(),
            _ => {}
        });
        let room = store.read(cx).workspace().current_id().cloned();
        Self {
            store,
            center: None,
            pins_open: false,
            room,
            _events: events,
            _voice_events: None,
        }
    }

    pub fn set_center(&mut self, center: Entity<CallCenter>, cx: &mut Context<Self>) {
        let sub = cx.subscribe(&center, |_, _, event, cx| {
            if matches!(event, CallCenterEvent::Changed) {
                cx.notify();
            }
        });
        self.center = Some(center);
        self._voice_events = Some(sub);
        cx.notify();
    }

    pub fn set_pins_open(&mut self, open: bool, cx: &mut Context<Self>) {
        if self.pins_open != open {
            self.pins_open = open;
            cx.notify();
        }
    }
}

impl Render for Header {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let store = self.store.read(cx);
        let settings = store.settings();
        let room = store.workspace().current();
        let text: SharedString = breadcrumb(room).into();
        let real = room.is_some_and(|room| !room.is_page());
        let starred =
            room.is_some_and(|room| real && store.layout().stars.contains(&room.channel.id));
        let members = room.is_some_and(has_members);
        let threads = room.is_some_and(has_threads);
        let shown = settings.show_member_list;
        let room_id = room.map(|room| room.channel.id.clone());
        let call_button = room_id.as_deref().and_then(|id| {
            let center = self.center.as_ref()?;
            start_call_button(&self.store, center, id, cx).map(|btn| btn.height(px(28.)))
        });

        let action = |id: &'static str, code: &'static str, name: &'static str| {
            Button::glyph(id, code, name).height(px(28.))
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .h(px(HEIGHT))
            .bg(theme(cx).surface(c.bar))
            .border_b_1()
            .border_color(c.line)
            .child(
                action("toggle-sidebar", glyph::MENU, "Toggle sidebar")
                    .on_click(emit(Cmd::Run(Action::ToggleSidebar), cx)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .ml(px(5.))
                    .pt(px(1.))
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(text),
            )
            .child({
                let code = if starred {
                    glyph::FAVORITE_FILLED
                } else {
                    glyph::FAVORITE
                };
                let button = action("favorite", code, "Toggle favorite")
                    .disabled(room_id.is_none() || !real);
                let button = if starred {
                    button.color(c.accent)
                } else {
                    button
                };
                match room_id {
                    Some(id) => button.on_click(emit(Cmd::ToggleStar(id), cx)),
                    None => button,
                }
            })
            .child(
                action("older", glyph::UP, "Load older messages")
                    .disabled(!real)
                    .on_click(emit(Cmd::LoadOlder, cx)),
            )
            .child(
                action("refresh", glyph::REFRESH, "Refresh messages")
                    .disabled(!real)
                    .on_click(emit(Cmd::Run(Action::Refresh), cx)),
            )
            .child({
                let button = action("pins", glyph::PIN, "Pinned messages")
                    .disabled(!real)
                    .toggled(self.pins_open)
                    .on_click(emit(Cmd::Pins, cx));
                if self.pins_open {
                    button.color(c.accent)
                } else {
                    button
                }
            })
            .when(threads, |this| {
                this.child(
                    action("threads", glyph::CHAT, "Threads")
                        .on_click(emit(Cmd::ToggleThreads, cx)),
                )
            })
            .when(members, |this| {
                let button = action("members", glyph::MEMBERS, "Toggle members")
                    .toggled(shown)
                    .on_click(emit(Cmd::Run(Action::ToggleMembers), cx));
                this.child(if shown {
                    button.color(c.accent)
                } else {
                    button
                })
            })
            .when_some(call_button, |this, btn| this.child(btn))
            .child(
                action("search", glyph::SEARCH, "Find in messages")
                    .on_click(emit(Cmd::Run(Action::Find), cx)),
            )
    }
}

/// The header's fixed height (bar only; pinned messages open in a pop-out window).
pub const HEIGHT: f32 = 31.;

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    fn post(id: &str, text: &str, pinned: bool) -> Post {
        let mut post = Post::new(id, "1", "Mika", text, chrono::Utc::now());
        post.pinned = pinned;
        post
    }

    #[test]
    fn only_live_pins_are_listed_newest_first() {
        let mut room = Room::new(aaacord_types::Channel::new("p", "page", RoomKind::Text));
        let mut gone = post("2", "gone", true);
        gone.deleted = true;
        room.messages = [
            post("1", "old", true),
            gone,
            post("3", "plain", false),
            post("4", "new", true),
        ]
        .map(std::sync::Arc::new)
        .into();
        let ids: Vec<&str> = pinned(&room).map(|post| &*post.id).collect();
        assert_eq!(ids, ["4", "1"]);
    }

    #[test]
    fn previews_take_the_first_line_and_stay_short() {
        assert_eq!(preview(&post("1", "\n  first \nsecond", true)), "first");
        assert_eq!(preview(&post("1", "", true)), "Message");
        let long = "é".repeat(200);
        assert_eq!(preview(&post("1", &long, true)).chars().count(), 161);
    }

    #[test]
    fn older_pins_carry_their_date() {
        let now = Local.with_ymd_and_hms(2026, 12, 28, 18, 0, 0).unwrap();
        let today = Local.with_ymd_and_hms(2026, 12, 28, 9, 5, 0).unwrap();
        let before = Local.with_ymd_and_hms(2026, 12, 2, 21, 30, 0).unwrap();
        assert_eq!(when(today, now, false), "9:05 AM");
        assert_eq!(when(before, now, true), "2 Dec, 21:30");
    }

    #[test]
    fn header_is_bar_height_only() {
        assert_eq!(HEIGHT, 31.);
    }

    #[test]
    fn has_threads_matches_discord_channel_kinds() {
        let kinds = [
            (RoomKind::Text, true),
            (RoomKind::Announcement, true),
            (RoomKind::Forum, true),
            (RoomKind::MediaForum, true),
            (RoomKind::Thread, true),
            (RoomKind::Dm, false),
            (RoomKind::GroupDm, false),
            (RoomKind::Voice, false),
            (RoomKind::Stage, false),
            (RoomKind::Page, false),
        ];
        for (kind, expected) in kinds {
            let room = Room::new(aaacord_types::Channel::new("id", "name", kind));
            assert_eq!(has_threads(&room), expected, "RoomKind::{kind:?}");
        }
    }
}
