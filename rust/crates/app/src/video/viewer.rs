//! Watching other people's streams: one or several at once, large or in a strip of small
//! tiles beside the people of the call.

use super::{
    PictureView,
    common::{self, Names, UNAVAILABLE},
    tiles::{self, Place, Tile},
};
use crate::{
    calls::{CallCenter, CallCenterEvent, model, model::Person},
    frame,
    icons::glyph,
    store::Store,
    theme::theme,
    ui::{Button, Slider},
};
use aaacord_session::calls::contract::{CallCmd, StreamPhase, StreamState};
use aaacord_types::Id;
use gpui::{
    AnyElement, App, AppContext as _, ClickEvent, Context, Entity, EventEmitter, FocusHandle,
    Focusable, FontWeight, InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _,
    Pixels, Render, Role, SharedString, Size, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, anchored, canvas, deferred, div, prelude::FluentBuilder as _, px,
    size,
};
use std::{
    collections::HashMap,
    rc::Rc,
    time::{Duration, Instant},
};

pub const VIEWER_SIZE: (f32, f32) = (784., 540.);
pub const VIEWER_MIN_SIZE: (f32, f32) = (540., 345.);

/// How long the controls stay over a full-screen stream after the pointer last moved.
pub const AWAKE: Duration = Duration::from_millis(2500);

/// Where a stream may be shown: the stored `StreamPlacement` value and its menu label.
pub const PLACEMENTS: [(&str, &str); 4] = [
    ("Window", "Separate window"),
    ("Tab", "Open as tab"),
    ("Right", "Split right"),
    ("Below", "Split below"),
];

