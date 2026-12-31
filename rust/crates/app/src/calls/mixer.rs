//! The voice mixer: our microphone and playback, the mode,
//! and one level and volume per participant.
//!
//! The view is content only. Its host opens the window or tile, keeps it on top while
//! [`Mixer::pinned`] is true, moves it on [`MixerEvent::Place`] and closes it on
//! [`MixerEvent::Close`].

use super::{
    CallCenter, CallCenterEvent, actions, lease,
    model::{self, Person},
    widgets::{self, probe},
};
use crate::{
    icons::{Vector, audio, glyph},
    store::{Store, StoreEvent},
    theme::theme,
    ui::{Button, Dropdown, DropdownEvent, Slider, popover},
};
use aaacord_session::calls::contract::{CallCmd, CallState, Phase};
use aaacord_state::settings::{MicMode, VoiceOptions};
use aaacord_types::{Id, MAX_VOLUME};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, FontWeight,
    InteractiveElement as _, IntoElement, MouseButton, ParentElement as _, Pixels, Point, Render,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, canvas,
    div, prelude::FluentBuilder as _, px,
};
use std::time::Duration;

/// Where the mixer can sit: the stored `MixerPlacement` value and the menu label.
pub const PLACEMENTS: [(&str, &str); 4] = [
    ("Window", "Separate window"),
    ("Tab", "Open as tab"),
    ("Right", "Split right"),
    ("Below", "Split below"),
];

/// Window size of the C# mixer, and its minimum.
pub const WINDOW_SIZE: (f32, f32) = (322., 421.);
pub const MIN_SIZE: (f32, f32) = (292., 300.);

