//! Watching someone else's stream.

use super::{
    PictureView,
    common::{self, Names, UNAVAILABLE},
};
use crate::{
    calls::{CallCenter, CallCenterEvent},
    frame,
    theme::theme,
    ui::{Button, Slider},
};
use aaacord_session::calls::contract::{CallCmd, StreamPhase, StreamState};
use aaacord_types::Id;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window,
    anchored, deferred, div, prelude::FluentBuilder as _, px,
};

pub const VIEWER_SIZE: (f32, f32) = (784., 540.);
pub const VIEWER_MIN_SIZE: (f32, f32) = (540., 345.);

/// Where a stream may be shown: the stored `StreamPlacement` value and its menu label.
pub const PLACEMENTS: [(&str, &str); 4] = [
    ("Window", "Separate window"),
    ("Tab", "Open as tab"),
    ("Right", "Split right"),
    ("Below", "Split below"),
];

/// The window title, which names nothing when `Settings::hide_title` is on.
pub fn viewer_title(owner: &str, channel: &str, hide: bool) -> String {
    if hide {
        "Watch stream - Houki".into()
    } else {
        format!("{owner}’s stream  ·  {channel}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerEvent {
    /// The host should close the window: the user stopped watching.
    Close,
    /// The stream stopped by itself. C# closes the window and says "Stream ended.".
    Ended,
    /// The user picked one of [`PLACEMENTS`]; the value is the stored name.
    Move(&'static str),
}

/// What the stage shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerState {
    Waiting,
    Live,
    Paused,
    Reconnecting,
    Ended,
    Unavailable,
}

pub struct StreamViewer {
    center: Entity<CallCenter>,
    owner: Id,
    owner_name: SharedString,
    picture: Entity<PictureView>,
    volume: i32,
    /// The volume to restore after muting.
    heard: i32,
    stream: Option<StreamState>,
    /// The engine has reported this stream at least once.
    seen: bool,
    ended: bool,
    has_picture: bool,
    /// Set by Stop, so the snapshot that follows is not called an ending.
    stopped: bool,
    names: Names,
    placement: &'static str,
    placing: bool,
    pinned: bool,
    /// Shown inside another window, which has no pin of its own.
    docked: bool,
    focus: FocusHandle,
    stop_button: FocusHandle,
    mute_button: FocusHandle,
    full_button: FocusHandle,
    move_button: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ViewerEvent> for StreamViewer {}

impl Focusable for StreamViewer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl StreamViewer {
    /// Sends nothing: the host calls [`Self::watch`] from the user's Watch click, or has
    /// already sent `CallCmd::Watch` itself.
    pub fn new(
        center: Entity<CallCenter>,
        owner: Id,
        owner_name: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let owner_name = owner_name.into();
        let name = format!("{owner_name}’s stream");
        let picture = cx.new(|cx| PictureView::new(name, window, cx));
        let subscriptions = vec![cx.subscribe(&center, |this: &mut Self, _, event, cx| {
            this.heard_from(event, cx)
        })];
        cx.on_release(|this: &mut Self, cx| this.shutdown(cx))
            .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut view = Self {
            center,
            owner,
            owner_name,
            picture,
            volume: 100,
            heard: 100,
            stream: None,
            seen: false,
            ended: false,
            has_picture: false,
            stopped: false,
            names: common::no_names(),
            placement: "Window",
            placing: false,
            pinned: false,
            docked: false,
            focus,
            stop_button: cx.focus_handle(),
            mute_button: cx.focus_handle(),
            full_button: cx.focus_handle(),
            move_button: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        view.sync(cx);
        view
    }

    pub fn with_names(mut self, names: Names) -> Self {
        self.names = names;
        self
    }

    /// Where the host currently shows the view; a value of [`PLACEMENTS`].
    pub fn set_placement(&mut self, placement: &str, cx: &mut Context<Self>) {
        if let Some((value, _)) = PLACEMENTS.iter().find(|(v, _)| *v == placement) {
            self.placement = value;
            cx.notify();
        }
    }

    /// Docked views have no window of their own to keep on top.
    pub fn set_docked(&mut self, docked: bool, cx: &mut Context<Self>) {
        self.docked = docked;
        cx.notify();
    }

    /// Lets this view go without ending the watch: another view of the same stream takes
    /// its place, or the call that carried it is already over.
    pub fn detach(&mut self) {
        self.stopped = true;
    }

    /// Carries the volume over from the view this one replaces. Sends nothing.
    pub fn adopt_volume(&mut self, percent: i32, cx: &mut Context<Self>) {
        self.volume = percent.clamp(0, 200);
        if self.volume > 0 {
            self.heard = self.volume;
        }
        cx.notify();
    }

    /// Asks the engine to watch this owner's stream. A user action.
    pub fn watch(&mut self, cx: &mut Context<Self>) {
        let command = CallCmd::Watch {
            owner: self.owner.clone(),
        };
        if self.center.update(cx, |center, _| center.send(command)) {
            self.stopped = false;
            self.ended = false;
            self.seen = false;
            cx.notify();
        }
    }

    pub fn owner(&self) -> &Id {
        &self.owner
    }
    pub fn picture(&self) -> &Entity<PictureView> {
        &self.picture
    }
    pub fn volume(&self) -> i32 {
        self.volume
    }
    pub fn placing(&self) -> bool {
        self.placing
    }
    /// The focus handles of Stop watching, Mute, Full screen and Move stream.
    pub fn handles(&self) -> [&FocusHandle; 4] {
        [
            &self.stop_button,
            &self.mute_button,
            &self.full_button,
            &self.move_button,
        ]
    }

    pub fn state(&self, cx: &App) -> ViewerState {
        if !self.center.read(cx).available() {
            return ViewerState::Unavailable;
        }
        if self.ended {
            return ViewerState::Ended;
        }
        match self.stream.as_ref().map(|s| s.phase) {
            None | Some(StreamPhase::Starting) => ViewerState::Waiting,
            Some(StreamPhase::Paused) => ViewerState::Paused,
            Some(StreamPhase::Resuming) => ViewerState::Reconnecting,
            Some(StreamPhase::Live) if !self.has_picture => ViewerState::Waiting,
            Some(StreamPhase::Live) => ViewerState::Live,
        }
    }

    pub fn set_volume(&mut self, percent: i32, cx: &mut Context<Self>) {
        let percent = percent.clamp(0, 200);
        if percent == self.volume {
            return;
        }
        if self
            .center
            .update(cx, |center, _| center.send(CallCmd::StreamVolume(percent)))
        {
            self.volume = percent;
            if percent > 0 {
                self.heard = percent;
            }
            cx.notify();
        }
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        let next = if self.volume > 0 { 0 } else { self.heard };
        self.set_volume(next, cx);
    }

    /// Stops watching unless another owner's stream has taken this one's place. Sent even
    /// before the engine has reported the stream, since `Watch` may still be on its way.
    /// Runs on release too.
    pub fn shutdown(&mut self, cx: &mut App) {
        if self.stopped || self.ended {
            return;
        }
        self.stopped = true;
        // Another owner's stream may have replaced this one; that one is left alone.
        let other = self
            .center
            .read(cx)
            .snapshot()
            .watching
            .as_ref()
            .is_some_and(|w| w.owner != self.owner);
        if !other {
            self.center
                .update(cx, |center, _| center.send(CallCmd::StopWatching));
        }
    }

    pub fn stop(&mut self, cx: &mut Context<Self>) {
        self.shutdown(cx);
        self.picture.update(cx, |picture, cx| picture.set(None, cx));
        cx.emit(ViewerEvent::Close);
    }

    pub fn toggle_placements(&mut self, cx: &mut Context<Self>) {
        self.placing = !self.placing;
        cx.notify();
    }

    pub fn place(&mut self, placement: &'static str, cx: &mut Context<Self>) {
        self.placing = false;
        self.placement = placement;
        cx.emit(ViewerEvent::Move(placement));
        cx.notify();
    }

    fn heard_from(&mut self, event: &CallCenterEvent, cx: &mut Context<Self>) {
        match event {
            CallCenterEvent::Changed => self.sync(cx),
            CallCenterEvent::WatchedPicture => {
                let center = self.center.read(cx);
                if center
                    .snapshot()
                    .watching
                    .as_ref()
                    .is_none_or(|w| w.owner != self.owner)
                {
                    return;
                }
                let picture = center.watched_picture().cloned();
                self.picture.update(cx, |view, cx| view.set(picture, cx));
                if !self.has_picture {
                    self.has_picture = true;
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    fn sync(&mut self, cx: &mut Context<Self>) {
        let center = self.center.read(cx);
        let next = center
            .snapshot()
            .watching
            .clone()
            .filter(|w| w.owner == self.owner);
        let picture = next
            .as_ref()
            .and_then(|_| center.watched_picture().cloned());
        if next.is_some() {
            self.seen = true;
            self.ended = false;
        }
        self.has_picture = picture.is_some() || (self.has_picture && next.is_some());
        if picture.is_some() || next.is_none() {
            self.picture.update(cx, |view, cx| view.set(picture, cx));
        }
        let gone = self.seen && next.is_none() && !self.stopped && !self.ended;
        self.stream = next;
        if gone {
            self.ended = true;
            cx.emit(ViewerEvent::Ended);
        }
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if self.placing => self.toggle_placements(cx),
            "escape" if window.is_fullscreen() => window.toggle_fullscreen(),
            "escape" => self.stop(cx),
            "f11" | "f" if !self.docked => window.toggle_fullscreen(),
            "m" => self.toggle_mute(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn note(&self, cx: &App) -> Option<SharedString> {
        Some(match self.state(cx) {
            ViewerState::Live => return None,
            ViewerState::Unavailable => UNAVAILABLE.into(),
            ViewerState::Ended => "Stream ended.".into(),
            ViewerState::Paused => "Stream paused".into(),
            ViewerState::Reconnecting => "Reconnecting…".into(),
            ViewerState::Waiting
                if self
                    .stream
                    .as_ref()
                    .is_some_and(|s| s.phase == StreamPhase::Live) =>
            {
                "Loading stream…".into()
            }
            ViewerState::Waiting => "Connecting…".into(),
        })
    }

    fn placement_menu(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let rows: Vec<_> = PLACEMENTS
            .iter()
            .enumerate()
            .map(|(index, (value, label))| {
                let value = *value;
                Button::new(("viewer-place", index), *label)
                    .flat()
                    .toggled(self.placement == value)
                    .height(px(26.))
                    .on_click(cx.listener(move |this, _, _, cx| this.place(value, cx)))
            })
            .collect();
        deferred(
            anchored().snap_to_window_with_margin(px(4.)).child(
                div()
                    .id("viewer-places")
                    .role(Role::Menu)
                    .aria_label("Move stream")
                    .occlude()
                    .flex()
                    .flex_col()
                    .items_start()
                    .w(px(160.))
                    .p(px(3.))
                    .bg(c.bar)
                    .border_1()
                    .border_color(c.line)
                    .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                        this.placing = false;
                        cx.notify();
                    }))
                    .children(rows),
            ),
        )
        .with_priority(2)
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let available = self.center.read(cx).available();
        let silent = self.volume == 0;
        let weak = cx.weak_entity();
        let size = self.picture.read(cx).picture_size();
        common::control_bar(cx)
            .child(
                Button::glyph(
                    "viewer-mute",
                    if silent { "\u{e74f}" } else { "\u{e767}" },
                    if silent {
                        "Unmute stream"
                    } else {
                        "Mute stream"
                    },
                )
                .height(px(30.))
                .disabled(!available)
                .focus_handle(&self.mute_button)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
            )
            .child(
                Slider::new(
                    "viewer-volume",
                    "Stream volume",
                    self.volume as f32,
                    0.0..=200.0,
                )
                .width(px(125.))
                .disabled(!available)
                .on_change(move |value, _, cx| {
                    let _ = weak.update(cx, |this, cx| this.set_volume(value.round() as i32, cx));
                }),
            )
            .child(
                div()
                    .flex_none()
                    .w(px(42.))
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(format!("{}%", self.volume)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .justify_end()
                    .pr(px(4.))
                    .truncate()
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .children(size.map(|(w, h)| format!("{w} × {h}"))),
            )
            .child(
                Button::glyph("viewer-full", "\u{e740}", "Full screen (F11)")
                    .focus_handle(&self.full_button)
                    .on_click(|_, window, _| window.toggle_fullscreen()),
            )
            .child(
                div()
                    .relative()
                    .child(
                        Button::glyph("viewer-move", "\u{e8a7}", "Move stream")
                            .focus_handle(&self.move_button)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_placements(cx))),
                    )
                    .when(self.placing, |this| {
                        this.child(
                            div()
                                .absolute()
                                .top_0()
                                .right_0()
                                .child(self.placement_menu(cx)),
                        )
                    }),
            )
            .child(
                Button::new("viewer-stop", "Stop watching")
                    .height(px(30.))
                    .padding_x(px(12.))
                    .color(c.danger)
                    .focus_handle(&self.stop_button)
                    .on_click(cx.listener(|this, _, _, cx| this.stop(cx))),
            )
    }
}

impl Render for StreamViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let full = window.is_fullscreen();
        // Like C#, which has nothing to count until the stream has connected.
        let connected = self
            .stream
            .as_ref()
            .filter(|s| s.phase != StreamPhase::Starting);
        let viewers = connected.map(|s| {
            (
                common::viewer_count(s.viewers.len()),
                common::viewer_names(&s.viewers, &self.names),
            )
        });
        let note = self.note(cx);
        let pinned = self.pinned;
        div()
            .id("stream-viewer")
            .role(Role::Group)
            .aria_label(format!("{}’s stream", self.owner_name))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink)
            .when(!full, |this| {
                this.child(
                    common::info_bar(cx)
                        .child(common::badge("WATCHING", false, cx))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .font_weight(FontWeight::SEMIBOLD)
                                .child(self.owner_name.clone()),
                        )
                        .children(viewers.map(|(count, names)| {
                            div()
                                .id("viewer-count")
                                .flex_none()
                                .text_size(px(12.))
                                .text_color(c.faint)
                                .child(count)
                                .when_some(names, |this, names| {
                                    this.tooltip(crate::ui::tooltip(names))
                                })
                        }))
                        .children((!self.docked && !frame::is_wayland(cx)).then(|| {
                            Button::glyph(
                                "viewer-pin",
                                if pinned { "\u{e77a}" } else { "\u{e718}" },
                                if pinned { "Unpin" } else { "Keep on top" },
                            )
                            .toggled(pinned)
                            .color(if pinned { c.accent } else { c.ink })
                            .on_click(cx.listener(
                                |this, _, window, cx| {
                                    this.pinned = !this.pinned;
                                    frame::set_topmost(window, this.pinned);
                                    cx.notify();
                                },
                            ))
                        })),
                )
            })
            .child(
                div()
                    .id("viewer-stage")
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .bg(common::stage_color())
                    .on_click(|event: &ClickEvent, window, _| {
                        if event.click_count() == 2 {
                            window.toggle_fullscreen();
                        }
                    })
                    .child(self.picture.clone())
                    // A last picture under a paused or lost stream stays, dimmed.
                    .children(note.map(common::overlay)),
            )
            .when(!full, |this| this.child(self.controls(cx)))
    }
}
