//! The connected strip: the bottom-left voice widget and, as
//! [`ConnectedStrip::bar`], the one-row bar above the chat (`VoiceBar`).

use super::{
    CallCenter, CallCenterEvent, actions, lease,
    model::{self, Person},
    widgets::{self, probe},
};
use crate::{
    icons::{Vector, audio, glyph},
    store::{Store, StoreEvent},
    theme::theme,
    ui::Button,
};
use aaacord_session::calls::contract::CallState;
use aaacord_types::Id;
use gpui::{
    AnyElement, Context, Entity, EventEmitter, FontWeight, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use std::time::Duration;

/// Things the strip cannot do itself; the host places them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StripEvent {
    /// The title was clicked: show the voice channel or DM.
    OpenRoom(Id),
    OpenMixer,
    /// The user asked to Go Live: show the capture picker.
    Share,
    OpenSettings,
}

pub struct ConnectedStrip {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    bar: bool,
    people: bool,
    metering: bool,
    _events: Vec<Subscription>,
}

impl EventEmitter<StripEvent> for ConnectedStrip {}

impl ConnectedStrip {
    /// The bottom-left widget. Place it above the account row of the sidebar; it takes no
    /// height while there is no call.
    pub fn new(store: Entity<Store>, center: Entity<CallCenter>, cx: &mut Context<Self>) -> Self {
        let events = vec![
            cx.subscribe(&store, |_, _, event, cx| {
                if matches!(
                    event,
                    StoreEvent::Sidebar | StoreEvent::Settings | StoreEvent::Tabs
                ) {
                    cx.notify();
                }
            }),
            cx.subscribe(&center, |this, _, event, cx| match event {
                CallCenterEvent::Changed => cx.notify(),
                CallCenterEvent::Levels if this.metering => cx.notify(),
                _ => {}
            }),
        ];
        Self {
            store,
            center,
            bar: false,
            people: true,
            metering: false,
            _events: events,
        }
    }

    /// The compact row the C# client shows above the chat during a call.
    pub fn bar(store: Entity<Store>, center: Entity<CallCenter>, cx: &mut Context<Self>) -> Self {
        let mut this = Self::new(store, center, cx);
        this.bar = true;
        this
    }

    /// Leaves out the participant rows, where the sidebar already lists them.
    pub fn participants(mut self, show: bool) -> Self {
        self.people = show;
        self
    }

    /// Opens the channel of the current call.
    pub fn open_room(&mut self, cx: &mut Context<Self>) {
        if let Some(channel) = self
            .center
            .read(cx)
            .snapshot()
            .call
            .as_ref()
            .and_then(|c| c.target.channel())
        {
            cx.emit(StripEvent::OpenRoom(channel.clone()));
        }
    }

