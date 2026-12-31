//! The Go Live window: choose a source and quality, start, then pause, watch who is viewing
//! and stop.
//!
//! Sharing starts only from the Go Live button. Closing the window stops it.

use super::{
    CapturePicker, PickerEvent, PictureView,
    common::{self, Names, UNAVAILABLE},
    picker::key,
    picture,
};
use crate::{
    calls::{CallCenter, CallCenterEvent},
    frame,
    theme::theme,
    ui::{Button, Checkbox, Dropdown, DropdownEvent},
};
use aaacord_session::calls::contract::{
    CallCmd, CallSnapshot, CallTarget, Phase, StreamPhase, StreamState,
};
use aaacord_state::{Settings, settings::ShareOptions};
use aaacord_types::media::CaptureSource;
use gpui::{
    App, AppContext as _, Context, Corners, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render,
    RenderImage, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Subscription,
    Window, canvas, div, prelude::FluentBuilder as _, px, rgb, rgba,
};
use std::sync::Arc;

pub const GO_LIVE_SIZE: (f32, f32) = (784., 540.);
pub const GO_LIVE_MIN_SIZE: (f32, f32) = (740., 345.);
/// The still asked for once a source is chosen. It is a single picture, not a live preview.
pub const STILL: (u32, u32) = (640, 360);

