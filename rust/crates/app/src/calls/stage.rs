//! The voice stage above a voice channel or DM call: header, join lobby and participant
//! tiles.

use super::{
    CallCenter, CallCenterEvent, actions,
    model::{self, Person, StageFit},
    widgets::{self, probe},
};
use crate::{
    art,
    icons::{glyph, symbol},
    store::{Store, StoreEvent},
    theme::{color, theme},
    ui::Button,
};
use aaacord_session::calls::contract::{CallCmd, Phase};
use aaacord_state::Room;
use aaacord_types::Id;
use gpui::{
    AnyElement, App, Context, Entity, EventEmitter, FontWeight, Hsla, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Rgba, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, canvas, div, px, relative,
};

/// Things the stage cannot do itself.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StageEvent {
    /// A tile was activated during a call.
    OpenMixer,
    /// A stream was chosen; the host shows the viewer.
    Watching(Id),
}

pub struct VoiceStage {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    /// A fixed room, or `None` to follow the room in front.
    room: Option<Id>,
    /// Watch `owner` once the quiet join of `channel` is connected (`joinAndWatch`).
    pending: Option<Pending>,
    width: Option<f32>,
    _events: Vec<Subscription>,
}

struct Pending {
    channel: Id,
    owner: Id,
    /// The call has appeared, so its disappearance ends the wait.
    seen: bool,
}

impl EventEmitter<StageEvent> for VoiceStage {}

impl VoiceStage {
    /// Place it between the chat header and the message list. It renders nothing unless
    /// the room is a voice channel, or a DM with a call.
    pub fn new(store: Entity<Store>, center: Entity<CallCenter>, cx: &mut Context<Self>) -> Self {
        let events = vec![
            cx.subscribe(&store, |_, _, event, cx| {
                if matches!(
                    event,
                    StoreEvent::Tabs
                        | StoreEvent::Sidebar
                        | StoreEvent::Settings
                        | StoreEvent::Accounts
                        | StoreEvent::LiveStatus
                ) {
                    cx.notify();
                }
            }),
            cx.subscribe(&center, |this, _, event, cx| match event {
                CallCenterEvent::Changed => {
                    this.advance_watch(cx);
                    cx.notify();
                }
                CallCenterEvent::Failed(_) => this.pending = None,
                _ => {}
            }),
        ];
        Self {
            store,
            center,
            room: None,
            pending: None,
            width: None,
            _events: events,
        }
    }

    /// Shows one channel whatever is in front, for a split view.
    pub fn pinned_to(mut self, room: Id) -> Self {
        self.room = Some(room);
        self
    }

    fn room_id(&self, cx: &App) -> Option<Id> {
        self.room
            .clone()
            .or_else(|| self.store.read(cx).workspace().current_id().cloned())
    }

    /// Whether this view draws anything for its room.
    pub fn visible(&self, cx: &App) -> bool {
        let Some(id) = self.room_id(cx) else {
            return false;
        };
        let store = self.store.read(cx);
        let Some(room) = store.workspace().room(&id) else {
            return false;
        };
        let joined = model::call_in(self.center.read(cx).snapshot(), &id).is_some();
        room.channel.kind.is_voice() || room.channel.kind.is_dm() && (joined || room.has_call)
    }

    pub fn join(&mut self, cx: &mut Context<Self>) {
        if let Some(room) = self.room_id(cx) {
            self.pending = None;
            actions::join(&self.store, &self.center, &room, cx);
        }
    }

    /// Watch a participant's stream; outside a call, join muted first.
    pub fn watch(&mut self, owner: Id, cx: &mut Context<Self>) {
        let Some(channel) = self.room_id(cx) else {
            return;
        };
        let center = self.center.read(cx);
        if !center.available() || &owner == center.self_id() {
            return;
        }
        match &center.snapshot().call {
            Some(call) => {
                let here = call.target.channel() == Some(&channel);
                if !here {
                    return;
                }
                if !model::joined(call.phase) {
                    self.pending = Some(Pending {
                        channel,
                        owner,
                        seen: true,
                    });
                    return;
                }
                let live = call
                    .participants
                    .iter()
                    .any(|p| p.id == owner && p.streaming);
                if live
                    && self.center.update(cx, |c, _| {
                        c.send(CallCmd::Watch {
                            owner: owner.clone(),
                        })
                    })
                {
                    cx.emit(StageEvent::Watching(owner));
                }
            }
            None => {
                let live = model::lobby_people(self.store.read(cx), &channel)
                    .iter()
                    .any(|p| p.id == owner && p.streaming);
                if live && actions::join_quietly(&self.store, &self.center, &channel, cx) {
                    self.pending = Some(Pending {
                        channel,
                        owner,
                        seen: false,
                    });
                }
            }
        }
    }

