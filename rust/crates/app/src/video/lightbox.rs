//! The picture viewer: zoom, pan, next and previous, copy and save.
//!
//! Browsing moves only between pictures that are already here (local, or handed over
//! loaded) and never onto a covered spoiler, so stepping fetches nothing. A remote
//! picture is asked of the [`MediaLoader`](super::MediaLoader) only when the viewer is
//! opened on it, or its spoiler cover is pressed.

use super::{
    common,
    loader::{Loaded, Loader, Location, MediaItem, load_local, read_bytes},
    picture::contain,
};
use crate::{theme::theme, ui::Button};
use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, Corners, EventEmitter, FocusHandle,
    Focusable, Image, ImageFormat, InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton,
    MouseDownEvent, MouseMoveEvent, ParentElement as _, Pixels, Point, Render, Role, ScrollEvent,
    SharedString, StatefulInteractiveElement as _, Styled as _, Task, Window, canvas, div, point,
    prelude::FluentBuilder as _, px, rgb, size,
};
use std::{collections::HashSet, path::PathBuf, sync::Arc};

const MIN_ZOOM: f32 = 0.05;
const MAX_ZOOM: f32 = 8.;
const STEP: f32 = 1.25;

#[derive(Clone, Default)]
pub struct LightboxOptions {
    pub loader: Loader,
    /// `Settings::reveal_all_spoilers`.
    pub reveal_all: bool,
    /// Keys the user has already revealed.
    pub revealed: HashSet<SharedString>,
    /// `Settings::hide_title`.
    pub hide_title: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LightboxEvent {
    Close,
    /// The user revealed this spoiler; the host should remember it.
    Revealed(SharedString),
}

/// What is on the stage.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LightboxState {
    Covered,
    Loading,
    Shown,
    Unavailable,
}

pub struct Lightbox {
    items: Vec<MediaItem>,
    index: usize,
    options: LightboxOptions,
    shown: Option<Loaded>,
    state: LightboxState,
    /// `None` fits the picture to the stage, never enlarging it.
    zoom: Option<f32>,
    pan: Point<Pixels>,
    drag: Option<Point<Pixels>>,
    stage: Bounds<Pixels>,
    notice: Option<SharedString>,
    task: Option<Task<()>>,
    focus: FocusHandle,
    copy_button: FocusHandle,
    save_button: FocusHandle,
    close_button: FocusHandle,
}

impl EventEmitter<LightboxEvent> for Lightbox {}