/// The window title, which names nothing when `Settings::hide_title` is on.
pub fn viewer_title(channel: &str, hide: bool) -> String {
    if hide || channel.is_empty() {
        "Watch streams - Houki".into()
    } else {
        format!("Streams  ·  {channel}")
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewerEvent {
    /// The host should close the window: the user stopped watching the last stream.
    Close,
    /// The last stream stopped by itself. The host closes the window.
    Ended,
    /// The user picked one of [`PLACEMENTS`]; the value is the stored name.
    Move(&'static str),
    /// The user wants to watch this stream too. The host sends the command.
    Watch(Id),
}

/// What a stream's tile shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ViewerState {
    Waiting,
    Live,
    Paused,
    Reconnecting,
    Ended,
    Unavailable,
}

/// The volume of a stream, and the one to restore after muting it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Volume {
    now: i32,
    heard: i32,
}

impl Default for Volume {
    fn default() -> Self {
        Self {
            now: 100,
            heard: 100,
        }
    }
}

/// What the user arranged. It moves along to the view that replaces this one.
#[derive(Clone, Debug)]
pub struct Look {
    /// The large tiles. Empty shows everything equally large.
    pub(crate) focus: Vec<Tile>,
    /// Whether the people of the call have tiles too.
    pub(crate) people: bool,
    volumes: HashMap<Id, Volume>,
}

impl Default for Look {
    fn default() -> Self {
        Self {
            focus: Vec::new(),
            people: true,
            volumes: HashMap::new(),
        }
    }
}

/// One watched stream.
pub(crate) struct Watched {
    pub owner: Id,
    pub picture: Entity<PictureView>,
    /// `None` from the user's click until the engine has reported the stream.
    stream: Option<StreamState>,
    has_picture: bool,
}

pub struct StreamViewer {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    watched: Vec<Watched>,
    /// Stopped by the user, until the engine says so as well.
    leaving: Vec<Id>,
    look: Look,
    /// The tile clicked last, which a double click takes to full screen.
    clicked: Option<Tile>,
    /// The last stream stopped by itself.
    ended: bool,
    /// The watches belong to another view now, or are already stopped.
    detached: bool,
    placement: &'static str,
    placing: bool,
    pinned: bool,
    /// Shown inside another window, which has no pin of its own.
    docked: bool,
    /// The room between the bars, once drawn.
    area: Option<Size<Pixels>>,
    /// Full screen: the pointer moved lately, so the controls are shown.
    awake: Option<Task<()>>,
    moved: Option<Instant>,
    focus: FocusHandle,
    /// Kept here so that a tile keeps the keyboard when it changes places.
    tile_focus: Vec<(Tile, FocusHandle)>,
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
    /// Shows every stream the engine already watches. Sends nothing: the host sends
    /// `CallCmd::Watch` for the user's click and then calls [`Self::show`].
    pub fn new(
        store: Entity<Store>,
        center: Entity<CallCenter>,
        look: Look,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let subscriptions = vec![
            cx.subscribe_in(&center, window, Self::heard_from),
            // A tile's button goes with its tile; the keys keep working without it.
            cx.on_focus_lost(window, |this, window, cx| {
                if !this.docked {
                    window.focus(&this.focus, cx);
                }
            }),
        ];
        cx.on_release(|this: &mut Self, cx| this.shutdown(cx))
            .detach();
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut view = Self {
            store,
            center,
            watched: Vec::new(),
            leaving: Vec::new(),
            look,
            clicked: None,
            ended: false,
            detached: false,
            placement: "Window",
            placing: false,
            pinned: false,
            docked: false,
            area: None,
            awake: None,
            moved: None,
            focus,
            tile_focus: Vec::new(),
            stop_button: cx.focus_handle(),
            mute_button: cx.focus_handle(),
            full_button: cx.focus_handle(),
            move_button: cx.focus_handle(),
            _subscriptions: subscriptions,
        };
        view.sync(window, cx);
        view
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

    /// Lets this view go without ending the watches: another view takes its place, or the
    /// call that carried them is already over.
    pub fn detach(&mut self) {
        self.detached = true;
    }

    pub fn look(&self) -> &Look {
        &self.look
    }

    pub(crate) fn store(&self) -> &Entity<Store> {
        &self.store
    }

    pub(crate) fn watched(&self) -> &[Watched] {
        &self.watched
    }

    fn find(&self, owner: &str) -> Option<&Watched> {
        self.watched.iter().find(|w| &*w.owner == owner)
    }

    pub fn watches(&self, owner: &str) -> bool {
        self.find(owner).is_some()
    }

    /// Whose streams are watched, oldest first.
    pub fn owners(&self) -> impl Iterator<Item = &Id> {
        self.watched.iter().map(|w| &w.owner)
    }

    pub fn picture(&self, owner: &str) -> Option<&Entity<PictureView>> {
        self.find(owner).map(|w| &w.picture)
    }

    /// `None` for a stream that is not watched.
    pub fn volume_of(&self, owner: &str) -> Option<i32> {
        let volume = self.look.volumes.get(owner).copied().unwrap_or_default();
        self.find(owner).map(|_| volume.now)
    }

    pub fn placing(&self) -> bool {
        self.placing
    }

    /// Whether the controls are shown over a full-screen stream.
    pub fn awake(&self) -> bool {
        self.awake.is_some() || self.placing
    }

    pub(crate) fn available(&self, cx: &App) -> bool {
        self.center.read(cx).available()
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

    pub fn state(&self, owner: &str, cx: &App) -> ViewerState {
        if !self.available(cx) {
            return ViewerState::Unavailable;
        }
        let Some(watched) = self.find(owner) else {
            return ViewerState::Ended;
        };
        match watched.stream.as_ref().map(|s| s.phase) {
            None | Some(StreamPhase::Starting) => ViewerState::Waiting,
            Some(StreamPhase::Paused) => ViewerState::Paused,
            Some(StreamPhase::Resuming) => ViewerState::Reconnecting,
            Some(StreamPhase::Live) if !watched.has_picture => ViewerState::Waiting,
            Some(StreamPhase::Live) => ViewerState::Live,
        }
    }

    /// Makes room for the stream of `owner`, whose watch was just asked for, and makes it
    /// the large one. A stream already shown is only made large.
    pub fn show(&mut self, owner: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.leaving.retain(|id| *id != owner);
        self.add(owner.clone(), window, cx);
        self.look.focus = vec![Tile::Stream(owner)];
        cx.notify();
    }

    fn add(&mut self, owner: Id, window: &mut Window, cx: &mut Context<Self>) {
        if self.watches(&owner) {
            return;
        }
        self.ended = false;
        let name = format!("{}’s stream", self.name(&owner, cx));
        self.watched.push(Watched {
            picture: cx.new(|cx| PictureView::new(name, window, cx)),
            owner,
            stream: None,
            has_picture: false,
        });
    }

    fn name(&self, user: &str, cx: &App) -> SharedString {
        let snapshot = self.center.read(cx).snapshot();
        let channel = snapshot.call.as_ref().and_then(|c| c.target.channel());
        let channel = channel.map(|id| &**id);
        let name = model::name_of(self.store.read(cx), channel, user);
        name.to_string().into()
    }

    pub(crate) fn focus_of(&self, tile: &Tile) -> Option<&FocusHandle> {
        let mut handles = self.tile_focus.iter();
        handles.find(|(t, _)| t == tile).map(|(_, handle)| handle)
    }

    /// Asks the host to watch another stream. A user action.
    pub fn ask(&mut self, owner: Id, cx: &mut Context<Self>) {
        cx.emit(ViewerEvent::Watch(owner));
    }

    // What is large.

    /// Makes `tile` the only large one, or shows everything equally large if it already is.
    pub fn toggle_focus(&mut self, tile: Tile, cx: &mut Context<Self>) {
        self.clicked = Some(tile.clone());
        let focus = &mut self.look.focus;
        if *focus == [tile.clone()] {
            focus.clear();
        } else {
            *focus = vec![tile];
        }
        cx.notify();
    }

    /// Puts `tile` beside the large ones, or back into the strip.
    pub fn toggle_beside(&mut self, tile: Tile, cx: &mut Context<Self>) {
        let focus = &mut self.look.focus;
        match focus.iter().position(|t| *t == tile) {
            Some(at) => {
                focus.remove(at);
            }
            None => focus.push(tile),
        }
        cx.notify();
    }

    /// Between everything equally large and the first stream alone.
    pub fn toggle_grid(&mut self, cx: &mut Context<Self>) {
        if self.look.focus.is_empty() {
            self.focus_first();
        } else {
            self.look.focus.clear();
        }
        cx.notify();
    }

    pub fn toggle_people(&mut self, cx: &mut Context<Self>) {
        self.look.people ^= true;
        if !self.look.people {
            let had = !self.look.focus.is_empty();
            self.look.focus.retain(|t| matches!(t, Tile::Stream(_)));
            if had && self.look.focus.is_empty() {
                self.focus_first();
            }
        }
        cx.notify();
    }

    fn focus_first(&mut self) {
        let first = self.watched.first().map(|w| Tile::Stream(w.owner.clone()));
        self.look.focus = first.into_iter().collect();
    }

    /// The watched stream the bars are about: the only large one, or the only one.
    fn main(&self) -> Option<&Watched> {
        match self.look.focus.as_slice() {
            [Tile::Stream(owner)] => self.find(owner),
            _ if self.watched.len() == 1 => self.watched.first(),
            _ => None,
        }
    }

    // Sound.

    pub fn set_volume(&mut self, owner: &str, percent: i32, cx: &mut Context<Self>) {
        let percent = percent.clamp(0, 200);
        let Some(owner) = self.find(owner).map(|w| w.owner.clone()) else {
            return;
        };
        if self.volume_of(&owner) == Some(percent) {
            return;
        }
        let command = CallCmd::StreamVolume {
            owner: owner.clone(),
            percent,
        };
        if self.center.update(cx, |center, _| center.send(command)) {
            let volume = self.look.volumes.entry(owner).or_default();
            volume.now = percent;
            if percent > 0 {
                volume.heard = percent;
            }
            cx.notify();
        }
    }

    pub fn toggle_mute(&mut self, owner: &str, cx: &mut Context<Self>) {
        let volume = self.look.volumes.get(owner).copied().unwrap_or_default();
        let next = if volume.now > 0 { 0 } else { volume.heard };
        self.set_volume(owner, next, cx);
    }

    /// Whether every stream the bar's Mute button acts on is silent.
    fn silent(&self) -> bool {
        match self.main() {
            Some(main) => self.volume_of(&main.owner) == Some(0),
            None => self.owners().all(|o| self.volume_of(o) == Some(0)),
        }
    }

    /// Mutes or unmutes the main stream, or all of them when there is none.
    pub fn mute_main(&mut self, cx: &mut Context<Self>) {
        let silent = self.silent();
        let owners: Vec<Id> = match self.main() {
            Some(main) => vec![main.owner.clone()],
            None => self.owners().cloned().collect(),
        };
        for owner in owners {
            if (self.volume_of(&owner) == Some(0)) == silent {
                self.toggle_mute(&owner, cx);
            }
        }
    }

    // Ending.

    /// Stops every watch. Sent even before the engine has reported them, since `Watch` may
    /// still be on its way. Runs on release too.
    pub fn shutdown(&mut self, cx: &mut App) {
        if self.detached || self.watched.is_empty() {
            return;
        }
        self.detached = true;
        self.center.update(cx, |center, _| {
            center.send(CallCmd::StopWatching { owner: None })
        });
    }

    /// Stops watching one stream; the last one closes the view.
    pub fn stop(&mut self, owner: &str, cx: &mut Context<Self>) {
        let Some(at) = self.watched.iter().position(|w| &*w.owner == owner) else {
            return;
        };
        if self.watched.len() == 1 {
            return self.stop_all(cx);
        }
        let owner = self.watched.remove(at).owner;
        self.leaving.push(owner.clone());
        self.look.volumes.remove(&owner);
        self.center.update(cx, |center, _| {
            center.send(CallCmd::StopWatching { owner: Some(owner) })
        });
        self.tidy(cx);
        cx.notify();
    }

    pub fn stop_all(&mut self, cx: &mut Context<Self>) {
        self.shutdown(cx);
        for watched in &self.watched {
            watched.picture.update(cx, |view, cx| view.set(None, cx));
        }
        cx.emit(ViewerEvent::Close);
    }

    /// Forgets large tiles that are gone. When none is left, the next stream takes over.
    fn tidy(&mut self, cx: &App) {
        if self.look.focus.is_empty() {
            return;
        }
        let people = self.people(cx);
        let watched = &self.watched;
        self.look.focus.retain(|tile| match tile {
            Tile::Stream(id) => watched.iter().any(|w| w.owner == *id),
            Tile::Person(id) => people.iter().any(|p| p.id == *id && !tiles::offers(p)),
        });
        if self.look.focus.is_empty() {
            self.focus_first();
        }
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

    fn heard_from(
        &mut self,
        _: &Entity<CallCenter>,
        event: &CallCenterEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CallCenterEvent::Changed => self.sync(window, cx),
            CallCenterEvent::WatchedPicture(owner) => {
                let picture = self.center.read(cx).watched_picture(owner).cloned();
                let Some(watched) = self.watched.iter_mut().find(|w| w.owner == *owner) else {
                    return;
                };
                watched.picture.update(cx, |view, cx| view.set(picture, cx));
                if !watched.has_picture {
                    watched.has_picture = true;
                    cx.notify();
                }
            }
            // A watch that was refused is never reported. One that was not is reported
            // right after, and comes back.
            CallCenterEvent::Failed(_) if !self.detached => {
                let before = self.watched.len();
                self.watched.retain(|w| w.stream.is_some());
                self.after_loss(before, cx);
            }
            _ => {}
        }
    }

    /// Follows up on streams that went away by themselves.
    fn after_loss(&mut self, before: usize, cx: &mut Context<Self>) {
        if self.watched.len() >= before {
            return;
        }
        self.tidy(cx);
        if self.watched.is_empty() {
            self.ended = true;
            cx.emit(ViewerEvent::Ended);
        }
        cx.notify();
    }

    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.detached {
            return;
        }
        let snapshot = self.center.read(cx).snapshot().clone();
        self.leaving.retain(|id| snapshot.watched(id).is_some());
        let first = self.watched.is_empty();
        for state in &snapshot.watching {
            if !self.leaving.contains(&state.owner) {
                self.add(state.owner.clone(), window, cx);
            }
        }
        if first && self.look.focus.is_empty() && self.watched.len() == 1 {
            self.focus_first();
        }
        let before = self.watched.len();
        let center = self.center.clone();
        self.watched.retain_mut(|watched| {
            let next = snapshot.watched(&watched.owner).cloned();
            if next.is_none() {
                return watched.stream.is_none();
            }
            let picture = center.read(cx).watched_picture(&watched.owner).cloned();
            watched.has_picture |= picture.is_some();
            if picture.is_some() {
                watched.picture.update(cx, |view, cx| view.set(picture, cx));
            }
            watched.stream = next;
            true
        });
        self.after_loss(before, cx);
        self.tidy(cx);
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if self.placing => self.toggle_placements(cx),
            "escape" if window.is_fullscreen() => window.toggle_fullscreen(),
            // One press never ends several streams.
            "escape" if self.watched.len() > 1 => {
                self.look.focus.clear();
                cx.notify();
            }
            "escape" => self.stop_all(cx),
            "f11" | "f" if !self.docked => window.toggle_fullscreen(),
            "m" => self.mute_main(cx),
            "g" => self.toggle_grid(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Shows the controls over a full-screen stream until the pointer rests.
    pub fn wake(&mut self, cx: &mut Context<Self>) {
        self.moved = Some(cx.background_executor().now());
        if self.awake.is_some() {
            return;
        }
        self.awake = Some(cx.spawn(async move |this, cx| {
            let mut left = AWAKE;
            loop {
                cx.background_executor().timer(left).await;
                let more = this.update(cx, |this, cx| {
                    let now = cx.background_executor().now();
                    let rested = this.moved.map_or(AWAKE, |at| now.duration_since(at));
                    if rested < AWAKE {
                        return Some(AWAKE - rested);
                    }
                    this.awake = None;
                    cx.notify();
                    None
                });
                match more {
                    Ok(Some(more)) => left = more,
                    _ => break,
                }
            }
        }));
        cx.notify();
    }

    pub(crate) fn note(&self, watched: &Watched, cx: &App) -> Option<SharedString> {
        Some(match self.state(&watched.owner, cx) {
            ViewerState::Live => return None,
            ViewerState::Unavailable => UNAVAILABLE.into(),
            ViewerState::Ended => "Stream ended.".into(),
            ViewerState::Paused => "Stream paused".into(),
            ViewerState::Reconnecting => "Reconnecting…".into(),
            ViewerState::Waiting
                if watched
                    .stream
                    .as_ref()
                    .is_some_and(|s| s.phase == StreamPhase::Live) =>
            {
                "Loading stream…".into()
            }
            ViewerState::Waiting => "Connecting…".into(),
        })
    }

    /// The people of the call, ourselves first.
    fn people(&self, cx: &App) -> Vec<Person> {
        let center = self.center.read(cx);
        let call = center.snapshot().call.as_ref();
        call.map_or_else(Vec::new, |call| {
            model::call_people(self.store.read(cx), center, call)
        })
    }

    fn placement_menu(&self, cx: &mut Context<Self>) -> impl IntoElement + use<> {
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

    /// The bar over the picture.
    fn info(&self, count: usize, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let main = self.main();
        let title: SharedString = match main {
            Some(main) => self.name(&main.owner, cx),
            None => format!("{} streams", self.watched.len()).into(),
        };
        // Nothing to count until the stream has connected.
        let stream = main.and_then(|m| m.stream.as_ref());
        let connected = stream.filter(|s| s.phase != StreamPhase::Starting);
        let viewers = connected.map(|s| {
            let names: HashMap<Id, SharedString> = s
                .viewers
                .iter()
                .map(|id| (id.clone(), self.name(id, cx)))
                .collect();
            let names: Names = Rc::new(move |id| names.get(id).cloned());
            (
                common::viewer_count(s.viewers.len()),
                common::viewer_names(&s.viewers, &names),
            )
        });
        let (grid, people, pinned) = (self.look.focus.is_empty(), self.look.people, self.pinned);
        let toggle = |id: &'static str, code, name: &'static str, on: bool| {
            Button::glyph(id, code, name)
                .toggled(on)
                .color(if on { c.accent } else { c.ink })
        };
        common::info_bar(cx)
            .child(common::badge("WATCHING", false, cx))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(title),
            )
            .children(viewers.map(|(count, names)| {
                div()
                    .id("viewer-count")
                    .flex_none()
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(count)
                    .when_some(names, |this, names| this.tooltip(crate::ui::tooltip(names)))
            }))
            .child(
                div()
                    .flex()
                    .flex_none()
                    .children((count > 1 || grid).then(|| {
                        let name = if grid {
                            "Enlarge one"
                        } else {
                            "Show all the same size"
                        };
                        toggle("viewer-grid", glyph::GRID, name, grid)
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_grid(cx)))
                    }))
                    .child(
                        toggle(
                            "viewer-people",
                            glyph::MEMBERS,
                            if people { "Hide people" } else { "Show people" },
                            people,
                        )
                        .on_click(cx.listener(|this, _, _, cx| this.toggle_people(cx))),
                    )
                    .children((!self.docked && !frame::is_wayland(cx)).then(|| {
                        toggle(
                            "viewer-pin",
                            if pinned { "\u{e77a}" } else { glyph::PIN },
                            if pinned { "Unpin" } else { "Keep on top" },
                            pinned,
                        )
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.pinned = !this.pinned;
                            frame::set_topmost(window, this.pinned);
                            cx.notify();
                        }))
                    })),
            )
    }

    /// The bar under the picture.
    fn controls(&self, width: f32, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let available = self.available(cx);
        let silent = self.silent();
        let main = self.main().map(|w| {
            (
                w.owner.clone(),
                self.volume_of(&w.owner).unwrap_or(100),
                w.picture.read(cx).picture_size(),
            )
        });
        let mute = match (&main, silent) {
            (Some(_), true) => "Unmute stream",
            (Some(_), false) => "Mute stream",
            (None, true) => "Unmute all streams",
            (None, false) => "Mute all streams",
        };
        let several = self.watched.len() > 1;
        let picture = main.as_ref().and_then(|(_, _, picture)| *picture);
        let stop = main.as_ref().map(|(owner, ..)| owner.clone());
        common::control_bar(cx)
            .child(
                Button::glyph(
                    "viewer-mute",
                    if silent { glyph::MUTE } else { "\u{e767}" },
                    mute,
                )
                .height(px(30.))
                .disabled(!available)
                .focus_handle(&self.mute_button)
                .on_click(cx.listener(|this, _, _, cx| this.mute_main(cx))),
            )
            .children(main.map(|(owner, volume, _)| {
                let weak = cx.weak_entity();
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(6.))
                    .child(
                        Slider::new("viewer-volume", "Stream volume", volume as f32, 0.0..=200.0)
                            .width(px(125.))
                            .disabled(!available)
                            .on_change(move |value, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.set_volume(&owner, value.round() as i32, cx)
                                });
                            }),
                    )
                    .children((width >= 480.).then(|| {
                        div()
                            .flex_none()
                            .w(px(42.))
                            .text_size(px(12.))
                            .text_color(c.faint)
                            .child(format!("{volume}%"))
                    }))
            }))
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
                    .children(picture.map(|(w, h)| format!("{w} × {h}"))),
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
                Button::new(
                    "viewer-stop",
                    if several && stop.is_none() {
                        "Stop all"
                    } else {
                        "Stop watching"
                    },
                )
                .height(px(30.))
                .padding_x(px(12.))
                .color(c.danger)
                .focus_handle(&self.stop_button)
                .on_click(cx.listener(move |this, _, _, cx| match &stop {
                    Some(owner) => this.stop(owner, cx),
                    None => this.stop_all(cx),
                })),
            )
    }

    /// Draws `tiles` with the person each belongs to.
    fn draw(
        &self,
        tiles: &[Tile],
        people: &[Person],
        place: Place,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        tiles
            .iter()
            .map(|tile| {
                let (Tile::Stream(id) | Tile::Person(id)) = tile;
                let person = people.iter().find(|p| p.id == *id).cloned();
                // The snapshot of a stream can come before that of its owner.
                let person = person.unwrap_or_else(|| Person {
                    id: id.clone(),
                    name: self.name(id, cx).as_ref().into(),
                    me: false,
                    muted: false,
                    deafened: false,
                    streaming: true,
                    speaking: false,
                    face: None,
                });
                self.tile(tile, &person, place, window, cx)
            })
            .collect()
    }

    fn stage(
        &self,
        tiles: &[Tile],
        people: &[Person],
        room: (f32, f32),
        alone: bool,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let (width, height) = room;
        let body = if let [_] = tiles {
            let place = Place {
                width,
                height,
                large: true,
                fill: true,
                alone,
            };
            div()
                .size_full()
                .children(self.draw(tiles, people, place, window, cx))
                .into_any_element()
        } else {
            let fit = tiles::grid(tiles.len(), width, height);
            let place = Place {
                width: fit.width,
                height: fit.height,
                large: true,
                fill: false,
                alone: false,
            };
            let mut drawn = self.draw(tiles, people, place, window, cx).into_iter();
            let mut rows = Vec::new();
            while drawn.len() > 0 {
                let row: Vec<_> = drawn.by_ref().take(fit.columns).collect();
                rows.push(
                    div()
                        .flex()
                        .flex_none()
                        .justify_center()
                        .gap(px(tiles::GAP))
                        .children(row),
                );
            }
            div()
                .id("viewer-grid-tiles")
                .size_full()
                .overflow_y_scroll()
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .justify_center()
                        .min_h_full()
                        .py(px(tiles::GAP))
                        .gap(px(tiles::GAP))
                        .children(rows),
                )
                .into_any_element()
        };
        div()
            .id("viewer-stage")
            .relative()
            .flex_1()
            .min_h_0()
            .bg(common::stage_color())
            .on_click(cx.listener(|this, event: &ClickEvent, window, cx| {
                if event.click_count() == 2 {
                    // The first click has already moved it.
                    if let Some(tile) = this.clicked.take() {
                        this.look.focus = vec![tile];
                        this.tidy(cx);
                    }
                    window.toggle_fullscreen();
                    cx.notify();
                }
            }))
            .child(body)
            .children(tiles.is_empty().then(|| {
                common::overlay(if self.ended {
                    "Stream ended."
                } else {
                    "Connecting…"
                })
            }))
    }

    fn strip(
        &self,
        tiles: &[Tile],
        people: &[Person],
        height: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let tall = height - tiles::GAP * 2.;
        let place = Place {
            width: (tall * 16. / 9.).round(),
            height: tall,
            large: false,
            fill: false,
            alone: false,
        };
        let drawn = self.draw(tiles, people, place, window, cx);
        div()
            .id("viewer-strip")
            .role(Role::Group)
            .aria_label("Other streams and people")
            .flex()
            .flex_none()
            .w_full()
            .h(px(height))
            .p(px(tiles::GAP))
            .bg(c.base)
            .overflow_x_scroll()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .min_w_full()
                    .justify_center()
                    .gap(px(tiles::GAP))
                    .children(drawn),
            )
    }
}