    /// Sends the watch the user already asked for, once the call can carry it.
    fn advance_watch(&mut self, cx: &mut Context<Self>) {
        let Some(pending) = &mut self.pending else {
            return;
        };
        let snapshot = self.center.read(cx).snapshot().clone();
        let Some(call) = &snapshot.call else {
            if pending.seen {
                self.pending = None;
            }
            return;
        };
        if call.target.channel() != Some(&pending.channel) {
            self.pending = None;
            return;
        }
        pending.seen = true;
        if !matches!(call.phase, Phase::Ready | Phase::WaitingForPeers) {
            return;
        }
        let Some(person) = call.participants.iter().find(|p| p.id == pending.owner) else {
            return;
        };
        let owner = person.id.clone();
        let live = person.streaming;
        self.pending = None;
        if live
            && self.center.update(cx, |c, _| {
                c.send(CallCmd::Watch {
                    owner: owner.clone(),
                })
            })
        {
            cx.emit(StageEvent::Watching(owner));
        }
    }

    /// "Show tiles" or "Show list", remembered as the voice tiles setting.
    pub fn toggle_tiles(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.configure(cx, |s| s.voice_tiles ^= true)
        });
    }

    pub fn open_mixer(&mut self, cx: &mut Context<Self>) {
        cx.emit(StageEvent::OpenMixer);
    }

    fn tile_key(&mut self, event: &KeyDownEvent, joined: bool, cx: &mut Context<Self>) {
        if joined && crate::ui::is_activation_key(event) {
            cx.stop_propagation();
            self.open_mixer(cx);
        }
    }

    fn watch_button(
        &self,
        person: &Person,
        joined: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let label = if joined { "Watch" } else { "Join & watch" };
        let name: SharedString = if joined {
            format!("Watch {}’s stream", person.name).into()
        } else {
            "Join with your microphone off".into()
        };
        let owner = person.id.clone();
        let id = SharedString::from(format!("watch-{}", person.id));
        probe(
            id.clone(),
            Button::new(id, label)
                .danger()
                .text_size(px(11.))
                .height(px(22.))
                .padding_x(px(7.))
                .tooltip(name)
                .on_click(cx.listener(move |this, _, _, cx| {
                    cx.stop_propagation();
                    this.watch(owner.clone(), cx);
                })),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn tile(
        &self,
        person: &Person,
        joined: bool,
        playable: bool,
        fit: StageFit,
        width: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let surface = blend(c.bar, theme.name_color(art::index(&person.name)));
        let store = self.store.clone();
        let picture = widgets::avatar(&store, person, px(44.), surface, scale, true, cx);
        let marks = widgets::status_marks(person, !playable, cx);
        let watch = playable.then(|| self.watch_button(person, joined, cx));
        let id = SharedString::from(format!("tile-{}", person.id));
        let mut tile = div()
            .id(id.clone())
            .role(if joined { Role::Button } else { Role::ListItem })
            .aria_label(person.describe())
            .relative()
            .size_full()
            .rounded(px(5.))
            .border_2()
            .border_color(if person.speaking {
                c.good
            } else {
                Hsla::transparent_black()
            })
            .bg(surface)
            .child(
                div()
                    .absolute()
                    .top(px(1.))
                    .bottom(px(13.))
                    .left_0()
                    .right_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(picture),
            )
            .child(
                div()
                    .absolute()
                    .left(px(6.))
                    .right(px(6.))
                    .bottom(px(3.))
                    .flex()
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(person.name.to_string())),
                    )
                    .child(marks),
            )
            .children(watch.map(|watch| div().absolute().top(px(5.)).right(px(5.)).child(watch)));
        if joined {
            let tip = format!("{}   ·   Click to open the mixer", person.name);
            tile = tile
                .focusable()
                .tab_index(0)
                .focus_visible(move |s| s.border_color(c.accent))
                .cursor_pointer()
                .tooltip(crate::ui::tooltip(tip))
                .on_key_down(
                    cx.listener(move |this, event, _, cx| this.tile_key(event, joined, cx)),
                )
                .on_click(cx.listener(|this, _, _, cx| this.open_mixer(cx)));
        }
        let selector = id.clone();
        div()
            .flex_none()
            .w(relative(1. / fit.columns as f32))
            .max_w(px(width.min(420.)))
            .h(px(fit.tile_height))
            .p(px(3.))
            .debug_selector(move || selector.to_string())
            .child(tile)
            .into_any_element()
    }

    fn row(
        &self,
        person: &Person,
        joined: bool,
        playable: bool,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme(cx).colors;
        let store = self.store.clone();
        let picture = widgets::avatar(&store, person, px(20.), c.base, scale, false, cx);
        let marks = widgets::status_marks(person, !playable, cx);
        let watch = playable.then(|| self.watch_button(person, joined, cx));
        div()
            .id(SharedString::from(format!("row-{}", person.id)))
            .role(Role::ListItem)
            .aria_label(person.describe())
            .flex()
            .flex_none()
            .items_center()
            .gap(px(6.))
            .h(px(26.))
            .px(px(10.))
            .child(picture)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .text_color(if person.speaking { c.good } else { c.ink })
                    .child(SharedString::from(person.name.to_string())),
            )
            .child(marks)
            .children(watch)
            .into_any_element()
    }

    fn lobby(
        &self,
        room: &Room,
        people: &[Person],
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let store = self.store.read(cx);
        let center = self.center.read(cx);
        let blocked = actions::join_blocked(store, center, room);
        let locked = !room.channel.access.join;
        let dm = room.channel.kind.is_dm();
        let text: SharedString = match blocked {
            Some(reason) => reason.into(),
            None if people.is_empty() => "No one here yet".into(),
            None => people
                .iter()
                .map(|p| {
                    if p.streaming {
                        format!("{}  LIVE", p.name)
                    } else {
                        p.name.to_string()
                    }
                })
                .collect::<Vec<_>>()
                .join("  ·  ")
                .into(),
        };
        let label = if locked {
            "Locked"
        } else if dm {
            "Join call"
        } else {
            "Join"
        };
        div()
            .id("voice-lobby")
            .role(Role::Group)
            .aria_label("Voice channel")
            .flex()
            .flex_none()
            .items_center()
            .w_full()
            .px(px(8.))
            .py(px(3.))
            .gap(px(8.))
            .bg(c.bar)
            .children(locked.then(|| {
                div()
                    .flex_none()
                    .text_color(c.faint)
                    .child(symbol(glyph::LOCK, px(12.), cx))
            }))
            .child(
                div()
                    .id("lobby-text")
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(px(12.))
                    .tooltip(crate::ui::tooltip(text.clone()))
                    .child(text),
            )
            .child(probe(
                "stage-join",
                Button::new("stage-join", label)
                    .flat()
                    .color(c.accent)
                    .disabled(!actions::can_join(center, room))
                    .tooltip(blocked.unwrap_or(if dm { "Join call" } else { "Join voice" }))
                    .on_click(cx.listener(|this, _, _, cx| this.join(cx))),
            ))
    }
}