pub const MODES: [&str; 3] = [
    if cfg!(target_os = "linux") {
        "Push to talk (not on Linux)"
    } else {
        "Push to talk"
    },
    "Voice activity",
    "Open microphone",
];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MixerEvent {
    /// The call ended: close the mixer.
    Close,
    /// The gear: open the voice preferences.
    Settings,
    /// Keep the window above others, or stop doing so.
    Pinned(bool),
    Place(&'static str),
    /// "Screen share": show this participant's stream.
    ShowStream(Id),
}

pub struct Mixer {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    mode: Option<(Entity<Dropdown>, Subscription)>,
    shown_mode: MicMode,
    /// Whether the mode list was built enabled.
    enabled: bool,
    /// Width of the column the host gives us.
    width: Option<f32>,
    placing: Option<Point<Pixels>>,
    metering: bool,
    had_call: bool,
    /// Docked in the main window, where there is no window to pin.
    docked: bool,
    _events: Vec<Subscription>,
}

impl EventEmitter<MixerEvent> for Mixer {}

fn mode_index(mode: MicMode) -> usize {
    match mode {
        MicMode::PushToTalk => 0,
        MicMode::VoiceActivity => 1,
        MicMode::Open => 2,
    }
}

pub(crate) fn mode_at(index: usize) -> MicMode {
    match index {
        1 => MicMode::VoiceActivity,
        2 => MicMode::Open,
        _ => MicMode::PushToTalk,
    }
}

impl Mixer {
    /// Meters are watched only while the view is drawn during a call.
    pub fn new(store: Entity<Store>, center: Entity<CallCenter>, cx: &mut Context<Self>) -> Self {
        let events = vec![
            cx.subscribe(&store, |this, _, event, cx| {
                if matches!(event, StoreEvent::Settings) {
                    this.sync_mode(cx);
                }
                if matches!(event, StoreEvent::Settings | StoreEvent::Sidebar) {
                    cx.notify();
                }
            }),
            cx.subscribe(&center, |this, center, event, cx| match event {
                CallCenterEvent::Changed => {
                    let in_call = center.read(cx).snapshot().call.is_some();
                    if this.had_call && !in_call {
                        cx.emit(MixerEvent::Close);
                    }
                    this.had_call = in_call;
                    if this.enabled != center.read(cx).available() {
                        this.build_mode(cx);
                    }
                    cx.notify();
                }
                CallCenterEvent::Levels if this.metering => cx.notify(),
                _ => {}
            }),
        ];
        let had_call = center.read(cx).snapshot().call.is_some();
        let shown_mode = store.read(cx).settings().audio.mode;
        let mut this = Self {
            store,
            center,
            mode: None,
            shown_mode,
            enabled: false,
            width: None,
            placing: None,
            metering: false,
            had_call,
            docked: false,
            _events: events,
        };
        this.build_mode(cx);
        this
    }

    fn build_mode(&mut self, cx: &mut Context<Self>) {
        let selected = mode_index(self.shown_mode);
        self.enabled = self.center.read(cx).available();
        let enabled = self.enabled;
        let list = cx.new(|cx| {
            Dropdown::new("Microphone mode", MODES, selected, cx)
                .fill()
                .disabled(!enabled)
        });
        let chosen = cx.subscribe(&list, |this, _, event: &DropdownEvent, cx| {
            this.set_mode(mode_at(event.0), cx);
        });
        self.mode = Some((list, chosen));
    }

    fn sync_mode(&mut self, cx: &mut Context<Self>) {
        let mode = self.store.read(cx).settings().audio.mode;
        if mode != self.shown_mode {
            self.shown_mode = mode;
            self.build_mode(cx);
        }
    }

    pub fn pinned(&self, cx: &gpui::App) -> bool {
        self.store.read(cx).settings().mixer_on_top
    }

    pub fn set_docked(&mut self, docked: bool, cx: &mut Context<Self>) {
        self.docked = docked;
        cx.notify();
    }

    pub fn toggle_pin(&mut self, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.configure(cx, |s| s.mixer_on_top ^= true)
        });
        let on = self.pinned(cx);
        cx.emit(MixerEvent::Pinned(on));
        cx.notify();
    }

    pub fn place(&mut self, placement: &'static str, cx: &mut Context<Self>) {
        self.placing = None;
        cx.emit(MixerEvent::Place(placement));
        cx.notify();
    }

    /// Changes the live audio options, as the sliders do: saved at once and sent to the call.
    fn tune(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut VoiceOptions)) {
        let before = self.store.read(cx).settings().audio.clone();
        let mut next = before.clone();
        change(&mut next);
        next.normalize();
        if next == before {
            return;
        }
        let applied = next.clone();
        self.store
            .update(cx, |store, cx| store.configure(cx, |s| s.audio = applied));
        self.center
            .update(cx, |center, _| center.send(CallCmd::Options(next)));
        cx.notify();
    }

    pub fn set_gain(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.tune(cx, |a| a.gain = percent);
    }

    pub fn set_gate(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.tune(cx, |a| a.threshold = percent);
    }

    pub fn set_output(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.tune(cx, |a| a.volume = percent);
    }

    pub fn set_mode(&mut self, mode: MicMode, cx: &mut Context<Self>) {
        self.tune(cx, |a| a.mode = mode);
    }

    /// The saved volume of a participant, 0 to [`MAX_VOLUME`].
    pub fn volume(&self, user: &str, cx: &gpui::App) -> i32 {
        self.store
            .read(cx)
            .layout()
            .volumes
            .get(user)
            .copied()
            .unwrap_or(100)
    }

    /// Saves a participant's volume for this account and applies it to the call.
    pub fn set_volume(&mut self, user: Id, percent: i32, cx: &mut Context<Self>) {
        let percent = percent.clamp(0, MAX_VOLUME);
        if percent == self.volume(&user, cx) || !self.center.read(cx).available() {
            return;
        }
        let key = user.clone();
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                if percent == 100 {
                    layout.volumes.shift_remove(&key);
                } else {
                    layout.volumes.insert(key, percent);
                }
            });
        });
        self.center.update(cx, |center, _| {
            center.send(CallCmd::Volume { user, percent })
        });
        cx.notify();
    }

    fn header(
        &self,
        title: SharedString,
        call: Option<&CallState>,
        stream: Option<Id>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let pinned = self.pinned(cx);
        let pin_name = if pinned {
            "Unpin mixer"
        } else {
            "Keep mixer on top"
        };
        div()
            .flex()
            .flex_none()
            .items_center()
            .min_h(px(31.))
            .bg(c.bar)
            .border_b_1()
            .border_color(c.line)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .ml(px(9.))
                    .mr(px(4.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .child(div().mr(px(5.)).child(probe(
                "mixer-place",
                Button::glyph("mixer-place", glyph::OPEN, "Move mixer").on_click(cx.listener(
                    |this, event: &gpui::ClickEvent, window, cx| {
                        let at = match this.placing {
                            Some(_) => None,
                            // A keyboard click has no pointer position.
                            None => Some(event.mouse_position().unwrap_or_else(|| {
                                gpui::point(window.viewport_size().width / 2., px(31.))
                            })),
                        };
                        this.placing = at;
                        cx.notify();
                    },
                )),
            )))
            .children((!self.docked).then(|| {
                probe(
                    "mixer-pin",
                    Button::glyph(
                        "mixer-pin",
                        if pinned { "\u{e77a}" } else { glyph::PIN },
                        pin_name,
                    )
                    .color(if pinned { c.accent } else { c.ink })
                    .toggled(pinned)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_pin(cx))),
                )
            }))
            .children(stream.map(|owner| {
                probe(
                    "mixer-stream",
                    Button::new("mixer-stream", "Screen share")
                        .flat()
                        .color(c.accent)
                        .padding_x(px(9.))
                        .tooltip("Show the screen share")
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(MixerEvent::ShowStream(owner.clone()));
                        })),
                )
            }))
            .children(call.map(|call| {
                let label = match call.target.channel() {
                    None => "End test",
                    Some(_) => "Leave",
                };
                probe(
                    "mixer-leave",
                    Button::new("mixer-leave", label)
                        .flat()
                        .color(c.danger)
                        .padding_x(px(9.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            actions::leave(&this.center, cx);
                        })),
                )
            }))
    }

    #[allow(clippy::too_many_arguments)]
    fn slider_row(
        &self,
        id: &'static str,
        label: &'static str,
        name: &'static str,
        value: i32,
        max: i32,
        shown: String,
        disabled: bool,
        width: f32,
        set: fn(&mut Mixer, i32, &mut Context<Self>),
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let weak = cx.entity().downgrade();
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(24.))
            .when(disabled, |row| row.opacity(0.45))
            .child(div().w(px(46.)).flex_none().child(label))
            .child(probe(
                id,
                Slider::new(id, name, value as f32, 0.0..=max as f32)
                    .width(px((width - 46. - 59.).max(60.)))
                    .disabled(disabled)
                    .on_change(move |value, _, cx| {
                        let _ = weak.update(cx, |this, cx| set(this, value.round() as i32, cx));
                    }),
            ))
            .child(
                div()
                    .w(px(59.))
                    .flex()
                    .flex_none()
                    .justify_end()
                    .text_color(c.faint)
                    .child(SharedString::from(shown)),
            )
    }

    fn peer(
        &self,
        person: &Person,
        level: u32,
        width: f32,
        scale: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme(cx).colors;
        let store = self.store.clone();
        let picture = widgets::avatar(&store, person, px(20.), c.panel, scale, false, cx);
        let volume = self.volume(&person.id, cx);
        let mut state = person.name.to_string();
        if person.deafened {
            state.push_str("  ·  Deafened");
        } else if person.muted {
            state.push_str("  ·  Muted");
        }
        let state: SharedString = state.into();
        let enabled = self.center.read(cx).available();
        let weak = cx.entity().downgrade();
        let user = person.id.clone();
        let slider = SharedString::from(format!("peer-volume-{}", person.id));
        div()
            .id(SharedString::from(format!("peer-{}", person.id)))
            .role(Role::Group)
            .aria_label(state.clone())
            .flex()
            .flex_col()
            .flex_none()
            .mt(px(9.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(picture)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .ml(px(6.))
                            .when(person.speaking, |d| d.text_color(c.good))
                            .child(state),
                    )
                    .child(
                        div()
                            .w(px(59.))
                            .flex()
                            .flex_none()
                            .justify_end()
                            .text_color(c.faint)
                            .child(SharedString::from(model::db(volume))),
                    ),
            )
            .child(div().mt(px(3.)).mb(px(4.)).child(widgets::meter(
                SharedString::from(format!("peer-level-{}", person.id)),
                format!("{} level", person.name),
                level,
                3.,
                c.good,
                cx,
            )))
            .child(probe(
                slider.clone(),
                Slider::new(
                    slider,
                    format!("{} playback level", person.name),
                    volume as f32,
                    0.0..=MAX_VOLUME as f32,
                )
                .width(px(width))
                .disabled(!enabled)
                .on_change(move |value, _, cx| {
                    let user = user.clone();
                    let _ = weak.update(cx, |this, cx| {
                        this.set_volume(user, value.round() as i32, cx)
                    });
                }),
            ))
            .into_any_element()
    }
}