impl Focusable for Lightbox {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

fn picture(item: &MediaItem) -> bool {
    !item.is_video()
}

fn format_of(bytes: &[u8]) -> Option<ImageFormat> {
    Some(match image::guess_format(bytes).ok()? {
        image::ImageFormat::Png => ImageFormat::Png,
        image::ImageFormat::Jpeg => ImageFormat::Jpeg,
        image::ImageFormat::Gif => ImageFormat::Gif,
        image::ImageFormat::WebP => ImageFormat::Webp,
        image::ImageFormat::Bmp => ImageFormat::Bmp,
        _ => return None,
    })
}

/// A file name safe to suggest: the last component, without characters Windows refuses.
fn suggested(name: &str) -> String {
    let last = name.rsplit(['/', '\\']).next().unwrap_or("");
    let clean: String = last
        .chars()
        .filter(|c| !c.is_control() && !matches!(c, '<' | '>' | ':' | '"' | '|' | '?' | '*'))
        .collect();
    let clean = clean.trim_matches([' ', '.']);
    if clean.is_empty() {
        "image".into()
    } else {
        clean.into()
    }
}

impl Lightbox {
    /// Opens on `items[index]`. Videos in the list are ignored.
    pub fn new(
        items: Vec<MediaItem>,
        index: usize,
        options: LightboxOptions,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        cx.on_release(|this: &mut Self, cx| {
            if let Some(image) = this.take_shown() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut lightbox = Self {
            index: index.min(items.len().saturating_sub(1)),
            items,
            options,
            shown: None,
            state: LightboxState::Unavailable,
            zoom: None,
            pan: Point::default(),
            drag: None,
            stage: Bounds::default(),
            notice: None,
            task: None,
            focus,
            copy_button: cx.focus_handle(),
            save_button: cx.focus_handle(),
            close_button: cx.focus_handle(),
        };
        lightbox.load(cx);
        lightbox
    }

    pub fn state(&self) -> LightboxState {
        self.state
    }
    pub fn index(&self) -> usize {
        self.index
    }
    pub fn current(&self) -> Option<&MediaItem> {
        self.items.get(self.index)
    }
    /// The focus handles of Copy, Save original and Close.
    pub fn handles(&self) -> [&FocusHandle; 3] {
        [&self.copy_button, &self.save_button, &self.close_button]
    }

    fn covered(&self, item: &MediaItem) -> bool {
        item.is_spoiler() && !self.options.reveal_all && !self.options.revealed.contains(&item.key)
    }

    fn browsable(&self, item: &MediaItem) -> bool {
        picture(item)
            && !self.covered(item)
            && (item.ready.is_some() || matches!(item.location, Location::Local(_)))
    }

    /// The positions stepping can reach, plus the one being shown.
    fn reachable(&self) -> Vec<usize> {
        (0..self.items.len())
            .filter(|i| *i == self.index || self.browsable(&self.items[*i]))
            .collect()
    }

    /// "name   ·   2 / 5 - Houki"; names nothing when hidden or covered.
    pub fn title(&self) -> String {
        let Some(item) = self.current() else {
            return "Image - Houki".into();
        };
        let name = if self.options.hide_title || self.covered(item) {
            "Image"
        } else {
            &item.name
        };
        let reachable = self.reachable();
        match reachable.iter().position(|i| *i == self.index) {
            Some(at) if reachable.len() > 1 => {
                format!("{name}   ·   {} / {} - Houki", at + 1, reachable.len())
            }
            _ => format!("{name} - Houki"),
        }
    }

    pub fn has_others(&self) -> bool {
        self.reachable().len() > 1
    }

    pub fn step(&mut self, forward: bool, cx: &mut Context<Self>) {
        let reachable = self.reachable();
        let Some(at) = reachable.iter().position(|i| *i == self.index) else {
            return;
        };
        let count = reachable.len();
        if count < 2 {
            return;
        }
        self.index = reachable[(at + if forward { 1 } else { count - 1 }) % count];
        self.load(cx);
    }

    pub fn reveal(&mut self, cx: &mut Context<Self>) {
        let Some(item) = self.current() else {
            return;
        };
        if !self.covered(item) {
            return;
        }
        let key = item.key.clone();
        self.options.revealed.insert(key.clone());
        cx.emit(LightboxEvent::Revealed(key));
        self.load(cx);
    }

    fn take_shown(&mut self) -> Option<Arc<gpui::RenderImage>> {
        let shown = self.shown.take()?;
        // The host's own pictures are the host's to release.
        let hosts = self.items.iter().any(|i| {
            i.ready
                .as_ref()
                .is_some_and(|r| r.image.id == shown.image.id)
        });
        (!hosts).then_some(shown.image)
    }

    fn load(&mut self, cx: &mut Context<Self>) {
        if let Some(image) = self.take_shown() {
            cx.drop_image(image, None);
        }
        self.task = None;
        self.zoom = None;
        self.pan = Point::default();
        self.drag = None;
        self.notice = None;
        cx.notify();
        let Some(item) = self.current().filter(|i| picture(i)) else {
            self.state = LightboxState::Unavailable;
            return;
        };
        if self.covered(item) {
            self.state = LightboxState::Covered;
            return;
        }
        if let Some(ready) = item.ready.clone() {
            self.shown = Some(ready);
            self.state = LightboxState::Shown;
            return;
        }
        let task = match item.location.clone() {
            Location::Local(path) => load_local(path, cx),
            Location::Remote(address) => match &self.options.loader {
                Some(loader) => loader.picture(&address, cx),
                None => {
                    self.state = LightboxState::Unavailable;
                    return;
                }
            },
            Location::Missing => {
                self.state = LightboxState::Unavailable;
                return;
            }
        };
        self.state = LightboxState::Loading;
        self.task = Some(cx.spawn(async move |this, cx| {
            let loaded = task.await;
            let _ = this.update(cx, |this, cx| {
                this.state = if loaded.is_some() {
                    LightboxState::Shown
                } else {
                    LightboxState::Unavailable
                };
                this.shown = loaded;
                cx.notify();
            });
        }));
    }

    fn pixels(&self) -> Option<(u32, u32)> {
        let size = self.shown.as_ref()?.image.size(0);
        Some((size.width.0.max(1) as u32, size.height.0.max(1) as u32))
    }

    /// The scale in force: the chosen one, or what fits without enlarging.
    pub fn scale(&self) -> f32 {
        if let Some(zoom) = self.zoom {
            return zoom;
        }
        match self.pixels() {
            Some((width, height)) if self.stage.size.width > px(0.) => {
                (self.stage.size.width.as_f32() / width as f32)
                    .min(self.stage.size.height.as_f32() / height as f32)
                    .min(1.)
            }
            _ => 1.,
        }
    }

    pub fn fitted(&self) -> bool {
        self.zoom.is_none()
    }

    fn set_zoom(&mut self, zoom: Option<f32>, cx: &mut Context<Self>) {
        self.zoom = zoom.map(|z| z.clamp(MIN_ZOOM, MAX_ZOOM));
        if self.zoom.is_none() {
            self.pan = Point::default();
        }
        self.clamp_pan();
        cx.notify();
    }

    pub fn zoom_in(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(Some(self.scale() * STEP), cx);
    }
    pub fn zoom_out(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(Some(self.scale() / STEP), cx);
    }
    pub fn fit(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(None, cx);
    }
    pub fn actual_size(&mut self, cx: &mut Context<Self>) {
        self.set_zoom(Some(1.), cx);
    }

    pub fn pan(&self) -> Point<Pixels> {
        self.pan
    }

    /// Keeps the picture from being dragged past its own edges.
    fn clamp_pan(&mut self) {
        let Some((width, height)) = self.pixels() else {
            self.pan = Point::default();
            return;
        };
        let scale = self.scale();
        let room = |picture: f32, stage: Pixels| px(((picture - stage.as_f32()) / 2.).max(0.));
        let across = room(width as f32 * scale, self.stage.size.width);
        let down = room(height as f32 * scale, self.stage.size.height);
        self.pan = point(
            self.pan.x.clamp(-across, across),
            self.pan.y.clamp(-down, down),
        );
    }

    pub fn drag_by(&mut self, delta: Point<Pixels>, cx: &mut Context<Self>) {
        let before = self.pan;
        self.pan += delta;
        self.clamp_pan();
        if self.pan != before {
            cx.notify();
        }
    }

    /// Whether the original file can be copied or saved: its bytes are here.
    pub fn has_bytes(&self) -> bool {
        self.state == LightboxState::Shown
            && self.shown.as_ref().is_some_and(|s| {
                s.original.is_some()
                    || self
                        .current()
                        .is_some_and(|i| matches!(i.location, Location::Local(_)))
            })
    }

    /// The original bytes, read away from the UI thread when they are only on disk.
    fn bytes(&self, cx: &mut App) -> Task<Option<Arc<[u8]>>> {
        if let Some(original) = self.shown.as_ref().and_then(|s| s.original.clone()) {
            return Task::ready(Some(original));
        }
        match self.current().map(|i| i.location.clone()) {
            Some(Location::Local(path)) => {
                cx.background_spawn(async move { read_bytes(&path).map(Into::into) })
            }
            _ => Task::ready(None),
        }
    }

    fn say(&mut self, text: &'static str, cx: &mut Context<Self>) {
        self.notice = Some(text.into());
        cx.notify();
    }

    pub fn copy(&mut self, cx: &mut Context<Self>) {
        if !self.has_bytes() {
            return;
        }
        let bytes = self.bytes(cx);
        cx.spawn(async move |this, cx| {
            let bytes = bytes.await;
            let _ = this.update(cx, |this, cx| {
                match bytes.and_then(|b| format_of(&b).map(|f| Image::from_bytes(f, b.to_vec()))) {
                    Some(image) => {
                        cx.write_to_clipboard(ClipboardItem::new_image(&image));
                        this.say("Copied.", cx);
                    }
                    None => this.say("Couldn’t copy that image.", cx),
                }
            });
        })
        .detach();
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        if !self.has_bytes() {
            return;
        }
        let Some(name) = self.current().map(|i| suggested(&i.name)) else {
            return;
        };
        let start = std::env::var_os("USERPROFILE")
            .map(|home| PathBuf::from(home).join("Downloads"))
            .unwrap_or_default();
        // The bytes are taken now: the user may step on while the dialog is open.
        let bytes = self.bytes(cx);
        let chosen = cx.prompt_for_new_path(&start, Some(&name));
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(path))) = chosen.await else {
                return;
            };
            let Some(bytes) = bytes.await else {
                let _ = this.update(cx, |this, cx| this.say("Couldn’t save that image.", cx));
                return;
            };
            let written = cx
                .background_executor()
                .spawn(async move { std::fs::write(path, &bytes) })
                .await;
            let _ = this.update(cx, |this, cx| {
                this.say(
                    if written.is_ok() {
                        "Saved."
                    } else {
                        "Couldn’t save that image."
                    },
                    cx,
                )
            });
        })
        .detach();
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(LightboxEvent::Close);
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let keys = &event.keystroke;
        if keys.modifiers.control {
            match keys.key.as_str() {
                "c" => self.copy(cx),
                "s" => self.save(cx),
                _ => return,
            }
        } else if keys.modifiers.alt || keys.modifiers.platform {
            return;
        } else {
            match keys.key.as_str() {
                "left" => self.step(false, cx),
                "right" => self.step(true, cx),
                "+" | "=" => self.zoom_in(cx),
                "-" => self.zoom_out(cx),
                "0" => self.fit(cx),
                "1" => self.actual_size(cx),
                "f11" => window.toggle_fullscreen(),
                "escape" if window.is_fullscreen() => window.toggle_fullscreen(),
                "escape" => self.close(cx),
                _ => return,
            }
        }
        cx.stop_propagation();
    }

    fn toolbar(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let shown = self.state == LightboxState::Shown;
        let bytes = self.has_bytes();
        let others = self.has_others();
        let c = theme(cx).colors;
        common::info_bar(cx)
            .justify_center()
            .gap(px(4.))
            .when(others, |this| {
                this.child(
                    Button::glyph("lightbox-previous", "\u{e76b}", "Previous loaded image")
                        .on_click(cx.listener(|this, _, _, cx| this.step(false, cx))),
                )
                .child(
                    Button::glyph("lightbox-next", "\u{e76c}", "Next loaded image")
                        .on_click(cx.listener(|this, _, _, cx| this.step(true, cx))),
                )
            })
            .child(
                Button::glyph("lightbox-zoom-out", "\u{e71f}", "Zoom out")
                    .disabled(!shown)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_out(cx))),
            )
            .child(
                div()
                    .id("lightbox-percent")
                    .flex_none()
                    .w(px(48.))
                    .flex()
                    .justify_center()
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .children(shown.then(|| format!("{}%", (self.scale() * 100.).round()))),
            )
            .child(
                Button::glyph("lightbox-zoom-in", "\u{e8a3}", "Zoom in")
                    .disabled(!shown)
                    .on_click(cx.listener(|this, _, _, cx| this.zoom_in(cx))),
            )
            .child(
                Button::glyph("lightbox-fit", "\u{e9a6}", "Fit to window")
                    .disabled(!shown)
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
            )
            .child(
                Button::new("lightbox-actual", "1:1")
                    .flat()
                    .disabled(!shown)
                    .height(px(28.))
                    .on_click(cx.listener(|this, _, _, cx| this.actual_size(cx))),
            )
            .child(
                Button::glyph("lightbox-copy", "\u{e8c8}", "Copy image")
                    .disabled(!bytes)
                    .focus_handle(&self.copy_button)
                    .on_click(cx.listener(|this, _, _, cx| this.copy(cx))),
            )
            .child(
                Button::glyph("lightbox-save", "\u{e896}", "Save original")
                    .disabled(!bytes)
                    .focus_handle(&self.save_button)
                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
            )
            .child(
                Button::glyph("lightbox-full", "\u{e740}", "Maximize")
                    .on_click(|_, window, _| window.zoom_window()),
            )
            .child(
                Button::glyph("lightbox-close", "\u{e711}", "Close")
                    .focus_handle(&self.close_button)
                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
            )
    }
}