/// `(a * 7 + b) / 8`, the tile's faint wash of the person's name color.
pub(crate) fn blend(base: Hsla, tint: Hsla) -> Hsla {
    let (a, b): (Rgba, Rgba) = (base.into(), tint.into());
    let mix = |a: f32, b: f32| (a * 7. + b) / 8.;
    let byte = |v: f32| (v * 255.).round() as u32;
    color(byte(mix(a.r, b.r)) << 16 | byte(mix(a.g, b.g)) << 8 | byte(mix(a.b, b.b)))
}

impl Render for VoiceStage {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let nothing = div().into_any_element();
        if !self.visible(cx) {
            return nothing;
        }
        let Some(id) = self.room_id(cx) else {
            return nothing;
        };
        let store = self.store.read(cx);
        let center = self.center.read(cx);
        let Some(room) = store.workspace().room(&id) else {
            return nothing;
        };
        let room = room.clone();
        let call = model::call_in(center.snapshot(), &id).cloned();
        let joined = call.is_some();
        let people = match &call {
            Some(call) if model::joined(call.phase) => model::call_people(store, center, call),
            _ => model::lobby_people(store, &id),
        };
        let may_watch = center.available()
            && room.channel.access.join
            && center
                .snapshot()
                .call
                .as_ref()
                .is_none_or(|current| joined && model::joined(current.phase));
        let in_call = call.as_ref().is_some_and(|c| model::joined(c.phase));
        let live = people.iter().filter(|p| p.streaming).count();
        let tiles = store.settings().voice_tiles;
        let phase = call
            .as_ref()
            .filter(|c| !matches!(c.phase, Phase::Ready))
            .map(|c| model::state_text(c, &store.settings().audio));
        let mut count = format!("{} in voice", people.len());
        if live > 0 {
            count.push_str(&format!("   ·   {live} live"));
        }
        if let Some(phase) = phase {
            count = format!("{phase}   ·   {count}");
        }
        let header = (!people.is_empty()).then(|| {
            let toggle = if tiles { "Show list" } else { "Show tiles" };
            div()
                .flex()
                .flex_none()
                .items_center()
                .h(px(25.))
                .child(
                    div()
                        .id("stage-count")
                        .role(Role::Status)
                        .aria_label(SharedString::from(count.clone()))
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .pl(px(10.))
                        .text_size(px(12.))
                        .text_color(c.faint)
                        .child(SharedString::from(count.clone())),
                )
                .child(probe(
                    "stage-toggle",
                    Button::new("stage-toggle", toggle)
                        .flat()
                        .height(px(25.))
                        .padding_x(px(9.))
                        .text_size(px(12.))
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_tiles(cx))),
                ))
        });

        let lobby = (!joined && !(room.channel.kind.is_dm() && room.ringing))
            .then(|| self.lobby(&room, &people, cx));

        let width = self
            .width
            .unwrap_or_else(|| f32::from(window.viewport_size().width));
        let height = f32::from(window.viewport_size().height);
        let scale = window.scale_factor();
        let playable = |p: &Person| p.streaming && !p.me && may_watch && (in_call || !joined);
        let body = (!people.is_empty()).then(|| {
            if tiles {
                let fit = model::stage_fit(people.len(), width, height);
                let cell = (width - 10.) / fit.columns as f32;
                let rows: Vec<AnyElement> = people
                    .chunks(fit.columns)
                    .map(|row| {
                        let cells: Vec<AnyElement> = row
                            .iter()
                            .map(|p| self.tile(p, in_call, playable(p), fit, cell, scale, cx))
                            .collect();
                        div()
                            .flex()
                            .flex_none()
                            .justify_center()
                            .w_full()
                            .children(cells)
                            .into_any_element()
                    })
                    .collect();
                div()
                    .id("stage-tiles")
                    .role(Role::List)
                    .aria_label("Participants")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .h(px(fit.height))
                    .px(px(5.))
                    .pb(px(5.))
                    .overflow_y_scroll()
                    .children(rows)
            } else {
                let rows: Vec<AnyElement> = people
                    .iter()
                    .map(|p| self.row(p, in_call, playable(p), scale, cx))
                    .collect();
                div()
                    .id("stage-list")
                    .role(Role::List)
                    .aria_label("Participants")
                    .flex()
                    .flex_col()
                    .flex_none()
                    .w_full()
                    .max_h(px((height * 0.3).clamp(78., 260.)))
                    .overflow_y_scroll()
                    .children(rows)
            }
        });

        // The column the host gives us decides how many tiles fit across.
        let entity = cx.entity();
        let known = self.width;
        let measure = canvas(
            move |bounds, _, cx| {
                let width = f32::from(bounds.size.width);
                if known.is_none_or(|k| (k - width).abs() > 0.5) {
                    cx.defer(move |cx| {
                        entity.update(cx, |this, cx| {
                            this.width = Some(width);
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        )
        .h_0()
        .w_full();

        div()
            .id("voice-stage")
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .bg(c.base)
            .text_color(c.ink)
            .child(measure)
            .children(lobby)
            .children(header)
            .children(body)
            .into_any_element()
    }
}

/// The header button that starts a private call, for a DM with no call yet. `None` where
/// there is nothing to start.
pub fn start_call_button(
    store: &Entity<Store>,
    center: &Entity<CallCenter>,
    room: &str,
    cx: &App,
) -> Option<Button> {
    let target = store.read(cx).workspace().room(room)?;
    if !target.channel.kind.is_dm() || target.has_call || target.channel.id.is_empty() {
        return None;
    }
    let state = center.read(cx);
    if model::call_in(state.snapshot(), room).is_some() {
        return None;
    }
    let blocked = actions::join_blocked(store.read(cx), state, target);
    let (store, center, id) = (store.clone(), center.clone(), target.channel.id.clone());
    let accent = theme(cx).colors.accent;
    Some(
        Button::glyph("start-call", crate::icons::glyph::CALL, "Start voice call")
            .color(accent)
            .tooltip(blocked.unwrap_or("Start voice call"))
            .disabled(!actions::can_join(state, target))
            .on_click(move |_, _, cx| {
                actions::join(&store, &center, &id, cx);
            }),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_are_an_eighth_of_the_name_color() {
        let tint = blend(color(0x000000), color(0x808080));
        assert_eq!(tint, color(0x101010));
    }
}
