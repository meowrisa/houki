//! Plays video attachments, embeds and GIF videos.
//! The engine is behind [`Playback`]; this view never opens an audio
//! device and never polls: it moves only when the engine says something changed.

use super::{
    PictureView,
    common::{self, clock},
    loader::{Loaded, Loader, Location, MediaItem, load_local, openable},
};
use crate::{
    messages::parts::MediaKind,
    theme::theme,
    ui::{Button, Slider},
};
use aaacord_state::Settings;
use aaacord_types::media::Picture;
use gpui::{
    App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle, Focusable,
    InteractiveElement as _, IntoElement, KeyDownEvent, ObjectFit, ParentElement as _, Render,
    Role, SharedString, StatefulInteractiveElement as _, Styled as _, StyledImage as _,
    Subscription, Task, Window, anchored, canvas, deferred, div, img, point,
    prelude::FluentBuilder as _, px, rgb,
};
use std::{path::Path, rc::Rc, sync::Arc, time::Duration};

/// Engine changes without the view being drawn before decoding is suspended: about a
/// second of video that nobody saw.
const UNSEEN_LIMIT: u32 = 30;
const STEP: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct OpenOptions {
    pub looping: bool,
    pub muted: bool,
    /// 0.0 to 1.0.
    pub volume: f32,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct PlaybackStatus {
    /// The first frame has been decoded.
    pub ready: bool,
    pub playing: bool,
    /// Opening or seeking.
    pub buffering: bool,
    /// Stopped on the last frame; `play` starts over.
    pub ended: bool,
    pub has_audio: bool,
    pub duration: Option<Duration>,
    pub position: Duration,
    /// Text safe to show: it must not name a file.
    pub error: Option<SharedString>,
}

/// Called by the engine, from any thread, when the status or picture has changed.
pub type Changed = Arc<dyn Fn() + Send + Sync>;

/// One media engine, shaped like `aaacord_video::Player`. Dropping it releases
/// everything. No call may block.
pub trait Playback {
    /// Opens a local file, paused. Called once, before anything else.
    fn open(
        &mut self,
        path: &Path,
        options: OpenOptions,
        changed: Changed,
    ) -> Result<(), SharedString>;
    fn play(&mut self);
    fn pause(&mut self);
    fn seek(&mut self, to: Duration);
    fn set_looping(&mut self, looping: bool);
    fn set_volume(&mut self, volume: f32);
    fn set_muted(&mut self, muted: bool);
    /// While not visible nothing is decoded and the position holds.
    fn set_visible(&mut self, visible: bool);
    fn status(&self) -> PlaybackStatus;
    /// The newest picture not yet taken.
    fn take_picture(&mut self) -> Option<Picture>;
}

/// Makes a fresh engine for one player view.
pub type Engine = Rc<dyn Fn() -> Box<dyn Playback>>;

#[derive(Clone)]
pub struct PlayerSetup {
    pub engine: Option<Engine>,
    pub loader: Loader,
    /// GIF videos may start by themselves: see [`gif_autoplays`].
    pub autoplay_gifs: bool,
    /// `Settings::images`: when off, media is neither shown nor opened.
    pub shown: bool,
    /// The spoiler was already revealed, or `Settings::reveal_all_spoilers` is on.
    pub revealed: bool,
}

impl PlayerSetup {
    pub fn new(engine: Option<Engine>, loader: Loader, settings: &Settings, live: bool) -> Self {
        Self {
            engine,
            loader,
            autoplay_gifs: gif_autoplays(settings, live),
            shown: settings.images,
            revealed: settings.reveal_all_spoilers,
        }
    }
}

/// The C# gate for GIF videos that start by themselves.
pub fn gif_autoplays(settings: &Settings, live: bool) -> bool {
    live && settings.images && settings.remote_images && !settings.low_data
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlayerEvent {
    /// The user revealed this spoiler; the host should remember it.
    Revealed(SharedString),
}

pub struct MediaPlayer {
    item: MediaItem,
    setup: PlayerSetup,
    engine: Option<Box<dyn Playback>>,
    picture: Entity<PictureView>,
    status: PlaybackStatus,
    failure: Option<SharedString>,
    poster: Option<Loaded>,
    covered: bool,
    volume: f32,
    muted: bool,
    looping: bool,
    fullscreen: bool,
    /// The window was made full screen for this view and should be restored.
    took_window: bool,
    /// A GIF waits for its first paint before starting.
    autoplay: bool,
    host_visible: bool,
    window_visible: bool,
    engine_visible: bool,
    unseen: u32,
    /// A remote file on its way.
    fetching: Option<Task<()>>,
    listener: Option<Task<()>>,
    poster_task: Option<Task<()>>,
    focus: FocusHandle,
    play_button: FocusHandle,
    mute_button: FocusHandle,
    loop_button: FocusHandle,
    full_button: FocusHandle,
    _visibility: Subscription,
}

impl EventEmitter<PlayerEvent> for MediaPlayer {}

impl Focusable for MediaPlayer {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MediaPlayer {
    /// Nothing is opened or fetched here except a visible poster. A GIF video that may
    /// autoplay starts, muted, the first time it is drawn.
    pub fn new(
        item: MediaItem,
        setup: PlayerSetup,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let gif = item.kind == MediaKind::GifVideo;
        let covered = item.is_spoiler() && !setup.revealed;
        let picture = cx.new(|cx| PictureView::new("Video", window, cx));
        let visibility = {
            let weak = cx.weak_entity();
            window.observe_window_visibility(move |visibility, _, cx| {
                let _ = weak.update(cx, |this, cx| {
                    this.window_visible = visibility.is_visible();
                    this.apply_visibility();
                    if this.window_visible {
                        cx.notify();
                    }
                });
            })
        };
        let autoplay = gif && setup.autoplay_gifs && setup.shown && !covered;
        let mut player = Self {
            item,
            engine: None,
            picture,
            status: PlaybackStatus::default(),
            failure: None,
            poster: None,
            covered,
            volume: 1.,
            muted: gif,
            looping: gif,
            fullscreen: false,
            took_window: false,
            autoplay,
            host_visible: true,
            window_visible: window.is_visible(),
            engine_visible: true,
            unseen: 0,
            fetching: None,
            listener: None,
            poster_task: None,
            focus: cx.focus_handle(),
            play_button: cx.focus_handle(),
            mute_button: cx.focus_handle(),
            loop_button: cx.focus_handle(),
            full_button: cx.focus_handle(),
            setup,
            _visibility: visibility,
        };
        cx.on_release(|this: &mut Self, cx| {
            if let Some(poster) = this.poster.take()
                && this.item.ready.is_none()
            {
                cx.drop_image(poster.image, None);
            }
        })
        .detach();
        player.load_poster(cx);
        player
    }

    pub fn item(&self) -> &MediaItem {
        &self.item
    }
    pub fn covered(&self) -> bool {
        self.covered
    }
    pub fn status(&self) -> &PlaybackStatus {
        &self.status
    }
    pub fn is_open(&self) -> bool {
        self.engine.is_some()
    }
    pub fn muted(&self) -> bool {
        self.muted
    }
    pub fn looping(&self) -> bool {
        self.looping
    }
    pub fn volume(&self) -> f32 {
        self.volume
    }
    pub fn fullscreen(&self) -> bool {
        self.fullscreen
    }
    pub fn picture(&self) -> &Entity<PictureView> {
        &self.picture
    }
    /// The focus handles of Play, Mute, Loop and Full screen.
    pub fn handles(&self) -> [&FocusHandle; 4] {
        [
            &self.play_button,
            &self.mute_button,
            &self.loop_button,
            &self.full_button,
        ]
    }

    #[cfg(test)]
    pub(crate) fn focus_handle_for_tests(&self) -> FocusHandle {
        self.focus.clone()
    }

    /// The reason playing is impossible, if it is.
    pub fn unplayable(&self) -> Option<SharedString> {
        let reason = if self.failure.is_some() {
            return self.failure.clone();
        } else if self.setup.engine.is_none() {
            "Video playback is not available."
        } else {
            match &self.item.location {
                Location::Local(path) if openable(path) => return None,
                Location::Remote(_) if self.setup.loader.is_some() => return None,
                Location::Remote(_) => "Not downloaded.",
                _ => "Video unavailable.",
            }
        };
        Some(reason.into())
    }

    /// Shows a spoiler and, as C# does, starts it.
    pub fn reveal(&mut self, cx: &mut Context<Self>) {
        if !self.covered {
            return;
        }
        self.covered = false;
        cx.emit(PlayerEvent::Revealed(self.item.key.clone()));
        self.load_poster(cx);
        self.play(cx);
        cx.notify();
    }

    pub fn play(&mut self, cx: &mut Context<Self>) {
        if self.covered || !self.setup.shown || self.fetching.is_some() {
            return;
        }
        self.autoplay = false;
        self.unseen = 0;
        if let Some(engine) = &mut self.engine {
            engine.play();
            self.status = engine.status();
            self.apply_visibility();
            cx.notify();
            return;
        }
        if self.unplayable().is_some() {
            cx.notify();
            return;
        }
        match self.item.location.clone() {
            Location::Local(path) => self.open(&path, cx),
            Location::Remote(address) => {
                let Some(loader) = self.setup.loader.clone() else {
                    return;
                };
                let file = loader.file(&address, cx);
                self.fetching = Some(cx.spawn(async move |this, cx| {
                    let file = file.await;
                    let _ = this.update(cx, |this, cx| {
                        this.fetching = None;
                        match file {
                            Some(path) => this.open(&path, cx),
                            None => this.failure = Some("Video unavailable.".into()),
                        }
                        cx.notify();
                    });
                }));
                cx.notify();
            }
            Location::Missing => {}
        }
    }

    fn open(&mut self, path: &Path, cx: &mut Context<Self>) {
        let Some(factory) = self.setup.engine.clone() else {
            return;
        };
        // One wake is enough however many changes are waiting.
        let (send, mut wake) = tokio::sync::mpsc::channel::<()>(1);
        let changed: Changed = Arc::new(move || {
            let _ = send.try_send(());
        });
        let mut engine = factory();
        let options = OpenOptions {
            looping: self.looping,
            muted: self.muted,
            volume: self.volume,
        };
        if let Err(error) = engine.open(path, options, changed) {
            self.failure = Some(error);
            cx.notify();
            return;
        }
        self.engine_visible = self.host_visible && self.window_visible;
        engine.set_visible(self.engine_visible);
        engine.play();
        self.status = engine.status();
        self.engine = Some(engine);
        self.listener = Some(cx.spawn(async move |this, cx| {
            while wake.recv().await.is_some() {
                if this.update(cx, |this, cx| this.changed(cx)).is_err() {
                    break;
                }
            }
        }));
        cx.notify();
    }

    fn changed(&mut self, cx: &mut Context<Self>) {
        let Some(engine) = &mut self.engine else {
            return;
        };
        let status = engine.status();
        if let Some(picture) = engine.take_picture() {
            self.picture
                .update(cx, |view, cx| view.set(Some(picture), cx));
        }
        if let Some(error) = status.error.clone() {
            self.failure = Some(error);
            self.engine = None;
            self.picture.update(cx, |view, cx| view.set(None, cx));
        } else if status.playing && self.engine_visible {
            self.unseen += 1;
            if self.unseen > UNSEEN_LIMIT {
                // Scrolled away, or otherwise not drawn.
                self.engine_visible = false;
                if let Some(engine) = &mut self.engine {
                    engine.set_visible(false);
                }
            }
        }
        if status != self.status {
            self.status = status;
            cx.notify();
        }
    }

    /// Called from paint: the view really is on screen.
    fn painted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.unseen = 0;
        if !self.engine_visible {
            self.apply_visibility();
        }
        if self.autoplay && self.window_visible && self.host_visible {
            self.autoplay = false;
            cx.defer_in(window, |this, _, cx| this.play(cx));
        }
    }

    fn apply_visibility(&mut self) {
        let visible = self.host_visible && self.window_visible;
        if visible == self.engine_visible {
            return;
        }
        self.engine_visible = visible;
        self.unseen = 0;
        if let Some(engine) = &mut self.engine {
            engine.set_visible(visible);
        }
    }

    /// The host says whether the view is on screen (a hidden tab, a closed pane).
    pub fn set_visible(&mut self, visible: bool, cx: &mut Context<Self>) {
        if visible == self.host_visible {
            return;
        }
        self.host_visible = visible;
        self.apply_visibility();
        cx.notify();
    }

    pub fn pause(&mut self, cx: &mut Context<Self>) {
        self.autoplay = false;
        // A download still on its way must not start playing when it arrives.
        if self.fetching.take().is_some() {
            cx.notify();
        }
        if let Some(engine) = &mut self.engine {
            engine.pause();
            self.status = engine.status();
            cx.notify();
        }
    }

    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        if self.covered {
            self.reveal(cx);
        } else if self.engine.is_some() && self.status.playing && !self.status.ended {
            self.pause(cx);
        } else {
            self.play(cx);
        }
    }

    pub fn seek(&mut self, to: Duration, cx: &mut Context<Self>) {
        if let Some(engine) = &mut self.engine {
            let to = self.status.duration.map_or(to, |d| to.min(d));
            engine.seek(to);
            self.status = engine.status();
            cx.notify();
        }
    }

    fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let at = self.status.position;
        self.seek(
            if forward {
                at.saturating_add(STEP)
            } else {
                at.saturating_sub(STEP)
            },
            cx,
        );
    }

    /// Raising the volume also unmutes.
    pub fn set_volume(&mut self, volume: f32, cx: &mut Context<Self>) {
        let volume = if volume.is_finite() {
            volume.clamp(0., 1.)
        } else {
            0.
        };
        self.volume = volume;
        if let Some(engine) = &mut self.engine {
            engine.set_volume(volume);
        }
        if volume > 0. && self.muted {
            self.toggle_mute(cx);
        }
        cx.notify();
    }

    pub fn toggle_mute(&mut self, cx: &mut Context<Self>) {
        self.muted = !self.muted;
        if let Some(engine) = &mut self.engine {
            engine.set_muted(self.muted);
        }
        cx.notify();
    }

    pub fn toggle_loop(&mut self, cx: &mut Context<Self>) {
        self.looping = !self.looping;
        if let Some(engine) = &mut self.engine {
            engine.set_looping(self.looping);
        }
        cx.notify();
    }

    pub fn toggle_fullscreen(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.covered {
            return;
        }
        self.fullscreen = !self.fullscreen;
        if self.fullscreen {
            self.took_window = !window.is_fullscreen();
            if self.took_window {
                window.toggle_fullscreen();
            }
            window.focus(&self.focus, cx);
        } else if std::mem::take(&mut self.took_window) {
            window.toggle_fullscreen();
        }
        cx.notify();
    }

    fn load_poster(&mut self, cx: &mut Context<Self>) {
        if self.covered || !self.setup.shown || self.poster.is_some() {
            return;
        }
        if let Some(ready) = &self.item.ready {
            self.poster = Some(ready.clone());
            return;
        }
        let task = match self.item.poster.clone() {
            Location::Local(path) => load_local(path, cx),
            Location::Remote(address) => match &self.setup.loader {
                Some(loader) => loader.picture(&address, cx),
                None => return,
            },
            Location::Missing => return,
        };
        self.poster_task = Some(cx.spawn(async move |this, cx| {
            let loaded = task.await;
            let _ = this.update(cx, |this, cx| {
                this.poster = loaded;
                cx.notify();
            });
        }));
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            // A focused button handles these itself.
            "space" | "enter" if !self.focus.is_focused(window) => return,
            "space" | "enter" | "k" => self.toggle(cx),
            "left" => self.step(false, cx),
            "right" => self.step(true, cx),
            "up" => self.set_volume(self.volume + 0.1, cx),
            "down" => self.set_volume(self.volume - 0.1, cx),
            "home" => self.seek(Duration::ZERO, cx),
            "end" => self.seek(self.status.duration.unwrap_or(self.status.position), cx),
            "m" => self.toggle_mute(cx),
            "l" => self.toggle_loop(cx),
            "f" | "f11" => self.toggle_fullscreen(window, cx),
            "escape" if self.fullscreen => self.toggle_fullscreen(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// What the stage says instead of, or over, the picture.
    fn note(&self) -> Option<SharedString> {
        if let Some(reason) = &self.failure {
            return Some(reason.clone());
        }
        if self.engine.is_none() && self.fetching.is_none() {
            return self.unplayable();
        }
        if self.fetching.is_some() || (self.engine.is_some() && !self.status.ready) {
            return Some("Loading video…".into());
        }
        None
    }

    fn stage(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let gif = self.item.kind == MediaKind::GifVideo;
        let weak = cx.weak_entity();
        let started = self.engine.is_some() && self.status.ready;
        let note = self.note();
        let offer = self.engine.is_none() && self.fetching.is_none() && self.unplayable().is_none();
        div()
            .id("player-stage")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .bg(common::stage_color())
            .text_color(rgb(0xE8E9F1))
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                window.focus(&this.focus, cx);
                if event.click_count() == 2 {
                    this.toggle_fullscreen(window, cx);
                }
                this.toggle(cx);
            }))
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, cx| {
                        if window.content_mask().bounds.intersects(&bounds) {
                            let _ = weak.update(cx, |this, cx| this.painted(window, cx));
                        }
                    },
                )
                .absolute()
                .size_full(),
            )
            .when(started, |this| this.child(self.picture.clone()))
            .when(!started, |this| {
                this.children(self.poster.as_ref().map(|poster| {
                    img(poster.image.clone())
                        .absolute()
                        .size_full()
                        .object_fit(ObjectFit::Contain)
                }))
            })
            .children(note.map(|note| {
                div()
                    .id("player-note")
                    .role(Role::Status)
                    .aria_label(note.clone())
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(note)
            }))
            .when(offer, |this| {
                let label = if gif {
                    "▶   Play GIF"
                } else {
                    "▶   Play video"
                };
                this.child(
                    div()
                        .absolute()
                        .inset_0()
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(
                            Button::new("player-offer", label)
                                .padding_x(px(14.))
                                .height(px(30.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    cx.stop_propagation();
                                    this.play(cx);
                                })),
                        ),
                )
            })
            .when(gif, |this| {
                this.child(
                    div()
                        .absolute()
                        .left(px(6.))
                        .bottom(px(6.))
                        .px(px(5.))
                        .rounded(px(3.))
                        .bg(c.bar)
                        .text_color(c.ink)
                        .text_size(px(10.))
                        .child("GIF"),
                )
            })
    }

    fn controls(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let weak = cx.weak_entity();
        let volume_weak = weak.clone();
        let open = self.engine.is_some();
        let playing = open && self.status.playing && !self.status.ended;
        let duration = self.status.duration.unwrap_or_default();
        let position = self.status.position;
        let time = match self.status.duration {
            Some(total) => format!("{} / {}", clock(position), clock(total)),
            None => clock(position),
        };
        let can_play = self.unplayable().is_none();
        let silent = self.muted || self.volume == 0.;
        let (label, glyph) = if playing {
            ("Pause", "\u{e769}")
        } else if self.status.ended {
            ("Replay", "\u{e72c}")
        } else {
            ("Play", "\u{e768}")
        };
        div()
            .flex()
            .flex_none()
            .flex_wrap()
            .items_center()
            .gap(px(4.))
            .px(px(4.))
            .py(px(2.))
            .bg(c.bar)
            .text_color(c.ink)
            .child(
                Button::glyph("player-play", glyph, label)
                    .disabled(!can_play)
                    .focus_handle(&self.play_button)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle(cx))),
            )
            .child(
                Slider::new(
                    "player-seek",
                    "Seek",
                    position.as_secs_f32(),
                    0.0..=duration.as_secs_f32().max(1.),
                )
                .width(px(if self.fullscreen { 420. } else { 110. }))
                .disabled(!open || duration.is_zero())
                .on_change(move |value, _, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.seek(Duration::from_secs_f32(value.max(0.)), cx)
                    });
                }),
            )
            .child(
                div()
                    .id("player-time")
                    .flex_1()
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .child(time),
            )
            .child(
                Button::glyph(
                    "player-mute",
                    if silent { "\u{e74f}" } else { "\u{e767}" },
                    if silent { "Unmute" } else { "Mute" },
                )
                .focus_handle(&self.mute_button)
                .on_click(cx.listener(|this, _, _, cx| this.toggle_mute(cx))),
            )
            .child(
                Slider::new(
                    "player-volume",
                    "Volume",
                    if self.muted { 0. } else { self.volume * 100. },
                    0.0..=100.0,
                )
                .width(px(64.))
                .on_change(move |value, _, cx| {
                    let _ = volume_weak.update(cx, |this, cx| this.set_volume(value / 100., cx));
                }),
            )
            .child(
                Button::glyph("player-loop", "\u{e8ee}", "Loop")
                    .toggled(self.looping)
                    .color(if self.looping { c.accent } else { c.ink })
                    .focus_handle(&self.loop_button)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_loop(cx))),
            )
            .child(
                Button::glyph(
                    "player-full",
                    if self.fullscreen {
                        "\u{e73f}"
                    } else {
                        "\u{e740}"
                    },
                    if self.fullscreen {
                        "Exit full screen"
                    } else {
                        "Full screen"
                    },
                )
                .focus_handle(&self.full_button)
                .on_click(cx.listener(|this, _, window, cx| this.toggle_fullscreen(window, cx))),
            )
    }
}

