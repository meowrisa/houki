//! Small pieces the call views share: the level meter, status marks and avatars.

use super::model::Person;
use crate::{
    art,
    icons::{Vector, glyph, symbol, vector},
    store::Store,
    theme::theme,
    ui::{Avatar, Presence},
};
use aaacord_directory::presence::Status;
use gpui::{
    AnyElement, App, Div, ElementId, Entity, Hsla, InteractiveElement as _, IntoElement,
    ParentElement as _, Pixels, Role, SharedString, Stateful, StatefulInteractiveElement as _,
    Styled as _, div, px, relative,
};

/// A level bar. `fill` is 0..=100.
pub(crate) fn meter(
    id: impl Into<ElementId>,
    name: impl Into<SharedString>,
    level: u32,
    height: f32,
    fill: Hsla,
    cx: &App,
) -> Stateful<Div> {
    let c = theme(cx).colors;
    let value = level.min(100) as f32;
    div()
        .id(id)
        .role(Role::ProgressIndicator)
        .aria_label(name.into())
        .aria_numeric_value(value.into())
        .aria_min_numeric_value(0.)
        .aria_max_numeric_value(100.)
        .flex_none()
        .w_full()
        .h(px(height))
        .bg(c.hover)
        .rounded(px(1.))
        .child(
            div()
                .h_full()
                .w(relative(value / 100.))
                .rounded(px(1.))
                .bg(fill),
        )
}

fn mark(id: impl Into<ElementId>, name: &'static str, content: AnyElement) -> impl IntoElement {
    div()
        .id(id)
        .role(Role::Image)
        .aria_label(name)
        .flex_none()
        .ml(px(2.))
        .child(content)
}

/// Deafened or muted, live and speaking, in the order the C# client shows them.
/// `live` is off where a Watch button already says it.
pub(crate) fn status_marks(person: &Person, live: bool, cx: &App) -> Div {
    let c = theme(cx).colors;
    let mut row = div().flex().flex_none().items_center();
    if person.deafened {
        row = row.child(mark(
            "deafened",
            "Deafened",
            vector(Vector::HeadphonesOff, px(13.), px(13.), c.faint).into_any_element(),
        ));
    } else if person.muted {
        row = row.child(mark(
            "muted",
            "Muted",
            vector(Vector::MicrophoneOff, px(13.), px(13.), c.faint).into_any_element(),
        ));
    }
    if person.streaming && live {
        row = row.child(mark(
            "live",
            "Live in Discord",
            div()
                .text_color(c.accent)
                .child(symbol(glyph::SCREEN, px(13.), cx))
                .into_any_element(),
        ));
    }
    if person.speaking {
        row = row.child(mark(
            "speaking",
            "Speaking",
            div()
                .size(px(7.))
                .rounded(px(4.))
                .border_1()
                .border_color(c.good)
                .into_any_element(),
        ));
    }
    row
}

fn presence_of(store: &Store, user: &str, me: bool) -> Option<Presence> {
    let status = if me {
        None
    } else {
        store.live().presences.get(user).map(|p| p.status)
    };
    Some(match status? {
        Status::Online => Presence::Online,
        Status::Idle => Presence::Idle,
        Status::DoNotDisturb => Presence::DoNotDisturb,
        _ => return None,
    })
}

/// A participant's picture: the demo's pixel art, otherwise an initial on the name color.
pub(crate) fn avatar(
    store: &Entity<Store>,
    person: &Person,
    size: Pixels,
    backdrop: Hsla,
    scale: f32,
    presence: bool,
    cx: &mut App,
) -> Avatar {
    let demo = store.read(cx).workspace().is_demo();
    let round = theme(cx).metrics.round_avatars;
    let picture = demo
        .then(|| art::portrait(cx, &person.name, (size.as_f32() * scale).round() as u32))
        .flatten()
        .or_else(|| crate::face::picture(person.face.as_ref(), size.as_f32(), cx));
    let tint = theme(cx).name_color(art::index(&person.name));
    let presence = presence
        .then(|| presence_of(store.read(cx), &person.id, person.me))
        .flatten();
    Avatar::new(person.name.clone(), size)
        .image(picture)
        .tint(tint)
        .round(round)
        .presence(presence)
        .backdrop(backdrop)
}

/// A line of faint text explaining why something is disabled.
pub(crate) fn reason(text: &'static str, cx: &App) -> Stateful<Div> {
    div()
        .id("call-unavailable")
        .role(Role::Status)
        .aria_label(text)
        .text_size(px(12.))
        .text_color(theme(cx).colors.faint)
        .child(text)
}

/// Marks an element so tests can find and click it. Does nothing in a release build.
pub(crate) fn probe(id: impl Into<SharedString>, child: impl IntoElement) -> gpui::Div {
    let id: SharedString = id.into();
    div()
        .flex()
        .flex_none()
        .debug_selector(move || id.to_string())
        .child(child)
}