    fn controls(&self, call: &CallState, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let c = theme(cx).colors;
        let store = self.store.read(cx);
        let center = self.center.read(cx);
        let own = actions::self_audio(store, center);
        let sharing = center.snapshot().sharing.is_some();
        let can_stream = model::joined(call.phase)
            && call
                .target
                .channel()
                .and_then(|id| store.workspace().room(id))
                .is_some_and(|room| room.channel.kind.is_dm() || room.channel.access.stream);
        let mute_name = if call.server_muted {
            "Muted by the server"
        } else {
            own.mute_name()
        };
        let deafen_name = if call.server_deafened {
            "Deafened by the server"
        } else {
            own.deafen_name()
        };
        let mic = audio(Vector::Microphone, own.muted, px(17.), cx).into_any_element();
        let phones = audio(Vector::Headphones, own.deafened, px(17.), cx).into_any_element();
        let weak = cx.entity().downgrade();
        let mut row = vec![
            probe(
                "strip-mute",
                Button::icon("strip-mute", mic, mute_name)
                    .toggled(own.muted)
                    .disabled(!own.can_toggle_mic)
                    .on_click(cx.listener(|this, _, _, cx| {
                        actions::toggle_mute(&this.center, cx);
                    })),
            )
            .into_any_element(),
            probe(
                "strip-deafen",
                Button::icon("strip-deafen", phones, deafen_name)
                    .toggled(own.deafened)
                    .disabled(!own.can_toggle_deafen)
                    .on_click(cx.listener(|this, _, _, cx| {
                        actions::toggle_deafen(&this.center, cx);
                    })),
            )
            .into_any_element(),
        ];
        let share = if sharing {
            probe(
                "strip-share",
                Button::glyph("strip-share", glyph::SCREEN, "Stop sharing")
                    .color(c.danger)
                    .on_click(cx.listener(|this, _, _, cx| {
                        actions::stop_sharing(&this.center, cx);
                    })),
            )
        } else {
            let weak = weak.clone();
            probe(
                "strip-share",
                Button::glyph("strip-share", glyph::SCREEN, "Go Live")
                    .color(c.accent)
                    .tooltip("Share a window or screen")
                    .disabled(!can_stream || !center_available(&self.center, cx))
                    .on_click(move |_, _, cx| {
                        let _ = weak.update(cx, |_, cx| cx.emit(StripEvent::Share));
                    }),
            )
        };
        row.push(share.into_any_element());
        row.push(
            probe(
                "strip-mixer",
                Button::glyph("strip-mixer", "\u{e9e9}", "Voice mixer")
                    .on_click(cx.listener(|_, _, _, cx| cx.emit(StripEvent::OpenMixer))),
            )
            .into_any_element(),
        );
        row.push(
            probe(
                "strip-settings",
                Button::glyph(
                    "strip-settings",
                    glyph::SETTINGS,
                    "Voice and video settings",
                )
                .on_click(cx.listener(|_, _, _, cx| cx.emit(StripEvent::OpenSettings))),
            )
            .into_any_element(),
        );
        row
    }

    fn leave_button(call: &CallState, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let label = if call.ringing_out || !model::joined(call.phase) {
            "Cancel"
        } else {
            "Leave"
        };
        probe(
            "strip-leave",
            Button::new("strip-leave", label)
                .flat()
                .color(c.danger)
                .text_size(px(12.))
                .on_click(cx.listener(|this, _, _, cx| {
                    actions::leave(&this.center, cx);
                })),
        )
    }

    fn person_row(&self, person: &Person, scale: f32, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let store = self.store.clone();
        let picture = widgets::avatar(&store, person, px(22.), c.bar, scale, false, cx);
        let marks = widgets::status_marks(person, true, cx);
        div()
            .id(SharedString::from(format!("strip-person-{}", person.id)))
            .role(Role::ListItem)
            .aria_label(person.describe())
            .flex()
            .flex_none()
            .items_center()
            .mt(px(2.))
            .gap(px(6.))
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
            .into_any_element()
    }
}

fn center_available(center: &Entity<CallCenter>, cx: &gpui::App) -> bool {
    center.read(cx).available()
}

impl Render for ConnectedStrip {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let center = self.center.read(cx);
        let Some(call) = center.snapshot().call.clone() else {
            self.metering = false;
            return div().into_any_element();
        };
        let available = center.available();
        let store = self.store.read(cx);
        let settings = store.settings();
        let people = model::call_people(store, center, &call);
        let level = center.levels().microphone;
        let title: SharedString = model::call_title(store, &call).to_string().into();
        let state: SharedString = model::state_text(&call, &settings.audio).into();
        let timer = (settings.call_timer && model::joined(call.phase))
            .then_some(call.started_at)
            .flatten()
            .map(|since| model::clock(since.elapsed()));
        let latency = call.latency_ms.map(|ms| format!("{ms} ms"));
        let audible = call.phase == aaacord_session::calls::contract::Phase::Ready && !call.muted;
        let ringing_or_joining = call.ringing_out || !model::joined(call.phase);
        let waiting = call.phase == aaacord_session::calls::contract::Phase::WaitingForPeers;
        // A muted microphone reads zero, so there is nothing to ask the engine for.
        self.metering = available && !call.muted && model::joined(call.phase);
        let tick = timer.as_ref().map(|_| Duration::from_secs(1));
        lease::hold(&self.center, self.metering, tick, window, cx);