impl Render for StreamViewer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let full = window.is_fullscreen();
        if !full {
            self.awake = None;
        }
        let people = self.people(cx);
        let tiles = self.tiles(&people);
        let count = tiles.len();
        self.tile_focus.retain(|(tile, _)| tiles.contains(tile));
        for tile in &tiles {
            if self.focus_of(tile).is_none() {
                self.tile_focus.push((tile.clone(), cx.focus_handle()));
            }
        }
        let (large, small) = self.split(tiles);
        let area = self.area.unwrap_or_else(|| {
            let view = window.viewport_size();
            size(view.width, (view.height - px(85.)).max(px(1.)))
        });
        let (width, height) = (area.width.as_f32(), area.height.as_f32());
        let strip = tiles::strip(height).filter(|_| !small.is_empty());
        // Over a full-screen stream the strip covers the picture rather than moving it.
        let below = if full { 0. } else { strip.unwrap_or(0.) };
        let room = (width, height - below);
        let stage = self.stage(&large, &people, room, count == 1, window, cx);
        let bars = !full || self.awake();
        let strip = strip
            .filter(|_| bars)
            .map(|height| self.strip(&small, &people, height, window, cx));
        let info = bars.then(|| self.info(count, cx));
        let controls = bars.then(|| self.controls(width, cx));

        let entity = cx.entity();
        let known = self.area;
        let measure = canvas(
            move |bounds, _, cx| {
                let area = bounds.size;
                let same = |k: Size<Pixels>| {
                    (k.width - area.width).abs() < px(0.5)
                        && (k.height - area.height).abs() < px(0.5)
                };
                if !known.is_some_and(same) {
                    cx.defer(move |cx| {
                        entity.update(cx, |this, cx| {
                            this.area = Some(area);
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        )
        .absolute()
        .size_full();

        let root = div()
            .id("stream-viewer")
            .role(Role::Group)
            .aria_label("Streams")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink);
        if full {
            return root
                .on_mouse_move(cx.listener(|this, _, _, cx| this.wake(cx)))
                .child(
                    div()
                        .relative()
                        .flex()
                        .flex_col()
                        .size_full()
                        .child(measure)
                        .child(stage),
                )
                .children(info.map(|bar| {
                    div()
                        .absolute()
                        .top_0()
                        .left_0()
                        .right_0()
                        .occlude()
                        .child(bar)
                }))
                .children(controls.map(|bar| {
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .occlude()
                        .children(strip)
                        .child(bar)
                }));
        }
        root.children(info)
            .child(
                div()
                    .relative()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .child(measure)
                    .child(stage)
                    .children(strip),
            )
            .children(controls)
    }
}
