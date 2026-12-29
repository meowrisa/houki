//! The voice memo panel: record up to 90 seconds, then attach to the draft.
//! Recording starts only on an explicit click and stops when the panel stops being shown.

use super::{CallCenter, CallCenterEvent, lease, model, widgets};
use crate::{
    store::{Store, StoreEvent},
    theme::theme,
    ui::Button,
};
use aaacord_session::calls::contract::CallCmd;
use aaacord_state::workspace::{Upload, UploadSource};
use aaacord_types::Id;
use gpui::{
    Bounds, Context, ElementId, Entity, EventEmitter, InteractiveElement as _, IntoElement,
    ParentElement as _, Render, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, canvas, div, fill, point, prelude::FluentBuilder as _, px, size,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

/// `Memo.MaximumSeconds`.
pub const LIMIT: Duration = Duration::from_secs(90);
/// The name Discord shows for a recorded voice message.
pub const FILE_NAME: &str = "voice-message.ogg";

const INTRO: &str =
    "Record up to 90 seconds with your chosen microphone. Review the audio before attaching it.";
const TOO_SHORT: &str = "Could not prepare a memo. Record at least 0.2 seconds.";
const GONE: &str = "The original channel is no longer available for this memo.";
const HIDDEN: &str = "Recording stopped because the panel was closed.";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MemoEvent {
    /// Discarded or attached: close the panel.
    Close,
    /// The memo is on the draft of its channel; nothing was sent.
    Attached,
}

/// A finished recording.
#[derive(Clone)]
pub struct Recorded {
    pub data: Arc<[u8]>,
    pub seconds: f64,
    pub waveform: Arc<[u8]>,
}

#[derive(Clone)]
pub enum MemoState {
    Idle,
    /// `heard` once the engine's snapshot says it is recording.
    Recording {
        since: Instant,
        heard: bool,
    },
    Preparing,
    Ready(Recorded),
}

pub struct MemoPanel {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    room: Id,
    state: MemoState,
    error: Option<SharedString>,
    limit: Option<Task<()>>,
    metering: bool,
    playing: bool,
    heard_play: bool,
    _events: Vec<Subscription>,
}

impl EventEmitter<MemoEvent> for MemoPanel {}

/// Lives while the panel is drawn.
struct Shown;

impl MemoPanel {
    /// `room` is the channel whose draft receives the memo. Place the panel in a popover or
    /// small dialog opened by the composer's microphone button; 418 px wide matches C#.
    pub fn new(
        store: Entity<Store>,
        center: Entity<CallCenter>,
        room: Id,
        cx: &mut Context<Self>,
    ) -> Self {
        let events = vec![
            cx.subscribe(&store, |_, _, event, cx| {
                if matches!(event, StoreEvent::Tabs | StoreEvent::Composer(_)) {
                    cx.notify();
                }
            }),
            cx.subscribe(&center, |this, _, event, cx| this.hear(event, cx)),
        ];
        cx.on_release(|panel, cx| {
            if panel.playing || panel.center.read(cx).snapshot().playing_memo {
                panel.center.update(cx, |c, _| c.send(CallCmd::StopMemo));
            }
            if matches!(
                panel.state,
                MemoState::Recording { .. } | MemoState::Preparing
            ) {
                panel.center.update(cx, |c, _| c.send(CallCmd::CancelMemo));
            }
        })
        .detach();
        Self {
            store,
            center,
            room,
            state: MemoState::Idle,
            error: None,
            limit: None,
            metering: false,
            playing: false,
            heard_play: false,
            _events: events,
        }
    }

    pub fn state(&self) -> &MemoState {
        &self.state
    }

    pub fn error(&self) -> Option<&SharedString> {
        self.error.as_ref()
    }

    fn hear(&mut self, event: &CallCenterEvent, cx: &mut Context<Self>) {
        match event {
            CallCenterEvent::Changed => {
                let snap = self.center.read(cx).snapshot();
                let recording = snap.recording_since.is_some();
                let playing_now = snap.playing_memo;
                if self.playing {
                    if playing_now {
                        self.heard_play = true;
                    } else if self.heard_play {
                        self.playing = false;
                        self.heard_play = false;
                    }
                }
                if let MemoState::Recording { heard, .. } = &mut self.state {
                    if recording {
                        *heard = true;
                    } else if *heard {
                        // The engine stopped by itself; the memo or a failure follows.
                        self.state = MemoState::Preparing;
                        self.limit = None;
                    }
                }
                cx.notify();
            }
            CallCenterEvent::Levels if self.metering => cx.notify(),
            CallCenterEvent::Memo {
                data,
                seconds,
                waveform,
            } if matches!(
                self.state,
                MemoState::Recording { .. } | MemoState::Preparing
            ) =>
            {
                self.limit = None;
                self.state = MemoState::Ready(Recorded {
                    data: data.clone(),
                    seconds: *seconds,
                    waveform: waveform.clone(),
                });
                cx.notify();
            }
            CallCenterEvent::Failed(text)
                if matches!(
                    self.state,
                    MemoState::Recording { .. } | MemoState::Preparing
                ) =>
            {
                self.limit = None;
                self.state = MemoState::Idle;
                self.error = Some(if text.is_empty() {
                    TOO_SHORT.into()
                } else {
                    text.to_string().into()
                });
                cx.notify();
            }
            _ => {}
        }
    }

    /// Why recording cannot start.
    pub fn blocked(&self, cx: &gpui::App) -> Option<&'static str> {
        let center = self.center.read(cx);
        model::unavailable_reason(self.store.read(cx), center).or_else(|| {
            center
                .snapshot()
                .call
                .is_some()
                .then_some("Leave voice before recording a separate memo.")
        })
    }

    fn stop_playback(&mut self, cx: &mut gpui::App) {
        if self.playing || self.center.read(cx).snapshot().playing_memo {
            self.playing = false;
            self.heard_play = false;
            self.center.update(cx, |c, _| c.send(CallCmd::StopMemo));
        }
    }

    pub fn is_playing(&self, cx: &gpui::App) -> bool {
        self.playing || self.center.read(cx).snapshot().playing_memo
    }

    pub fn toggle_play(&mut self, cx: &mut Context<Self>) {
        if self.is_playing(cx) {
            self.stop_playback(cx);
            cx.notify();
            return;
        }
        let MemoState::Ready(memo) = &self.state else {
            return;
        };
        if self.blocked(cx).is_some() {
            return;
        }
        let data = memo.data.clone();
        if self
            .center
            .update(cx, |c, _| c.send(CallCmd::PlayMemo(data)))
        {
            self.playing = true;
            self.heard_play = false;
            self.error = None;
            cx.notify();
        }
    }

    pub fn record(&mut self, cx: &mut Context<Self>) {
        if self.blocked(cx).is_some()
            || matches!(
                self.state,
                MemoState::Recording { .. } | MemoState::Preparing
            )
        {
            return;
        }
        self.stop_playback(cx);
        if !self.center.update(cx, |c, _| c.send(CallCmd::RecordMemo)) {
            return;
        }
        self.error = None;
        self.state = MemoState::Recording {
            since: Instant::now(),
            heard: false,
        };
        self.limit = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(LIMIT).await;
            let _ = this.update(cx, |this, cx| this.stop(cx));
        }));
        cx.notify();
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        if !matches!(self.state, MemoState::Recording { .. }) {
            return;
        }
        self.limit = None;
        self.state = if self.center.update(cx, |c, _| c.send(CallCmd::FinishMemo)) {
            MemoState::Preparing
        } else {
            MemoState::Idle
        };
        cx.notify();
    }

    fn cancel_capture(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.state,
            MemoState::Recording { .. } | MemoState::Preparing
        ) {
            self.center.update(cx, |c, _| c.send(CallCmd::CancelMemo));
        }
        self.limit = None;
        self.state = MemoState::Idle;
    }

    /// The panel stopped being drawn: an unseen microphone must not stay open.
    fn hidden(&mut self, cx: &mut Context<Self>) {
        self.stop_playback(cx);
        if matches!(self.state, MemoState::Recording { .. }) {
            self.cancel_capture(cx);
            self.error = Some(HIDDEN.into());
            cx.notify();
        }
    }

    pub fn discard(&mut self, cx: &mut Context<Self>) {
        self.stop_playback(cx);
        self.cancel_capture(cx);
        self.error = None;
        cx.emit(MemoEvent::Close);
        cx.notify();
    }

    fn may_attach(&self, cx: &gpui::App) -> bool {
        let workspace = self.store.read(cx).workspace();
        workspace.current_id() == Some(&self.room)
            && workspace.room(&self.room).is_some_and(|room| {
                room.channel.access.memo
                    && !room.sending
                    && room.draft.is_empty()
                    && room.uploads.is_empty()
                    && room.edit.is_none()
            })
    }

    /// Stages the recording on the draft. Sending stays a separate action.
    pub fn attach(&mut self, cx: &mut Context<Self>) {
        let MemoState::Ready(memo) = &self.state else {
            return;
        };
        if !self.may_attach(cx) {
            self.error = Some(GONE.into());
            cx.notify();
            return;
        }
        let upload = Upload {
            name: FILE_NAME.into(),
            description: "".into(),
            spoiler: false,
            size: memo.data.len() as u64,
            source: UploadSource::Memo {
                data: memo.data.clone(),
                seconds: memo.seconds,
                waveform: memo.waveform.clone(),
            },
        };
        self.stop_playback(cx);
        let room = self.room.clone();
        self.store.update(cx, |store, cx| {
            store.edit([StoreEvent::Composer(room.clone())], cx, |space, _| {
                if let Some(room) = space.room_mut(&room) {
                    room.uploads.push(upload);
                    room.send_nonce = None;
                }
            });
        });
        self.state = MemoState::Idle;
        self.error = None;
        cx.emit(MemoEvent::Attached);
        cx.emit(MemoEvent::Close);
        cx.notify();
    }

    /// The text above the waveform.
    pub fn status(&self, cx: &gpui::App) -> SharedString {
        if let Some(error) = &self.error {
            return error.clone();
        }
        match &self.state {
            MemoState::Idle => self.blocked(cx).map_or(INTRO.into(), Into::into),
            MemoState::Recording { .. } => {
                let seconds = self
                    .center
                    .read(cx)
                    .snapshot()
                    .recording_since
                    .map_or(0, |since| since.elapsed().as_secs().min(LIMIT.as_secs()));
                format!(
                    "Recording microphone   ·   {seconds} / {} s",
                    LIMIT.as_secs()
                )
                .into()
            }
            MemoState::Preparing => "Preparing voice memo…".into(),
            MemoState::Ready(memo) => format!(
                "{:.1} s   ·   Opus   ·   {:.1} KiB\nAttach to the draft, then press Send when ready.",
                memo.seconds,
                memo.data.len() as f64 / 1024.
            )
            .into(),
        }
    }
}