impl Render for Lightbox {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let state = self.state;
        let note: Option<&'static str> = match state {
            LightboxState::Loading => Some("Loading image…"),
            LightboxState::Unavailable => Some("Image unavailable"),
            LightboxState::Covered | LightboxState::Shown => None,
        };
        let label: SharedString = match (state, self.current()) {
            (LightboxState::Covered, _) => "Spoiler image, hidden".into(),
            (_, Some(item)) => format!("Image {}", item.name).into(),
            (_, None) => "No image".into(),
        };
        let image = self.shown.as_ref().map(|s| s.image.clone());
        let (zoom, pan) = (self.zoom, self.pan);
        let weak = cx.weak_entity();
        div()
            .id("lightbox")
            .role(Role::Group)
            .aria_label("Image viewer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .flex()
            .flex_col()
            .size_full()
            .bg(c.base)
            .text_color(c.ink)
            .child(self.toolbar(cx))
            .child(
                div()
                    .id("lightbox-stage")
                    .role(Role::Image)
                    .aria_label(label)
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .bg(common::stage_color())
                    .text_color(rgb(0xE8E9F1))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, event: &MouseDownEvent, window, cx| {
                            window.focus(&this.focus, cx);
                            if event.click_count == 2 {
                                let next = this.fitted().then_some(2.);
                                this.set_zoom(next, cx);
                            } else {
                                this.drag = Some(event.position);
                            }
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _, _, _| this.drag = None),
                    )
                    .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _, cx| {
                        if event.pressed_button != Some(MouseButton::Left) {
                            this.drag = None;
                        } else if let Some(from) = this.drag.replace(event.position) {
                            this.drag_by(event.position - from, cx);
                        }
                    }))
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, cx| {
                        let turned = event.delta.pixel_delta(px(16.)).y;
                        if turned > px(0.) {
                            this.zoom_in(cx);
                        } else if turned < px(0.) {
                            this.zoom_out(cx);
                        }
                        cx.stop_propagation();
                    }))
                    .child(
                        canvas(
                            move |bounds, window, cx| {
                                // The percentage and limits follow the stage.
                                let _ = weak.update(cx, |this, cx| {
                                    if this.stage != bounds {
                                        this.stage = bounds;
                                        this.clamp_pan();
                                        cx.defer_in(window, |_, _, cx| cx.notify());
                                    }
                                });
                            },
                            move |bounds, (), window, _| {
                                let Some(image) = image else {
                                    return;
                                };
                                let pixels = image.size(0);
                                let (width, height) =
                                    (pixels.width.0.max(1) as u32, pixels.height.0.max(1) as u32);
                                let target = match zoom {
                                    Some(zoom) => {
                                        let drawn =
                                            size(px(width as f32 * zoom), px(height as f32 * zoom));
                                        Bounds::new(
                                            bounds.center() + pan
                                                - point(drawn.width / 2., drawn.height / 2.),
                                            drawn,
                                        )
                                    }
                                    None => {
                                        let room = size(
                                            bounds.size.width.min(px(width as f32)),
                                            bounds.size.height.min(px(height as f32)),
                                        );
                                        let middle = Bounds::new(
                                            bounds.center()
                                                - point(room.width / 2., room.height / 2.),
                                            room,
                                        );
                                        contain(middle, width, height)
                                    }
                                };
                                let _ = window.paint_image(
                                    target,
                                    target,
                                    Corners::default(),
                                    image,
                                    0,
                                    false,
                                );
                            },
                        )
                        .size_full(),
                    )
                    .when(state == LightboxState::Covered, |this| {
                        this.child(
                            div()
                                .absolute()
                                .inset_0()
                                .flex()
                                .items_center()
                                .justify_center()
                                .child(
                                    Button::new("lightbox-reveal", "Reveal spoiler image")
                                        .padding_x(px(14.))
                                        .height(px(30.))
                                        .on_click(cx.listener(|this, _, _, cx| this.reveal(cx))),
                                ),
                        )
                    })
                    .children(note.map(|note| {
                        div()
                            .id("lightbox-note")
                            .role(Role::Status)
                            .aria_label(note)
                            .absolute()
                            .inset_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(note)
                    }))
                    .children(self.notice.clone().map(|notice| {
                        div()
                            .id("lightbox-notice")
                            .role(Role::Status)
                            .absolute()
                            .left_0()
                            .right_0()
                            .bottom(px(8.))
                            .flex()
                            .justify_center()
                            .child(
                                div()
                                    .px(px(9.))
                                    .py(px(3.))
                                    .bg(c.bar)
                                    .text_color(c.ink)
                                    .child(notice),
                            )
                    })),
            )
    }
}