impl Render for Mixer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let center = self.center.read(cx);
        let store = self.store.read(cx);
        let available = center.available();
        let call = center.snapshot().call.clone();
        let reason = model::unavailable_reason(store, center);
        let options = store.settings().audio.clone();
        let levels = center.levels().clone();
        let me = Person {
            id: center.self_id().clone(),
            name: store.workspace().user.clone(),
            me: true,
            muted: false,
            deafened: false,
            streaming: false,
            speaking: false,
            face: store.face(None, center.self_id()),
        };
        let people = call
            .as_ref()
            .filter(|c| model::joined(c.phase))
            .map(|call| model::call_people(store, center, call))
            .unwrap_or_default();
        let stream = people
            .iter()
            .find(|p| p.streaming && !p.me)
            .map(|p| p.id.clone());
        let title: SharedString = call
            .as_ref()
            .map_or_else(
                || "Voice mixer".into(),
                |call| model::call_title(store, call),
            )
            .to_string()
            .into();
        let status: SharedString = match &call {
            Some(call) => model::mixer_state_text(call, &options).into(),
            None => reason.map_or("Not connected to voice".into(), |_| "Unavailable".into()),
        };
        let speaking = call.as_ref().is_some_and(|c| c.speaking);
        let time: SharedString = call
            .as_ref()
            .and_then(|call| {
                let since = call.started_at.filter(|_| model::joined(call.phase))?;
                let seconds = since.elapsed().as_secs();
                let latency = call
                    .latency_ms
                    .map(|ms| format!("{ms} ms   ·   "))
                    .unwrap_or_default();
                Some(format!("{latency}{:02}:{:02}", seconds / 60, seconds % 60))
            })
            .unwrap_or_default()
            .into();
        let audio_state = actions::self_audio(store, center);
        self.metering = available && call.is_some();
        let tick = (!time.is_empty()).then(|| Duration::from_secs(1));
        lease::hold(&self.center, self.metering, tick, window, cx);

        let in_call = call.is_some();
        let waiting = call
            .as_ref()
            .is_some_and(|c| c.phase == Phase::WaitingForPeers);
        let width = self
            .width
            .unwrap_or_else(|| f32::from(window.viewport_size().width))
            - 20.;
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
        let scale = window.scale_factor();
        let store = self.store.clone();
        let picture = widgets::avatar(&store, &me, px(22.), c.panel, scale, false, cx);
        let level_color = if levels.microphone >= 99 {
            c.danger
        } else if speaking {
            c.good
        } else {
            c.accent
        };

        let mic_name = audio_state.mute_name();
        let phones_name = audio_state.deafen_name();
        let mic = audio(Vector::Microphone, audio_state.muted, px(17.), cx).into_any_element();
        let phones =
            audio(Vector::Headphones, audio_state.deafened, px(17.), cx).into_any_element();
        let mode = self.mode.as_ref().map(|(list, _)| list.clone());
        let gate_off = options.mode != MicMode::VoiceActivity;
        let peers: Vec<AnyElement> = people
            .iter()
            .filter(|p| !p.me)
            .map(|p| {
                let level = levels
                    .participants
                    .iter()
                    .find(|(id, _)| id == &p.id)
                    .map_or(0, |(_, level)| *level);
                self.peer(p, level, width, scale, cx)
            })
            .collect();

        let body = div()
            .id("mixer-body")
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(10.))
            .pt(px(6.))
            .pb(px(7.))
            .children(reason.map(|text| widgets::reason(text, cx)))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .child(div().mr(px(7.)).child(picture))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(SharedString::from(me.name.to_string())),
                    )
                    .child(probe(
                        "mixer-settings",
                        Button::glyph("mixer-settings", glyph::SETTINGS, "Audio settings")
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(MixerEvent::Settings))),
                    )),
            )
            .child(div().mt(px(3.)).mb(px(4.)).child(widgets::meter(
                "mixer-input-level",
                "Microphone level",
                levels.microphone,
                6.,
                level_color,
                cx,
            )))
            .child(self.slider_row(
                "mixer-gain",
                "Gain",
                "Mic gain",
                options.gain,
                200,
                model::db(options.gain),
                !available,
                width,
                Mixer::set_gain,
                cx,
            ))
            .child(self.slider_row(
                "mixer-gate",
                "Gate",
                "Voice activation threshold",
                options.threshold,
                60,
                if options.threshold == 0 {
                    "Off".into()
                } else {
                    model::db(options.threshold)
                },
                gate_off || !available,
                width,
                Mixer::set_gate,
                cx,
            ))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .mt(px(4.))
                    .mb(px(6.))
                    .child(
                        div().mr(px(6.)).bg(c.bar).child(probe(
                            "mixer-mute",
                            Button::icon("mixer-mute", mic, mic_name)
                                .toggled(audio_state.muted)
                                .disabled(!in_call || !audio_state.can_toggle_mic)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    actions::toggle_mute(&this.center, cx);
                                })),
                        )),
                    )
                    .child(div().flex_1().min_w_0().children(mode)),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .mt(px(2.))
                    .child(
                        div()
                            .flex_1()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child("Playback"),
                    )
                    .child(
                        div().bg(c.bar).child(probe(
                            "mixer-deafen",
                            Button::icon("mixer-deafen", phones, phones_name)
                                .toggled(audio_state.deafened)
                                .disabled(!in_call || !audio_state.can_toggle_deafen)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    actions::toggle_deafen(&this.center, cx);
                                })),
                        )),
                    ),
            )
            .child(div().mt(px(3.)).mb(px(4.)).child(widgets::meter(
                "mixer-output-level",
                "Playback level",
                levels.output,
                6.,
                c.good,
                cx,
            )))
            .child(self.slider_row(
                "mixer-output",
                "Level",
                "Output volume",
                options.volume,
                MAX_VOLUME,
                model::db(options.volume),
                !available,
                width,
                Mixer::set_output,
                cx,
            ))
            .when(waiting, |body| {
                body.child(
                    div()
                        .mt(px(9.))
                        .text_color(c.faint)
                        .child("Waiting for the first encrypted participant"),
                )
            })
            .children(peers);

        let footer = div()
            .flex()
            .flex_none()
            .items_center()
            .min_h(px(26.))
            .bg(c.base)
            .border_t_1()
            .border_color(c.line)
            .text_size(px(11.))
            .child(
                div()
                    .id("mixer-state")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .ml(px(9.))
                    .when(speaking, |d| d.text_color(c.good))
                    .child(status),
            )
            .child(
                div()
                    .id("mixer-time")
                    .ml(px(6.))
                    .mr(px(9.))
                    .text_color(c.faint)
                    .tooltip(crate::ui::tooltip("Latency and call duration"))
                    .child(time),
            );

        let weak = cx.entity().downgrade();
        let menu = self.placing.map(|at| {
            let rows = div()
                .flex()
                .flex_col()
                .w(px(150.))
                .children(PLACEMENTS.iter().map(|&(value, label)| {
                    probe(
                        format!("place-{value}"),
                        Button::new(label, label)
                            .flat()
                            .width(px(150.))
                            .on_click(cx.listener(move |this, _, _, cx| this.place(value, cx))),
                    )
                }))
                .into_any_element();
            popover(
                "mixer-placements",
                "Move mixer",
                at,
                rows,
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.placing = None;
                        cx.notify();
                    });
                },
                cx,
            )
            .into_any_element()
        });

        div()
            .id("mixer")
            .role(Role::Group)
            .aria_label("Voice mixer")
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink)
            .text_size(px(12.))
            .on_mouse_down(MouseButton::Right, |_, _, cx| cx.stop_propagation())
            .child(measure)
            .child(self.header(title, call.as_ref(), stream, cx))
            .child(body)
            .child(footer)
            .children(menu)
    }
}