/// 84 bars stretched to the box, as the C# path is.
fn waveform(bins: Arc<[u8]>, color: gpui::Hsla) -> impl IntoElement {
    canvas(
        |_, _, _| {},
        move |bounds, (), window, _| {
            const BARS: usize = 84;
            if bins.is_empty() {
                return;
            }
            let height = |i: usize| 0.3 + f32::from(bins[i * bins.len() / BARS]) / 12.;
            let tallest = (0..BARS).map(height).fold(0.3, f32::max);
            let step = (bounds.size.width - px(2.)) / (BARS - 1) as f32;
            for i in 0..BARS {
                let bar = bounds.size.height * (height(i) / tallest);
                let top = bounds.origin.y + (bounds.size.height - bar) / 2.;
                window.paint_quad(fill(
                    Bounds::new(
                        point(bounds.origin.x + step * i as f32, top),
                        size(px(2.), bar),
                    ),
                    color,
                ));
            }
        },
    )
    .w_full()
    .h(px(30.))
}

impl Render for MemoPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let panel = cx.entity().downgrade();
        window.use_keyed_state(ElementId::Name("aaacord-memo-shown".into()), cx, |_, cx| {
            cx.on_release(move |_: &mut Shown, cx| {
                let _ = panel.update(cx, |panel, cx| panel.hidden(cx));
            })
            .detach();
            Shown
        });
        let recording = matches!(self.state, MemoState::Recording { .. });
        self.metering = recording && self.center.read(cx).available();
        lease::hold(
            &self.center,
            self.metering,
            recording.then(|| Duration::from_secs(1)),
            window,
            cx,
        );

        let blocked = self.blocked(cx);
        let ready = match &self.state {
            MemoState::Ready(memo) => Some(memo.clone()),
            _ => None,
        };
        let status = self.status(cx);
        let level = if recording {
            self.center.read(cx).levels().microphone
        } else {
            0
        };
        let record_label = match self.state {
            MemoState::Recording { .. } => "Stop",
            MemoState::Ready(_) => "Retake",
            _ => "Record",
        };
        let playing = self.is_playing(cx);
        let can_play = playing || (ready.is_some() && blocked.is_none());
        let preparing = matches!(self.state, MemoState::Preparing);
        let can_attach = ready.is_some() && self.may_attach(cx);
        let action =
            |id: &'static str, label: &'static str| Button::new(id, label).padding_x(px(12.));
        div()
            .id("memo-panel")
            .role(Role::Group)
            .aria_label("Voice memo")
            .flex()
            .flex_col()
            .w_full()
            .px(px(15.))
            .pt(px(12.))
            .pb(px(10.))
            .bg(c.panel)
            .text_color(c.ink)
            .text_size(px(13.))
            .child(
                div()
                    .id("memo-status")
                    .role(Role::Status)
                    .aria_label(status.clone())
                    .flex()
                    .flex_col()
                    .when(self.error.is_some(), |d| d.text_color(c.danger))
                    .children(
                        status
                            .split('\n')
                            .map(|line| div().child(SharedString::from(line.to_string()))),
                    ),
            )
            .children(ready.as_ref().filter(|m| !m.waveform.is_empty()).map(|m| {
                div()
                    .mt(px(9.))
                    .child(waveform(m.waveform.clone(), c.accent))
            }))
            .child(div().mt(px(14.)).mb(px(15.)).child(widgets::meter(
                "memo-level",
                "Recording level",
                level,
                6.,
                c.accent,
                cx,
            )))
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .child(widgets::probe(
                        "memo-record",
                        action("memo-record", record_label)
                            .disabled(preparing || (!recording && blocked.is_some()))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if matches!(this.state, MemoState::Recording { .. }) {
                                    this.stop(cx);
                                } else {
                                    this.record(cx);
                                }
                            })),
                    ))
                    .child(widgets::probe(
                        "memo-play",
                        action("memo-play", if playing { "Stop" } else { "Play" })
                            .tooltip(if playing {
                                "Stop playback"
                            } else if let Some(reason) = blocked {
                                reason
                            } else if ready.is_some() {
                                "Play recording"
                            } else {
                                "Record a memo first"
                            })
                            .disabled(!can_play)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_play(cx))),
                    ))
                    .child(widgets::probe(
                        "memo-attach",
                        action("memo-attach", "Attach")
                            .disabled(!can_attach)
                            .on_click(cx.listener(|this, _, _, cx| this.attach(cx))),
                    ))
                    .child(widgets::probe(
                        "memo-discard",
                        action("memo-discard", "Discard")
                            .on_click(cx.listener(|this, _, _, cx| this.discard(cx))),
                    )),
            )
    }
}