/// The window title, which names nothing when `Settings::hide_title` is on.
pub fn go_live_title(channel: &str, hide: bool) -> String {
    if hide {
        "Go Live - Houki".into()
    } else {
        format!("Go Live  ·  {channel}")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoLiveEvent {
    /// The host should close the window: the user stopped sharing or dismissed it.
    Close,
    /// The stream stopped by itself. C# closes the window and says "Stream ended.".
    Ended,
}

struct Picking {
    view: Entity<CapturePicker>,
    _subscription: Subscription,
}

pub struct GoLiveView {
    center: Entity<CallCenter>,
    preview: Entity<PictureView>,
    quality: Entity<Dropdown>,
    rate: Entity<Dropdown>,
    cursor: bool,
    /// System sound, off until ticked and off again for another source.
    sound: bool,
    source: Option<CaptureSource>,
    still: Option<Arc<RenderImage>>,
    still_failed: bool,
    /// A local preview was asked for and the engine has not taken it over by going live.
    previewing: bool,
    /// The engine has reported the preview of a chooser source as running.
    previewed: bool,
    /// Why the system's chooser gave nothing, until it is shown.
    refusal: Option<SharedString>,
    /// The moving preview has delivered a picture of the chosen source.
    has_preview: bool,
    picking: Option<Picking>,
    /// Go Live was clicked and the engine has not answered.
    starting: bool,
    /// The last known state of our own stream.
    sharing: Option<StreamState>,
    /// The phase Pause or Resume was asked in, so it is asked once.
    pausing: Option<StreamPhase>,
    has_picture: bool,
    message: Option<SharedString>,
    names: Names,
    pinned: bool,
    focus: FocusHandle,
    choose: FocusHandle,
    start: FocusHandle,
    pause_button: FocusHandle,
    stop_button: FocusHandle,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<GoLiveEvent> for GoLiveView {}

impl Focusable for GoLiveView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn quality_label(height: i32) -> String {
    format!("{height}p")
}

impl GoLiveView {
    /// Sends nothing. To match C#, call [`Self::choose_source`] straight after opening.
    ///
    /// Quality, frame rate and cursor start from the settings; as in C#, choices made here
    /// are not written back.
    pub fn new(
        center: Entity<CallCenter>,
        settings: &Settings,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let options = ShareOptions::live(
            settings.go_live_height,
            settings.sharing.cursor,
            settings.go_live_fps,
        );
        let height = ShareOptions::LIVE_HEIGHTS
            .iter()
            .position(|h| *h == options.height)
            .unwrap_or(2);
        let rate = ShareOptions::LIVE_RATES
            .iter()
            .position(|r| *r == options.fps)
            .unwrap_or(1);
        let quality = cx.new(|cx| {
            Dropdown::new(
                "Maximum resolution",
                ShareOptions::LIVE_HEIGHTS.map(quality_label),
                height,
                cx,
            )
            .width(px(86.))
        });
        let rate = cx.new(|cx| {
            Dropdown::new(
                "Maximum frame rate",
                ShareOptions::LIVE_RATES.map(|r| format!("{r} fps")),
                rate,
                cx,
            )
            .width(px(86.))
        });
        let preview = cx.new(|cx| PictureView::new("Preview of your stream", window, cx));
        let subscriptions = vec![
            cx.subscribe_in(
                &center,
                window,
                |this, _, event: &CallCenterEvent, window, cx| this.heard(event, window, cx),
            ),
            cx.subscribe(&quality, |this, _, _: &DropdownEvent, cx| {
                this.start_preview(cx)
            }),
            cx.subscribe(&rate, |this, _, _: &DropdownEvent, cx| {
                this.start_preview(cx)
            }),
            // Going live takes away the button that did it, and its focus. Escape has to
            // keep reaching the view, as it is what stops the stream.
            cx.on_focus_lost(window, |this, window, cx| window.focus(&this.focus, cx)),
        ];
        cx.on_release(|this: &mut Self, cx| {
            this.shutdown(cx);
            if let Some(image) = this.still.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let stop = |cx: &mut Context<Self>| cx.focus_handle();
        let focus = stop(cx);
        window.focus(&focus, cx);
        let mut view = Self {
            center,
            preview,
            quality,
            rate,
            cursor: options.cursor,
            sound: false,
            source: None,
            still: None,
            still_failed: false,
            previewing: false,
            previewed: false,
            refusal: None,
            has_preview: false,
            picking: None,
            starting: false,
            sharing: None,
            pausing: None,
            has_picture: false,
            message: None,
            names: common::no_names(),
            pinned: false,
            focus,
            choose: stop(cx),
            start: stop(cx),
            pause_button: stop(cx),
            stop_button: stop(cx),
            _subscriptions: subscriptions,
        };
        view.sync(cx);
        view
    }

    /// How viewers are named in the tooltip.
    pub fn with_names(mut self, names: Names) -> Self {
        self.names = names;
        self
    }

    fn snapshot<'a>(&self, cx: &'a App) -> &'a CallSnapshot {
        self.center.read(cx).snapshot()
    }

    fn available(&self, cx: &App) -> bool {
        self.center.read(cx).available()
    }

    /// Why Go Live cannot be pressed now, apart from having no source.
    pub fn blocked(&self, cx: &App) -> Option<&'static str> {
        if !self.available(cx) {
            return Some(UNAVAILABLE);
        }
        let joined = self.snapshot(cx).call.as_ref().is_some_and(|call| {
            !matches!(call.target, CallTarget::Local)
                && !matches!(call.phase, Phase::Joining | Phase::Connecting)
        });
        (!joined).then_some("Join a voice channel to go live.")
    }

    /// What Go Live would send as the quality.
    pub fn options(&self, cx: &App) -> ShareOptions {
        ShareOptions::live(
            ShareOptions::LIVE_HEIGHTS[self.quality.read(cx).selected().min(5)],
            self.cursor,
            ShareOptions::LIVE_RATES[self.rate.read(cx).selected().min(2)],
        )
    }

    pub fn source(&self) -> Option<&CaptureSource> {
        self.source.as_ref()
    }
    pub fn sound(&self) -> bool {
        self.sound
    }
    pub fn is_live(&self) -> bool {
        self.sharing.is_some() || self.starting
    }
    pub fn picker(&self) -> Option<&Entity<CapturePicker>> {
        self.picking.as_ref().map(|p| &p.view)
    }
    pub fn preview(&self) -> &Entity<PictureView> {
        &self.preview
    }
    pub fn quality_list(&self) -> &Entity<Dropdown> {
        &self.quality
    }
    pub fn rate_list(&self) -> &Entity<Dropdown> {
        &self.rate
    }
    /// The focus handles of Choose source, Go Live, Pause and Stop sharing.
    pub fn handles(&self) -> [&FocusHandle; 4] {
        [
            &self.choose,
            &self.start,
            &self.pause_button,
            &self.stop_button,
        ]
    }

    pub fn set_sound(&mut self, on: bool, cx: &mut Context<Self>) {
        if !self.is_live() {
            self.sound = on;
            cx.notify();
        }
    }

    pub fn set_cursor(&mut self, on: bool, cx: &mut Context<Self>) {
        if !self.is_live() && self.cursor != on {
            self.cursor = on;
            self.start_preview(cx);
        }
    }

    /// Asks for a moving local preview of the chosen source, which replaces an earlier one.
    /// Nothing leaves the computer.
    fn start_preview(&mut self, cx: &mut Context<Self>) {
        if let Some(source) = self.source.clone().filter(|_| !self.is_live()) {
            let command = CallCmd::Preview {
                source,
                options: self.options(cx),
            };
            self.previewing |= self.center.update(cx, |center, _| center.send(command));
        }
        cx.notify();
    }

    fn drop_preview(&mut self, cx: &mut Context<Self>) {
        self.has_preview = false;
        self.preview.update(cx, |preview, cx| preview.set(None, cx));
    }

    /// Opens the picker over the window, which lists the sources.
    pub fn choose_source(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_live() || self.picking.is_some() || !self.available(cx) {
            return;
        }
        let center = self.center.clone();
        let view = cx.new(|cx| CapturePicker::new(center, window, cx));
        let subscription =
            cx.subscribe_in(&view, window, |this, _, event: &PickerEvent, window, cx| {
                this.picking = None;
                match event {
                    PickerEvent::Chosen(source) => this.chosen(source.clone(), window, cx),
                    PickerEvent::Cancelled => window.focus(&this.choose, cx),
                }
                cx.notify();
            });
        self.picking = Some(Picking {
            view,
            _subscription: subscription,
        });
        cx.notify();
    }

    /// Takes a source without starting anything. System sound goes off for a new source.
    pub fn chosen(&mut self, source: CaptureSource, window: &mut Window, cx: &mut Context<Self>) {
        if self.is_live() {
            return;
        }
        if self.source.as_ref().map(key) != Some(key(&source)) {
            self.sound = false;
            self.drop_preview(cx);
        }
        if let Some(old) = self.still.take() {
            cx.drop_image(old, Some(window));
        }
        self.still_failed = false;
        self.message = None;
        self.previewed = false;
        self.refusal = None;
        // The system's chooser has no still to give: the preview is the first picture.
        let still = (!source.is_chooser()).then(|| CallCmd::Thumbnail {
            source: source.clone(),
            max: STILL,
        });
        self.source = Some(source);
        if let Some(command) = still {
            self.center.update(cx, |center, _| center.send(command));
        }
        self.start_preview(cx);
        window.focus(&self.start, cx);
    }

    /// The Go Live click: the only thing that starts sharing.
    pub fn go_live(&mut self, cx: &mut Context<Self>) {
        if self.is_live() || self.picking.is_some() || self.blocked(cx).is_some() || self.unchosen()
        {
            return;
        }
        let Some(source) = self.source.clone() else {
            return;
        };
        let command = CallCmd::GoLive {
            source,
            options: self.options(cx),
            sound: self.sound,
        };
        if self.center.update(cx, |center, _| center.send(command)) {
            self.starting = true;
            self.message = None;
            self.has_picture = false;
            cx.notify();
        }
    }

    /// The system's chooser has not yet given a picture, so there is nothing to go live with.
    fn unchosen(&self) -> bool {
        !self.has_preview && self.source.as_ref().is_some_and(CaptureSource::is_chooser)
    }

    /// Forgets a chooser source whose preview ended: it was refused, or stopped from the
    /// desktop. Choosing again asks again.
    fn follow_choice(&mut self, cx: &mut Context<Self>) {
        let Some(source) = self.source.as_ref().filter(|s| s.is_chooser()) else {
            return;
        };
        if self.is_live() {
            return;
        }
        if self.snapshot(cx).previewing.as_ref().map(key) == Some(key(source)) {
            self.previewed = true;
        } else if std::mem::take(&mut self.previewed) {
            self.source = None;
            self.previewing = false;
            self.message = self.refusal.take();
            self.drop_preview(cx);
        }
    }

    /// Pause or Resume, once until the engine reports the new state.
    pub fn toggle_pause(&mut self, cx: &mut Context<Self>) {
        let Some(phase) = self.sharing.as_ref().map(|s| s.phase) else {
            return;
        };
        if phase == StreamPhase::Starting || self.pausing.is_some() {
            return;
        }
        let command = CallCmd::PauseStream(phase != StreamPhase::Paused);
        if self.center.update(cx, |center, _| center.send(command)) {
            self.pausing = Some(phase);
            cx.notify();
        }
    }

    /// Stops sharing if it was started or is starting. Safe to call more than once; also
    /// runs when the view is released, so closing the window never leaves a stream on.
    pub fn shutdown(&mut self, cx: &mut App) {
        if self.sharing.take().is_some() || std::mem::take(&mut self.starting) {
            self.center
                .update(cx, |center, _| center.send(CallCmd::StopStream));
        }
        // Still ours if the share was never seen to start: nobody would see it run.
        if std::mem::take(&mut self.previewing) {
            self.center
                .update(cx, |center, _| center.send(CallCmd::StopPreview));
        }
    }

    /// Stop sharing, or dismiss the window before starting.
    pub fn close(&mut self, cx: &mut Context<Self>) {
        self.shutdown(cx);
        self.preview.update(cx, |preview, cx| preview.set(None, cx));
        cx.emit(GoLiveEvent::Close);
    }

    fn heard(&mut self, event: &CallCenterEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            CallCenterEvent::Changed => {
                self.follow_choice(cx);
                self.sync(cx);
            }
            CallCenterEvent::SharedPicture => {
                let center = self.center.read(cx);
                // Outside a share, only the chosen source's own preview is shown.
                let shown = center.snapshot().previewing.as_ref().map(key);
                if !self.is_live() && (shown.is_none() || shown != self.source.as_ref().map(key)) {
                    return;
                }
                let picture = center.shared_picture().cloned();
                self.preview
                    .update(cx, |preview, cx| preview.set(picture, cx));
                if !self.has_picture && self.sharing.is_some() {
                    self.has_picture = true;
                    cx.notify();
                }
                if !self.has_preview && !self.is_live() {
                    self.has_preview = true;
                    cx.notify();
                }
            }
            CallCenterEvent::Thumbnail { source, picture }
                if self.source.as_ref().map(key) == Some(key(source)) =>
            {
                match picture.as_ref().and_then(picture::render_image) {
                    Some(image) => {
                        // A later, smaller picker thumbnail does not replace the still.
                        if self
                            .still
                            .as_ref()
                            .is_none_or(|old| image.size(0).width >= old.size(0).width)
                            && let Some(old) = self.still.replace(image)
                        {
                            cx.drop_image(old, Some(window));
                        }
                        self.still_failed = false;
                    }
                    None => self.still_failed = self.still.is_none(),
                }
                cx.notify();
            }
            CallCenterEvent::Failed(text) if self.starting => {
                self.starting = false;
                self.message = Some(text.to_string().into());
                cx.notify();
            }
            CallCenterEvent::Failed(text) if self.previewed && !self.is_live() => {
                self.refusal = Some(text.to_string().into());
            }
            _ => {}
        }
    }

    /// Takes our own stream's state from the latest snapshot.
    fn sync(&mut self, cx: &mut Context<Self>) {
        if !self.available(cx) {
            // The engine is gone; there is nobody to tell.
            let was = self.is_live();
            self.starting = false;
            self.sharing = None;
            self.pausing = None;
            self.previewing = false;
            self.has_preview = false;
            if was {
                self.ended(cx);
            }
            cx.notify();
            return;
        }
        let next = self.snapshot(cx).sharing.clone();
        if next == self.sharing {
            // The call itself may have changed, which decides whether Go Live is enabled.
            cx.notify();
            return;
        }
        if let Some(state) = &next {
            self.starting = false;
            // Going live ended the preview.
            self.previewing = false;
            self.has_preview = false;
            // A window opened again learns from the engine what it is sharing.
            if self.source.is_none() {
                self.source = state.source.clone();
                self.sound = state.sound;
            }
            if self.pausing.is_some_and(|asked| asked != state.phase) {
                self.pausing = None;
            }
            let picture = self.center.read(cx).shared_picture().cloned();
            self.has_picture = picture.is_some();
            self.preview
                .update(cx, |preview, cx| preview.set(picture, cx));
        }
        let had = self.sharing.is_some();
        self.sharing = next;
        if had && self.sharing.is_none() {
            self.pausing = None;
            self.ended(cx);
        }
        cx.notify();
    }

    fn ended(&mut self, cx: &mut Context<Self>) {
        self.has_picture = false;
        self.message = Some("Stream ended.".into());
        self.preview.update(cx, |preview, cx| preview.set(None, cx));
        cx.emit(GoLiveEvent::Ended);
    }

    fn status(&self) -> SharedString {
        let Some(state) = &self.sharing else {
            return "Connecting…".into();
        };
        match state.phase {
            StreamPhase::Resuming => "Reconnecting…",
            StreamPhase::Starting => "Connecting…",
            StreamPhase::Paused => "Sharing paused",
            StreamPhase::Live if state.viewers.is_empty() => "Waiting for viewers",
            StreamPhase::Live if !self.has_picture => "Starting video…",
            StreamPhase::Live if state.sound => "Sharing screen and audio",
            StreamPhase::Live if self.sound => "Sharing screen · Audio muted",
            StreamPhase::Live => "Sharing screen",
        }
        .into()
    }

    fn badge(&self) -> (&'static str, bool) {
        match self.sharing.as_ref().map(|s| s.phase) {
            Some(StreamPhase::Starting) => ("STARTING", false),
            Some(StreamPhase::Paused) => ("PAUSED", false),
            Some(_) => ("LIVE", true),
            None if self.starting => ("STARTING", false),
            None => ("PREVIEW", false),
        }
    }

    /// "Window “Notepad”": what is being, or would be, shared.
    pub fn subject(&self) -> SharedString {
        match &self.source {
            Some(source) if source.is_chooser() => {
                format!("the chosen {}", source.detail.to_lowercase()).into()
            }
            Some(source) => format!("{} “{}”", common::kind_word(source), source.title).into(),
            // Only the engine knows what another window started.
            None => "a source chosen earlier".into(),
        }
    }

    fn caption(&self) -> SharedString {
        match &self.source {
            // Its title asks to choose, which by now has happened.
            Some(source) if source.is_chooser() => source.detail.to_string().into(),
            Some(source) => source.title.to_string().into(),
            None if self.is_live() => "Your stream".into(),
            None => "Choose a source".into(),
        }
    }

    /// The line across the foot of the picture that says plainly what leaves the computer.
    fn banner(&self) -> Option<(SharedString, bool)> {
        if let Some(state) = &self.sharing {
            let paused = state.phase == StreamPhase::Paused;
            let verb = if paused { "Paused" } else { "Sharing" };
            Some((format!("{verb}: {}", self.subject()).into(), !paused))
        } else if self.starting {
            Some((
                format!("Starting to share {}…", self.subject()).into(),
                false,
            ))
        } else {
            self.source
                .as_ref()
                .filter(|_| !self.unchosen())
                .map(|_| (format!("Not shared yet · {}", self.subject()).into(), false))
        }
    }

    fn stage(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let live = self.is_live();
        let moving = !live && self.has_preview;
        let still = (!live && !moving).then(|| self.still.clone()).flatten();
        let note: Option<SharedString> = if live {
            match self.sharing.as_ref().map(|s| s.phase) {
                Some(StreamPhase::Paused) => Some("Stream paused".into()),
                Some(StreamPhase::Resuming) => Some("Reconnecting…".into()),
                _ if !self.has_picture => Some("Starting video…".into()),
                _ => None,
            }
        } else if let Some(message) = &self.message {
            Some(message.clone())
        } else if let Some(reason) = self.blocked(cx) {
            Some(reason.into())
        } else if self.source.is_none() {
            Some("Choose a window or screen.".into())
        } else if self.unchosen() {
            Some("Waiting for your choice…".into())
        } else if self.still.is_none() && !moving {
            Some(if self.still_failed {
                "No preview for this source.".into()
            } else {
                "Loading preview…".into()
            })
        } else {
            None
        };
        let banner = self.banner();
        div()
            .id("go-live-stage")
            .relative()
            .flex_1()
            .min_h_0()
            .bg(common::stage_color())
            .when(live || moving, |this| this.child(self.preview.clone()))
            .children(still.map(|image| {
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        let size = image.size(0);
                        let target = picture::contain(
                            bounds,
                            size.width.0.max(0) as u32,
                            size.height.0.max(0) as u32,
                        );
                        let _ =
                            window.paint_image(bounds, target, Corners::default(), image, 0, false);
                    },
                )
                .size_full()
            }))
            .children(note.map(common::overlay))
            .children(banner.map(|(text, on_air)| {
                let c = theme(cx).colors;
                div()
                    .id("go-live-banner")
                    .role(Role::Status)
                    .aria_label(text.clone())
                    .absolute()
                    .left(px(10.))
                    .bottom(px(10.))
                    .max_w(px(560.))
                    .flex()
                    .items_center()
                    .gap(px(7.))
                    .px(px(9.))
                    .py(px(4.))
                    .rounded(px(4.))
                    .bg(if on_air {
                        c.danger
                    } else {
                        rgba(0x000000C8).into()
                    })
                    .text_color(if on_air { c.base } else { rgb(0xE8E9F1).into() })
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(div().min_w_0().truncate().child(text))
            }))
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let bar = common::control_bar(cx);
        if self.is_live() {
            let phase = self.sharing.as_ref().map(|s| s.phase);
            let paused = phase == Some(StreamPhase::Paused);
            let can_pause =
                phase.is_some_and(|p| p != StreamPhase::Starting) && self.pausing.is_none();
            return bar
                .child(
                    div()
                        .id("go-live-progress")
                        .role(Role::Status)
                        .aria_label(self.status())
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .px(px(2.))
                        .text_color(c.faint)
                        .child(self.status()),
                )
                .child(
                    Button::new("go-live-pause", if paused { "Resume" } else { "Pause" })
                        .height(px(30.))
                        .padding_x(px(12.))
                        .disabled(!can_pause)
                        .focus_handle(&self.pause_button)
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_pause(cx))),
                )
                .child(
                    Button::new("go-live-stop", "Stop sharing")
                        .height(px(30.))
                        .padding_x(px(12.))
                        .color(c.danger)
                        .focus_handle(&self.stop_button)
                        .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                );
        }
        let available = self.available(cx);
        let ready = self.source.is_some() && self.blocked(cx).is_none() && !self.unchosen();
        let weak = cx.weak_entity();
        let sound = Checkbox::new("go-live-sound", "All other apps’ audio", self.sound)
            .disabled(!available)
            .on_change(move |on, _, cx| {
                let _ = weak.update(cx, |this, cx| this.set_sound(on, cx));
            });
        let weak = cx.weak_entity();
        let cursor = Checkbox::new("go-live-cursor", "Show cursor", self.cursor)
            .disabled(!available)
            .on_change(move |on, _, cx| {
                let _ = weak.update(cx, |this, cx| this.set_cursor(on, cx));
            });
        bar.child(self.quality.clone())
            .child(self.rate.clone())
            .child(div().ml(px(4.)).child(sound))
            .child(div().ml(px(4.)).child(cursor))
            .child(div().flex_1())
            .child(
                Button::new(
                    "go-live-choose",
                    if self.source.is_some() {
                        "Change source"
                    } else {
                        "Choose source"
                    },
                )
                .height(px(30.))
                .padding_x(px(12.))
                .disabled(!available)
                .focus_handle(&self.choose)
                .on_click(cx.listener(|this, _, window, cx| this.choose_source(window, cx))),
            )
            .child(
                Button::new("go-live-start", "Go Live")
                    .primary()
                    .width(px(84.))
                    .height(px(30.))
                    .disabled(!ready)
                    .focus_handle(&self.start)
                    .on_click(cx.listener(|this, _, _, cx| this.go_live(cx))),
            )
    }
}