        let state_color = if audible { c.good } else { c.faint };
        let tip: SharedString = if waiting {
            "Waiting for someone to join the encrypted call".into()
        } else {
            state.clone()
        };
        let meter = self.metering.then(|| {
            div().w(px(33.)).child(widgets::meter(
                "strip-level",
                "Microphone level",
                level,
                5.,
                c.good,
                cx,
            ))
        });
        let count = match people.len() {
            _ if ringing_or_joining => None,
            n => Some(format!("{n} in voice")),
        };
        let side = [timer.clone(), latency]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("   ·   ");
        let announce: SharedString = format!("{title}, {state}").into();

        if self.bar {
            let talking = people
                .iter()
                .find(|p| p.speaking && !p.me)
                .map(|p| format!("   ·   {}", p.name));
            let line = format!("{title}   ·   {state}{}", talking.unwrap_or_default());
            let line: SharedString = if side.is_empty() {
                line.into()
            } else {
                format!("{line}   ·   {side}").into()
            };
            let text_color = if audible { c.good } else { c.ink };
            return div()
                .id("call-bar")
                .role(Role::Toolbar)
                .aria_label(announce)
                .flex()
                .flex_none()
                .items_center()
                .w_full()
                .px(px(6.))
                .py(px(3.))
                .gap(px(2.))
                .bg(c.base)
                .child(
                    div()
                        .id("call-bar-title")
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .px(px(5.))
                        .text_size(px(12.))
                        .text_color(text_color)
                        .tooltip(crate::ui::tooltip(tip))
                        .on_click(cx.listener(|this, _, _, cx| this.open_room(cx)))
                        .child(line),
                )
                .children(meter.map(|m| m.mr(px(5.))))
                .children(self.controls(&call, cx))
                .child(Self::leave_button(&call, cx))
                .into_any_element();
        }

        let scale = window.scale_factor();
        let rows: Vec<AnyElement> = if self.people {
            people
                .iter()
                .map(|p| self.person_row(p, scale, cx))
                .collect()
        } else {
            Vec::new()
        };
        let status = [Some(state.to_string()), count]
            .into_iter()
            .flatten()
            .collect::<Vec<_>>()
            .join("   ·   ");
        div()
            .id("call-strip")
            .role(Role::Group)
            .aria_label(announce)
            .flex()
            .flex_col()
            .flex_none()
            .w_full()
            .px(px(8.))
            .py(px(6.))
            .bg(c.bar)
            .border_t_1()
            .border_color(c.line)
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .items_start()
                    .child(probe_fill(
                        "strip-title",
                        div()
                            .id("strip-title")
                            .role(Role::Button)
                            .aria_label(SharedString::from(format!("Open {title}")))
                            .focusable()
                            .tab_index(0)
                            .focus_visible(move |s| s.bg(c.hover))
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .tooltip(crate::ui::tooltip("Open voice channel"))
                            .on_click(cx.listener(|this, _, _, cx| this.open_room(cx)))
                            .child(title),
                    ))
                    .child(Self::leave_button(&call, cx)),
            )
            .child(
                div()
                    .id("strip-state")
                    .role(Role::Status)
                    .aria_label(SharedString::from(status.clone()))
                    .truncate()
                    .text_size(px(11.))
                    .text_color(state_color)
                    .tooltip(crate::ui::tooltip(tip))
                    .child(SharedString::from(status)),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .mt(px(2.))
                    .children(self.controls(&call, cx))
                    .child(div().flex_1())
                    .children(meter),
            )
            .when(!side.is_empty(), |this| {
                this.child(
                    div()
                        .id("strip-timer")
                        .text_size(px(11.))
                        .text_color(c.faint)
                        .tooltip(crate::ui::tooltip("Call duration and latency"))
                        .child(SharedString::from(side)),
                )
            })
            .when(!rows.is_empty(), |this| {
                this.child(
                    div()
                        .id("strip-people")
                        .role(Role::List)
                        .aria_label("Call participants")
                        .flex()
                        .flex_col()
                        .mt(px(4.))
                        .max_h(px(168.))
                        .overflow_y_scroll()
                        .children(rows),
                )
            })
            .into_any_element()
    }
}

/// [`probe`] for a child that takes the remaining width of its row.
fn probe_fill(id: &'static str, child: impl IntoElement) -> gpui::Div {
    div()
        .flex_1()
        .min_w_0()
        .debug_selector(move || id.into())
        .child(child)
}