impl Render for MediaPlayer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        if !self.setup.shown {
            return div().into_any_element();
        }
        // A covered video has no name, poster or controls, so nothing about it can be
        // seen or read out.
        if self.covered {
            let kind = if self.item.kind == MediaKind::GifVideo {
                "Reveal spoiler GIF"
            } else {
                "Reveal spoiler video"
            };
            return div()
                .id("player-covered")
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .bg(c.base)
                .border_1()
                .border_color(c.line)
                .child(
                    Button::new("player-reveal", kind)
                        .padding_x(px(14.))
                        .height(px(30.))
                        .focus_handle(&self.play_button)
                        .on_click(cx.listener(|this, _, _, cx| this.reveal(cx))),
                )
                .into_any_element();
        }
        let gif = self.item.kind == MediaKind::GifVideo;
        let body = div()
            .id("media-player")
            .role(Role::Group)
            .aria_label(format!(
                "{} {}",
                if gif { "GIF video" } else { "Video" },
                self.item.name
            ))
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .flex()
            .flex_col()
            .size_full()
            .child(self.stage(cx))
            // GIF videos behave like GIFs: no bar unless they fill the screen. Nor is
            // there one for something that cannot be played.
            .when(
                (!gif || self.fullscreen) && (self.engine.is_some() || self.unplayable().is_none()),
                |this| this.child(self.controls(cx)),
            );
        if !self.fullscreen {
            return body.into_any_element();
        }
        let size = window.viewport_size();
        div()
            .size_full()
            .bg(common::stage_color())
            .child(
                deferred(
                    anchored()
                        .position(point(px(0.), px(0.)))
                        .child(div().occlude().w(size.width).h(size.height).child(body)),
                )
                .with_priority(3),
            )
            .into_any_element()
    }
}