impl Render for GoLiveView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let root = div()
            .id("go-live")
            .role(Role::Group)
            .aria_label("Go Live")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink);
        if let Some(picking) = &self.picking {
            return root.child(picking.view.clone());
        }
        let (label, on_air) = self.badge();
        let viewers = self.sharing.as_ref().map(|s| {
            (
                common::viewer_count(s.viewers.len()),
                common::viewer_names(&s.viewers, &self.names),
            )
        });
        let pinned = self.pinned;
        root.on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
            if event.keystroke.key == "escape" && !event.keystroke.modifiers.modified() {
                cx.stop_propagation();
                this.close(cx);
            }
        }))
        .child(
            common::info_bar(cx)
                .child(common::badge(label, on_air, cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(self.caption()),
                )
                .children(viewers.map(|(count, names)| {
                    div()
                        .id("go-live-viewers")
                        .flex_none()
                        .text_size(px(12.))
                        .text_color(c.faint)
                        .child(count)
                        .when_some(names, |this, names| this.tooltip(crate::ui::tooltip(names)))
                }))
                .children((!frame::is_wayland(cx)).then(|| {
                    Button::glyph(
                        "go-live-pin",
                        if pinned { "\u{e77a}" } else { "\u{e718}" },
                        if pinned { "Unpin" } else { "Keep on top" },
                    )
                    .toggled(pinned)
                    .color(if pinned { c.accent } else { c.ink })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.pinned = !this.pinned;
                        frame::set_topmost(window, this.pinned);
                        cx.notify();
                    }))
                })),
        )
        .child(self.stage(cx))
        .child(self.controls(cx))
    }
}
