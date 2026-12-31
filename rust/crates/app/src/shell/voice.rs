//! Calls in the shell: the one [`CallCenter`], the call views placed in the main window,
//! the windows and docked panes for the mixer, Go Live and a watched stream, and push to
//! talk.

use super::{Preferences, Shell, commands::VoiceMenu, tiling::TileContent, windows::Hosted};
use crate::{
    calls::{
        CallCenter, CallCenterEvent, ConnectedStrip, Mixer, MixerEvent, RingBar, StageEvent,
        StripEvent, VoiceStage, actions, mixer, model,
        talk_key::{self, Captured, KeyProbe},
    },
    frame,
    icons::glyph,
    store::Store,
    theme::theme,
    ui::Button,
    video::{
        GO_LIVE_MIN_SIZE, GO_LIVE_SIZE, GoLiveEvent, GoLiveView, Names, PLACEMENTS, StreamViewer,
        VIEWER_MIN_SIZE, VIEWER_SIZE, ViewerEvent, go_live_title, viewer_title,
    },
};
use aaacord_session::calls::contract::{CallCmd, CallState, CallTarget, Phase};
use aaacord_state::{
    settings::MicMode,
    shortcuts::{Action, Key},
};
use aaacord_types::Id;
use gpui::{
    AnyElement, AnyView, AnyWindowHandle, App, AppContext as _, Bounds, Context, Entity,
    IntoElement, KeyDownEvent, ParentElement as _, Pixels, Render, SharedString, Styled as _,
    Subscription, Task, WeakEntity, Window, WindowHandle, WindowId, div, px, size,
};
use gpui_component::Root;
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    rc::Rc,
    time::Duration,
};

/// How wide the mixer's window becomes while it shows a stream.
const HOSTING_WIDTH: f32 = 560.;
/// How often a held talk key is checked. GPUI reports no release of Caps Lock, and a
/// release can be missed; nothing runs while the key is up.
const TALK_POLL: Duration = Duration::from_millis(30);

/// Linux queues our copy of each key event until asked, in a call or not.
fn take_in_keys() {
    #[cfg(target_os = "linux")]
    aaacord_session::calls::keyboard::pump();
}

/// The panes that can be docked in the main window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Kind {
    Mixer,
    Viewer,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Dock {
    Tab,
    Right,
    Below,
}

impl Dock {
    /// `None` for a window of its own.
    fn named(placement: &str) -> Option<Self> {
        match placement {
            "Tab" => Some(Self::Tab),
            "Right" | "Right2" => Some(Self::Right),
            "Below" | "Below2" => Some(Self::Below),
            _ => None,
        }
    }
}

/// Where one of the call's views is.
pub(super) enum Pane<V> {
    Closed,
    /// Asked for; the window or view is made once the current update is over.
    Opening(u64),
    Window {
        window: WindowHandle<Root>,
        host: WeakEntity<Hosted>,
        view: WeakEntity<V>,
    },
    Docked {
        at: Dock,
        view: Entity<V>,
    },
}

impl<V: 'static> Pane<V> {
    pub(super) fn view(&self) -> Option<Entity<V>> {
        match self {
            Self::Window { view, .. } => view.upgrade(),
            Self::Docked { view, .. } => Some(view.clone()),
            _ => None,
        }
    }

    /// A window the user closed counts as closed.
    pub(super) fn is_open(&self) -> bool {
        matches!(self, Self::Opening(_)) || self.view().is_some()
    }

    /// Whether this pane was in window `id`, which may be gone already.
    pub(super) fn in_window(&self, id: WindowId) -> bool {
        matches!(self, Self::Window { window, .. } if window.window_id() == id)
    }

    fn docked(&self, wanted: Dock) -> Option<Entity<V>> {
        match self {
            Self::Docked { at, view } if *at == wanted => Some(view.clone()),
            _ => None,
        }
    }

    pub(super) fn close(&mut self, cx: &mut App) {
        if let Self::Window { window, .. } = std::mem::replace(self, Self::Closed) {
            let _ = window.update(cx, |_, window, _| window.remove_window());
        }
    }
}

struct Talk {
    probe: KeyProbe,
    /// `Talk(true)` was sent and not yet taken back.
    on: bool,
    /// The key as last seen, so that only a new press starts.
    down: bool,
    watch: Option<Task<()>>,
}

/// What a window is opened with.
pub(super) struct Spec {
    pub title: SharedString,
    /// Whether the content lacks a caption of its own.
    pub framed: bool,
    pub size: (f32, f32),
    pub min: (f32, f32),
    pub escape_closes: bool,
    pub topmost: bool,
}

pub(super) struct Voice {
    pub(super) center: Entity<CallCenter>,
    pub(super) ring: Entity<RingBar>,
    pub(super) stage: Entity<VoiceStage>,
    pub(super) bar: Entity<ConnectedStrip>,
    pub(super) strip: Entity<ConnectedStrip>,
    pub(super) mixer: Pane<Mixer>,
    pub(super) golive: Pane<GoLiveView>,
    pub(super) viewer: Pane<StreamViewer>,
    /// The viewer is shown inside the mixer's window, which had this width before.
    hosted: Option<Pixels>,
    /// The docked pane shown in place of the conversation.
    pub(super) tab: Option<Kind>,
    /// Told to the Voice menu, which is built while the shell may be busy.
    pub(super) sharing_view: Rc<RefCell<Option<WeakEntity<GoLiveView>>>>,
    talk: Talk,
    /// The call as last seen.
    call: Option<CallTarget>,
    serial: u64,
    pub(super) main: AnyWindowHandle,
    /// Every other window of ours, closed with the main one.
    others: Rc<RefCell<Vec<WindowHandle<Root>>>>,
    focused: HashSet<WindowId>,
}

impl Voice {
    /// Makes the center, hands it to the store and makes the cheap views of the main
    /// window. Nothing heavier exists until it is asked for.
    pub(super) fn new(
        store: &Entity<Store>,
        window: &mut Window,
        cx: &mut Context<Shell>,
    ) -> (Self, Vec<Subscription>) {
        let center = cx.new(|_| CallCenter::default());
        store.update(cx, |store, cx| store.attach_calls(center.clone(), cx));
        // Subscribed before any view, so the shell has seen a new call before the stage
        // acts on it.
        let heard = cx.subscribe(&center, Shell::call_event);
        let ring = cx.new(|cx| RingBar::new(store.clone(), center.clone(), cx));
        let stage = cx.new(|cx| VoiceStage::new(store.clone(), center.clone(), cx));
        let bar = cx.new(|cx| ConnectedStrip::bar(store.clone(), center.clone(), cx));
        let strip = cx.new(|cx| ConnectedStrip::new(store.clone(), center.clone(), cx));
        let from_stage = cx.subscribe(&stage, |this, _, event: &StageEvent, cx| match event {
            StageEvent::OpenMixer => this.open_mixer(cx),
            StageEvent::Watching(owner) => this.open_viewer(owner.clone(), None, cx),
        });
        let from_bar = cx.subscribe_in(&bar, window, Shell::strip_event);
        let from_strip = cx.subscribe_in(&strip, window, Shell::strip_event);

        let others: Rc<RefCell<Vec<WindowHandle<Root>>>> = Rc::default();
        let main = window.window_handle();
        let (all, shell) = (others.clone(), cx.weak_entity());
        cx.on_window_closed(move |cx, closed| {
            if closed == main.window_id() {
                for window in all.take() {
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            } else {
                // This runs inside `remove_window`, often from the shell's own update
                // (leaving voice closes its windows), where updating it again panics.
                let shell = shell.clone();
                cx.defer(move |cx| {
                    let _ = shell.update(cx, |shell, cx| shell.window_gone(closed, cx));
                });
            }
        })
        .detach();

        let voice = Self {
            center,
            ring,
            stage,
            bar,
            strip,
            mixer: Pane::Closed,
            golive: Pane::Closed,
            viewer: Pane::Closed,
            hosted: None,
            tab: None,
            sharing_view: Rc::default(),
            talk: Talk {
                probe: talk_key::physical(),
                on: false,
                down: false,
                watch: None,
            },
            call: None,
            serial: 0,
            main,
            others,
            focused: HashSet::new(),
        };
        (voice, vec![heard, from_stage, from_bar, from_strip])
    }

    /// Whether a watched stream is shown inside the mixer's window.
    #[cfg(test)]
    pub(super) fn hosts_stream(&self) -> bool {
        self.hosted.is_some()
    }

    fn next(&mut self) -> u64 {
        self.serial += 1;
        self.serial
    }
}

/// What the Voice menu may offer now.
pub(super) fn menu_state(store: &Store, center: &CallCenter, sharing_open: bool) -> VoiceMenu {
    let workspace = store.workspace();
    let current = workspace.current().filter(|room| !room.is_page());
    let call = center.snapshot().call.as_ref();
    let joined = call.filter(|call| model::joined(call.phase));
    let own = actions::self_audio(store, center);
    let dm = current.is_some_and(|room| room.channel.kind.is_dm());
    let streams = joined.map_or_else(Vec::new, |call| {
        let channel = call.target.channel().map(|id| &**id);
        call.participants
            .iter()
            .filter(|p| p.streaming && &p.id != center.self_id())
            .map(|p| {
                let name = model::name_of(store, channel, &p.id);
                (p.id.clone(), name.to_string())
            })
            .collect()
    });
    VoiceMenu {
        join_label: match current {
            Some(room) if dm && room.has_call => "Join call",
            Some(_) if dm => "Start voice call",
            _ => "Join voice",
        },
        join: current
            .filter(|room| actions::can_join(center, room))
            .map(|room| room.channel.id.clone()),
        in_call: center.available() && call.is_some(),
        muted: call
            .filter(|_| center.available() && own.can_toggle_mic)
            .map(|_| own.muted),
        deafened: joined
            .filter(|call| center.available() && !call.server_deafened && own.can_toggle_deafen)
            .map(|_| own.deafened),
        sharing_open,
        can_share: center.available() && joined.is_some_and(|call| can_stream(store, call)),
        streams,
    }
}

/// Whether Go Live is allowed where the call is.
fn can_stream(store: &Store, call: &CallState) -> bool {
    call.target
        .channel()
        .and_then(|id| store.workspace().room(id))
        .is_some_and(|room| room.channel.kind.is_dm() || room.channel.access.stream)
}

impl Shell {
    fn call_event(
        &mut self,
        _: Entity<CallCenter>,
        event: &CallCenterEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            CallCenterEvent::Changed => self.sync_call(cx),
            CallCenterEvent::Notice(text) | CallCenterEvent::Failed(text) => {
                self.tell(text.to_string(), cx);
            }
            _ => {}
        }
    }

    /// Closes what belonged to a call that is gone and opens what a new one brings.
    fn sync_call(&mut self, cx: &mut Context<Self>) {
        let call = self.voice.center.read(cx).snapshot().call.as_ref();
        let muted = call.is_some_and(|call| call.muted);
        let ready = call.is_some_and(|call| call.phase == Phase::Ready);
        let target = call.map(|call| call.target.clone());
        if target == self.voice.call {
            return;
        }
        let before = std::mem::replace(&mut self.voice.call, target.clone());
        // The engine forgot the held key with the call.
        self.voice.talk.on = false;
        self.voice.talk.watch = None;
        if before.is_some() {
            self.close_viewer(true, cx);
            self.close_golive(cx);
            if target.is_none() {
                self.close_mixer(cx);
            }
        }
        if let Some(target) = target {
            if target != CallTarget::Local && !ready {
                self.tell(
                    if muted {
                        "Joining voice muted…"
                    } else {
                        "Joining voice…"
                    },
                    cx,
                );
            }
            if self.store.read(cx).settings().open_mixer {
                self.open_mixer(cx);
            }
        }
        cx.notify();
    }

    fn strip_event(
        &mut self,
        _: &Entity<ConnectedStrip>,
        event: &StripEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            StripEvent::OpenRoom(room) => {
                self.configure_tiles(cx);
                self.voice.tab = None;
                self.open(room.clone(), cx);
                self.focus_room(window, cx);
                cx.notify();
            }
            StripEvent::OpenMixer => self.open_mixer(cx),
            StripEvent::Share => self.go_live(cx),
            StripEvent::OpenSettings => self.open_voice_settings(cx),
        }
    }

    /// Opening the channel from the call widget also brings its tiles back.
    fn configure_tiles(&mut self, cx: &mut Context<Self>) {
        if !self.store.read(cx).settings().voice_tiles {
            self.store.update(cx, |store, cx| {
                store.configure(cx, |settings| settings.voice_tiles = true);
            });
        }
    }

    /// Mute, deafen, the mixer and Go Live, from a shortcut, menu or button.
    pub(super) fn voice_action(&mut self, action: Action, cx: &mut Context<Self>) {
        let center = self.voice.center.clone();
        let store = self.store.clone();
        let in_call = center.read(cx).snapshot().call.is_some();
        match action {
            Action::MuteVoice => {
                actions::self_mute(&store, &center, cx);
                if !in_call {
                    let muted = store.read(cx).settings().join_muted;
                    self.tell(
                        if muted {
                            "Voice will join muted"
                        } else {
                            "Voice will join unmuted"
                        },
                        cx,
                    );
                }
            }
            Action::DeafenVoice => {
                actions::self_deafen(&store, &center, cx);
                if !in_call {
                    let deafened = store.read(cx).settings().join_deafened;
                    self.tell(
                        if deafened {
                            "Voice will join deafened"
                        } else {
                            "Voice will join undeafened"
                        },
                        cx,
                    );
                }
            }
            Action::CallDetails => self.open_mixer(cx),
            Action::ShareScreen => self.go_live(cx),
            _ => {}
        }
    }

    /// A click on a voice channel, or Join: shows it and goes there, leaving another call.
    pub(super) fn join_voice(&mut self, room: Id, window: &mut Window, cx: &mut Context<Self>) {
        self.voice.tab = None;
        self.open(room.clone(), cx);
        self.focus_room(window, cx);
        let voice = self
            .store
            .read(cx)
            .room(&room)
            .is_some_and(|room| room.channel.kind.is_voice());
        let (store, center) = (self.store.clone(), self.voice.center.clone());
        if voice {
            actions::switch(&store, &center, &room, cx);
        } else {
            actions::join(&store, &center, &room, cx);
        }
    }

    /// Watch a stream of our call, chosen from a menu.
    pub(super) fn watch_stream(&mut self, owner: Id, cx: &mut Context<Self>) {
        if !self.showing(&owner, cx) && !self.send_watch(&owner, cx) {
            return;
        }
        self.open_viewer(owner, None, cx);
    }

    fn showing(&self, owner: &Id, cx: &App) -> bool {
        self.voice
            .viewer
            .view()
            .is_some_and(|view| view.read(cx).owner() == owner)
    }

    /// Asks to watch `owner`, or says why not.
    fn send_watch(&mut self, owner: &Id, cx: &mut Context<Self>) -> bool {
        let center = self.voice.center.read(cx);
        let snapshot = center.snapshot();
        let refused = match &snapshot.call {
            _ if !center.available() => model::unavailable_reason(self.store.read(cx), center),
            Some(call) if model::joined(call.phase) => (!call
                .participants
                .iter()
                .any(|p| &p.id == owner && p.streaming))
            .then_some("Stream ended."),
            _ => Some("Join this voice channel to watch."),
        };
        if let Some(reason) = refused {
            self.tell(reason, cx);
            return false;
        }
        if snapshot
            .watching
            .as_ref()
            .is_some_and(|w| &w.owner == owner)
        {
            return true;
        }
        let command = CallCmd::Watch {
            owner: owner.clone(),
        };
        self.voice
            .center
            .update(cx, |center, _| center.send(command))
    }

    /// The names of the people in the call, for the viewer lists.
    fn names(&self, cx: &App) -> Names {
        let store = self.store.read(cx);
        let center = self.voice.center.read(cx);
        let names: HashMap<Id, SharedString> = center
            .snapshot()
            .call
            .iter()
            .flat_map(|call| {
                let channel = call.target.channel().map(|id| &**id);
                call.participants.iter().map(move |p| {
                    let name = model::name_of(store, channel, &p.id);
                    (p.id.clone(), SharedString::from(name.to_string()))
                })
            })
            .collect();
        Rc::new(move |id| names.get(id).cloned())
    }

    /// The name of the channel the call is in.
    fn call_channel(&self, cx: &App) -> String {
        let store = self.store.read(cx);
        let center = self.voice.center.read(cx);
        center
            .snapshot()
            .call
            .as_ref()
            .map(|call| model::call_title(store, call).to_string())
            .unwrap_or_default()
    }

    /// Runs `then` in the main window once the current update is over.
    pub(super) fn in_main(
        &self,
        cx: &mut Context<Self>,
        then: impl FnOnce(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) {
        let (main, shell) = (self.voice.main, cx.weak_entity());
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, cx| {
                let _ = shell.update(cx, |shell, cx| then(shell, window, cx));
            });
        });
    }

    /// Makes a window, its view and the frame around it. `done` gets them once they exist.
    pub(super) fn spawn_window<V: Render>(
        &mut self,
        spec: Spec,
        make: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
        done: impl FnOnce(
            &mut Self,
            WindowHandle<Root>,
            WeakEntity<Hosted>,
            WeakEntity<V>,
            &mut Context<Self>,
        ) + 'static,
        cx: &mut Context<Self>,
    ) {
        let shell = cx.weak_entity();
        let (width, height) = spec.size;
        let bounds = Bounds::centered(None, size(px(width), px(height)), cx);
        let options =
            frame::window_options(&spec.title, bounds, size(px(spec.min.0), px(spec.min.1)));
        type Made<V> = Rc<RefCell<Option<(WeakEntity<Hosted>, WeakEntity<V>)>>>;
        let made: Made<V> = Rc::default();
        let slot = made.clone();
        let opened = cx.open_window(options, move |window, cx| {
            let title = spec.framed.then_some(spec.title);
            let host = cx.new(|cx| Hosted::new(shell, title, spec.escape_closes, window, cx));
            let view = make(window, cx);
            *slot.borrow_mut() = Some((host.downgrade(), view.downgrade()));
            host.update(cx, |host, cx| host.set_content(view.into(), cx));
            if spec.topmost {
                frame::set_topmost(window, true);
            }
            cx.new(|cx| Root::new(host, window, cx))
        });
        cx.spawn(async move |shell, cx| {
            let Ok(window) = opened.await else {
                return;
            };
            let Some((host, view)) = made.take() else {
                return;
            };
            let _ = shell.update(cx, |shell, cx| {
                shell.voice.others.borrow_mut().push(window);
                done(shell, window, host, view, cx);
            });
        })
        .detach();
    }

    /// Brings a view that exists to the user.
    fn reveal<V: 'static>(
        &mut self,
        pane: fn(&Voice) -> &Pane<V>,
        kind: Kind,
        cx: &mut Context<Self>,
    ) {
        match pane(&self.voice) {
            Pane::Window { window, .. } => {
                let window = *window;
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                });
            }
            Pane::Docked { at: Dock::Tab, .. } => {
                self.voice.tab = Some(kind);
                cx.notify();
            }
            _ => {}
        }
    }

    pub(super) fn open_mixer(&mut self, cx: &mut Context<Self>) {
        let center = self.voice.center.read(cx);
        if let Some(reason) = model::unavailable_reason(self.store.read(cx), center) {
            self.tell(reason, cx);
            return;
        }
        if center.snapshot().call.is_none() {
            return;
        }
        if self.voice.mixer.is_open() {
            self.reveal(|voice| &voice.mixer, Kind::Mixer, cx);
            return;
        }
        let (store, center) = (self.store.clone(), self.voice.center.clone());
        let placement_str = store.read(cx).layout().mixer_placement.clone();
        if let Some(at) = Dock::named(&placement_str) {
            let view = cx.new(|cx| Mixer::new(store, center, cx));
            view.update(cx, |view, cx| view.set_docked(true, cx));
            cx.subscribe(&view, Self::mixer_event).detach();
            self.voice.mixer = Pane::Docked { at, view };
            if at == Dock::Tab {
                self.voice.tab = Some(Kind::Mixer);
            } else {
                let below = matches!(placement_str.as_str(), "Below" | "Below2");
                let tertiary = matches!(placement_str.as_str(), "Right2" | "Below2");
                let mut replaced = None;
                self.store.update(cx, |store, cx| {
                    store.edit([], cx, |_, layout| {
                        replaced =
                            self.tiling
                                .place_tool(TileContent::Mixer, below, tertiary, layout);
                    });
                });
                self.handle_displaced_tile(replaced, cx);
                self.update_split_flag();
            }
            cx.notify();
            return;
        }
        let serial = self.voice.next();
        self.voice.mixer = Pane::Opening(serial);
        let spec = Spec {
            title: "Voice mixer - Houki".into(),
            framed: true,
            size: mixer::WINDOW_SIZE,
            min: mixer::MIN_SIZE,
            escape_closes: true,
            topmost: store.read(cx).settings().mixer_on_top,
        };
        self.spawn_window(
            spec,
            move |_, cx| cx.new(|cx| Mixer::new(store, center, cx)),
            move |this, window, host, view, cx| {
                let wanted = matches!(this.voice.mixer, Pane::Opening(s) if s == serial);
                if let Some(entity) = view.upgrade().filter(|_| wanted) {
                    cx.subscribe(&entity, Self::mixer_event).detach();
                    this.voice.mixer = Pane::Window { window, host, view };
                } else {
                    if wanted {
                        this.voice.mixer = Pane::Closed;
                    }
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            },
            cx,
        );
    }

    fn mixer_event(&mut self, view: Entity<Mixer>, event: &MixerEvent, cx: &mut Context<Self>) {
        // A view that was replaced may still be speaking.
        if self.voice.mixer.view().as_ref() != Some(&view) {
            return;
        }
        match event {
            MixerEvent::Close => self.close_mixer(cx),
            MixerEvent::Settings => self.open_voice_settings(cx),
            MixerEvent::Pinned(on) => {
                if let Pane::Window { window, .. } = &self.voice.mixer {
                    let (window, on) = (*window, *on);
                    cx.defer(move |cx| {
                        let _ = window.update(cx, |_, window, _| frame::set_topmost(window, on));
                    });
                }
            }
            MixerEvent::Place(placement) => {
                let placement = *placement;
                self.unhost_stream(cx);
                self.close_mixer(cx);
                self.store.update(cx, |store, cx| {
                    store.edit([], cx, |_, layout| {
                        layout.mixer_placement = placement.into();
                    });
                });
                self.open_mixer(cx);
            }
            MixerEvent::ShowStream(owner) => self.host_stream(owner.clone(), cx),
        }
    }

    pub(super) fn close_mixer(&mut self, cx: &mut Context<Self>) {
        // A stream shown inside the mixer goes with it.
        if self.voice.hosted.is_some() {
            self.close_viewer(false, cx);
        }
        self.voice.mixer.close(cx);
        if self.voice.tab == Some(Kind::Mixer) {
            self.voice.tab = None;
        }
        let mut closed = false;
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                closed = self.tiling.close_content(&TileContent::Mixer, layout);
            });
        });
        if closed {
            self.update_split_flag();
        }
        cx.notify();
    }

    pub(super) fn go_live(&mut self, cx: &mut Context<Self>) {
        if self.voice.golive.is_open() {
            if let Pane::Window { window, .. } = &self.voice.golive {
                let window = *window;
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| window.activate_window());
                });
            }
            return;
        }
        let center = self.voice.center.read(cx);
        let store = self.store.read(cx);
        let refused = match &center.snapshot().call {
            _ if !center.available() => model::unavailable_reason(store, center),
            Some(call) if model::joined(call.phase) && call.target != CallTarget::Local => {
                (!can_stream(store, call)).then_some("You can’t share in this channel.")
            }
            _ => Some("Join a voice channel to go live."),
        };
        if let Some(reason) = refused {
            self.tell(reason, cx);
            return;
        }
        let settings = store.settings().clone();
        let title = go_live_title(&self.call_channel(cx), settings.hide_title);
        let (center, names) = (self.voice.center.clone(), self.names(cx));
        let serial = self.voice.next();
        self.voice.golive = Pane::Opening(serial);
        let spec = Spec {
            title: title.into(),
            framed: true,
            size: GO_LIVE_SIZE,
            min: GO_LIVE_MIN_SIZE,
            escape_closes: false,
            topmost: false,
        };
        self.spawn_window(
            spec,
            move |window, cx| {
                let view =
                    cx.new(|cx| GoLiveView::new(center, &settings, window, cx).with_names(names));
                view.update(cx, |view, cx| view.choose_source(window, cx));
                view
            },
            move |this, window, host, view, cx| {
                let wanted = matches!(this.voice.golive, Pane::Opening(s) if s == serial);
                if let Some(entity) = view.upgrade().filter(|_| wanted) {
                    cx.subscribe(&entity, Self::golive_event).detach();
                    *this.voice.sharing_view.borrow_mut() = Some(view.clone());
                    this.voice.golive = Pane::Window { window, host, view };
                } else {
                    if wanted {
                        this.voice.golive = Pane::Closed;
                    }
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            },
            cx,
        );
    }

    fn golive_event(
        &mut self,
        view: Entity<GoLiveView>,
        event: &GoLiveEvent,
        cx: &mut Context<Self>,
    ) {
        if self.voice.golive.view().as_ref() != Some(&view) {
            return;
        }
        self.close_golive(cx);
        if *event == GoLiveEvent::Ended {
            self.tell("Stream ended.", cx);
        }
    }

    pub(super) fn close_golive(&mut self, cx: &mut Context<Self>) {
        // Stopped now rather than when the view is released.
        if let Some(view) = self.voice.golive.view() {
            view.update(cx, |view, cx| view.shutdown(cx));
        }
        self.voice.golive.close(cx);
        self.voice.sharing_view.borrow_mut().take();
    }

    /// Shows the stream of `owner`, whose `Watch` has been sent.
    pub(super) fn open_viewer(&mut self, owner: Id, volume: Option<i32>, cx: &mut Context<Self>) {
        if self.showing(&owner, cx) {
            self.reveal(|voice| &voice.viewer, Kind::Viewer, cx);
            return;
        }
        // One viewer at a time: the watch that replaces the old one is already sent.
        self.close_viewer(true, cx);
        let settings = self.store.read(cx).settings();
        let hide = settings.hide_title;
        let stored = &self.store.read(cx).layout().stream_placement;
        let placement = PLACEMENTS
            .iter()
            .map(|(value, _)| *value)
            .find(|value| value == stored)
            .unwrap_or("Window");
        let channel = self.call_channel(cx);
        let name = {
            let center = self.voice.center.read(cx);
            let in_channel = center
                .snapshot()
                .call
                .as_ref()
                .and_then(|call| call.target.channel());
            model::name_of(self.store.read(cx), in_channel.map(|id| &**id), &owner).to_string()
        };
        let title = viewer_title(&name, &channel, hide);
        let (center, names) = (self.voice.center.clone(), self.names(cx));
        let make = move |window: &mut Window, cx: &mut App| {
            cx.new(|cx| {
                let mut view = StreamViewer::new(center, owner, name, window, cx).with_names(names);
                view.set_placement(placement, cx);
                if let Some(volume) = volume {
                    view.adopt_volume(volume, cx);
                }
                view
            })
        };
        let serial = self.voice.next();
        self.voice.viewer = Pane::Opening(serial);
        if let Some(at) = Dock::named(placement) {
            self.in_main(cx, move |this, window, cx| {
                if !matches!(this.voice.viewer, Pane::Opening(s) if s == serial) {
                    return;
                }
                let view = make(window, cx);
                view.update(cx, |view, cx| view.set_docked(true, cx));
                cx.subscribe(&view, Self::viewer_event).detach();
                this.voice.viewer = Pane::Docked { at, view };
                if at == Dock::Tab {
                    this.voice.tab = Some(Kind::Viewer);
                } else {
                    let below = matches!(placement, "Below" | "Below2");
                    let tertiary = matches!(placement, "Right2" | "Below2");
                    let mut replaced = None;
                    this.store.update(cx, |store, cx| {
                        store.edit([], cx, |_, layout| {
                            replaced = this.tiling.place_tool(
                                TileContent::Viewer,
                                below,
                                tertiary,
                                layout,
                            );
                        });
                    });
                    this.handle_displaced_tile(replaced, cx);
                    this.update_split_flag();
                }
                cx.notify();
            });
            return;
        }
        let spec = Spec {
            title: title.into(),
            framed: true,
            size: VIEWER_SIZE,
            min: VIEWER_MIN_SIZE,
            escape_closes: false,
            topmost: false,
        };
        self.spawn_window(
            spec,
            make,
            move |this, window, host, view, cx| {
                let wanted = matches!(this.voice.viewer, Pane::Opening(s) if s == serial);
                if let Some(entity) = view.upgrade().filter(|_| wanted) {
                    cx.subscribe(&entity, Self::viewer_event).detach();
                    this.voice.viewer = Pane::Window { window, host, view };
                } else {
                    if wanted {
                        this.voice.viewer = Pane::Closed;
                    }
                    let _ = window.update(cx, |_, window, _| window.remove_window());
                }
            },
            cx,
        );
    }

    fn viewer_event(
        &mut self,
        view: Entity<StreamViewer>,
        event: &ViewerEvent,
        cx: &mut Context<Self>,
    ) {
        if self.voice.viewer.view().as_ref() != Some(&view) {
            return;
        }
        match event {
            ViewerEvent::Close => self.close_viewer(false, cx),
            ViewerEvent::Ended => {
                self.close_viewer(false, cx);
                self.tell("Stream ended.", cx);
            }
            ViewerEvent::Move(placement) => {
                let placement = *placement;
                let owner = view.read(cx).owner().clone();
                let volume = view.read(cx).volume();
                self.close_viewer(true, cx);
                self.store.update(cx, |store, cx| {
                    store.edit([], cx, |_, layout| {
                        layout.stream_placement = placement.into();
                    });
                });
                self.open_viewer(owner, Some(volume), cx);
            }
        }
    }

    /// Closes the viewer. `keep` leaves the watch running, for a view about to replace
    /// this one or a call that is already gone.
    pub(super) fn close_viewer(&mut self, keep: bool, cx: &mut Context<Self>) {
        if let Some(view) = self.voice.viewer.view() {
            view.update(cx, |view, cx| {
                if keep {
                    view.detach();
                } else {
                    view.shutdown(cx);
                }
            });
        }
        if let Some(width) = self.voice.hosted.take() {
            // The window is the mixer's: only the stream leaves it.
            if let Pane::Window { window, host, .. } =
                std::mem::replace(&mut self.voice.viewer, Pane::Closed)
            {
                let _ = host.update(cx, |host, cx| host.show(None, cx));
                cx.defer(move |cx| {
                    let _ = window.update(cx, |_, window, _| {
                        let height = window.viewport_size().height;
                        window.resize(size(width, height));
                    });
                });
            }
        }
        self.voice.viewer.close(cx);
        if self.voice.tab == Some(Kind::Viewer) {
            self.voice.tab = None;
        }
        let mut closed = false;
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                closed = self.tiling.close_content(&TileContent::Viewer, layout);
            });
        });
        if closed {
            self.update_split_flag();
        }
        cx.notify();
    }

    /// The mixer's "Screen share": the stream inside the mixer's window, or where streams
    /// are placed when the mixer is docked.
    fn host_stream(&mut self, owner: Id, cx: &mut Context<Self>) {
        let Pane::Window { window, host, .. } = &self.voice.mixer else {
            self.watch_stream(owner, cx);
            return;
        };
        let (window, host) = (*window, host.clone());
        if !self.send_watch(&owner, cx) {
            return;
        }
        self.close_viewer(true, cx);
        let channel = self
            .voice
            .center
            .read(cx)
            .snapshot()
            .call
            .as_ref()
            .and_then(|call| call.target.channel().cloned());
        let name = model::name_of(self.store.read(cx), channel.as_deref(), &owner).to_string();
        let (center, names) = (self.voice.center.clone(), self.names(cx));
        let serial = self.voice.next();
        self.voice.viewer = Pane::Opening(serial);
        let shell = cx.weak_entity();
        cx.defer(move |cx| {
            let handle = window;
            let _ = handle.update(cx, |_, window, cx| {
                let _ = shell.update(cx, |this, cx| {
                    if !matches!(this.voice.viewer, Pane::Opening(s) if s == serial) {
                        return;
                    }
                    let view = cx.new(|cx| {
                        StreamViewer::new(center, owner, name, window, cx).with_names(names)
                    });
                    view.update(cx, |view, cx| view.set_docked(true, cx));
                    cx.subscribe(&view, Self::viewer_event).detach();
                    let before = window.viewport_size();
                    this.voice.hosted = Some(before.width);
                    window.resize(size(before.width.max(px(HOSTING_WIDTH)), before.height));
                    this.voice.viewer = Pane::Window {
                        window: handle,
                        host: host.clone(),
                        view: view.downgrade(),
                    };
                    let _ = host.update(cx, |host, cx| host.show(Some(view.into()), cx));
                });
            });
        });
    }

    /// Sends a stream shown inside the mixer back to where streams are placed.
    pub(super) fn unhost_stream(&mut self, cx: &mut Context<Self>) {
        if self.voice.hosted.is_none() {
            return;
        }
        let Some(view) = self.voice.viewer.view() else {
            self.close_viewer(false, cx);
            return;
        };
        let owner = view.read(cx).owner().clone();
        let volume = view.read(cx).volume();
        self.close_viewer(true, cx);
        self.open_viewer(owner, Some(volume), cx);
    }

    // Push to talk.

    /// Replaces the keyboard, for tests.
    #[cfg(test)]
    pub(super) fn set_talk_probe(&mut self, probe: KeyProbe) {
        self.voice.talk.probe = probe;
    }

    /// The talk key, while holding it would open the microphone.
    fn talk_key(&self, cx: &App) -> Option<Key> {
        let center = self.voice.center.read(cx);
        let call = center.snapshot().call.as_ref()?;
        let audio = &self.store.read(cx).settings().audio;
        // A key being chosen in Preferences is not speech.
        let choosing = self
            .preferences
            .view()
            .is_some_and(|view| view.read(cx).capturing_key(cx));
        (center.available() && !call.muted && audio.mode == MicMode::PushToTalk && !choosing)
            .then_some(audio.talk_key)
    }

    /// Wayland only shows us our own windows' keys, so push to talk in the background is a
    /// shortcut the desktop holds for us. Does nothing elsewhere.
    #[cfg(target_os = "linux")]
    pub(super) fn sync_background_talk(&self, cx: &App) {
        if !self.interactive {
            return;
        }
        let audio = &self.store.read(cx).settings().audio;
        let key = (audio.mode == MicMode::PushToTalk && audio.background_ptt)
            .then(|| audio.talk_key.talk_virtual_key())
            .flatten();
        aaacord_session::calls::keyboard::set_background(key);
    }

    /// A key went down in one of our windows. True when it is the talk key in use.
    pub(super) fn talk_down(&mut self, event: &KeyDownEvent, cx: &mut Context<Self>) -> bool {
        take_in_keys();
        let Some(key) = self.talk_key(cx) else {
            return false;
        };
        let held = (self.voice.talk.probe)();
        if talk_key::judge(Some(&event.keystroke.key), &held) != Captured::Key(key) {
            return false;
        }
        self.voice.talk.down = true;
        // A repeat neither starts nor sends again.
        if !event.is_held {
            self.start_talking(cx);
        }
        true
    }

    pub(super) fn talk_up(&mut self, token: &str, cx: &mut Context<Self>) {
        take_in_keys();
        let key = self.store.read(cx).settings().audio.talk_key;
        let held = (self.voice.talk.probe)();
        if talk_key::judge(Some(token), &held) == Captured::Key(key) || !held.contains(&key) {
            self.stop_talking(cx);
        }
    }

    /// Modifiers and Caps Lock arrive only as a change, not as a key.
    pub(super) fn talk_modifiers(&mut self, cx: &mut Context<Self>) {
        take_in_keys();
        let key = self.store.read(cx).settings().audio.talk_key;
        let held = (self.voice.talk.probe)().contains(&key);
        let was = std::mem::replace(&mut self.voice.talk.down, held);
        let modifier = matches!(
            key,
            Key::LEFT_SHIFT
                | Key::RIGHT_SHIFT
                | Key::LEFT_CTRL
                | Key::RIGHT_CTRL
                | Key::RIGHT_ALT
                | Key::CAPS_LOCK
        );
        if !held {
            self.stop_talking(cx);
        } else if modifier && !was && self.talk_key(cx).is_some() {
            self.start_talking(cx);
        }
    }

    fn start_talking(&mut self, cx: &mut Context<Self>) {
        if self.voice.talk.on
            || !self
                .voice
                .center
                .update(cx, |center, _| center.send(CallCmd::Talk(true)))
        {
            return;
        }
        self.voice.talk.on = true;
        self.voice.talk.watch = Some(cx.spawn(async move |shell, cx| {
            loop {
                cx.background_executor().timer(TALK_POLL).await;
                let held = shell.update(cx, |shell, cx| {
                    let key = shell.store.read(cx).settings().audio.talk_key;
                    let held = (shell.voice.talk.probe)().contains(&key);
                    if !held {
                        shell.voice.talk.down = false;
                        shell.send_talk_off(cx);
                    }
                    held
                });
                if !matches!(held, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn send_talk_off(&mut self, cx: &mut Context<Self>) {
        if std::mem::take(&mut self.voice.talk.on) {
            self.voice
                .center
                .update(cx, |center, _| center.send(CallCmd::Talk(false)));
        }
    }

    fn stop_talking(&mut self, cx: &mut Context<Self>) {
        self.voice.talk.watch = None;
        self.send_talk_off(cx);
    }

    // Focus.

    /// One of our windows gained or lost focus.
    pub(super) fn window_focus(&mut self, id: WindowId, active: bool, cx: &mut Context<Self>) {
        take_in_keys();
        if active {
            self.voice.focused.insert(id);
        } else {
            self.voice.focused.remove(&id);
            self.voice.talk.down = false;
            self.stop_talking(cx);
        }
        self.report_focus(cx);
    }

    /// Ends what was going on in a window of the call the user closed from its caption, as
    /// its own button would. The views stop on release too, which has usually happened by
    /// now; asking again sends nothing.
    fn call_window_gone(&mut self, id: WindowId, cx: &mut Context<Self>) {
        if self.voice.golive.in_window(id) {
            self.close_golive(cx);
            cx.notify();
        }
        // First, as the stream may be inside the mixer's window.
        if self.voice.viewer.in_window(id) {
            self.close_viewer(false, cx);
        }
        if self.voice.mixer.in_window(id) {
            self.close_mixer(cx);
        }
    }

    fn window_gone(&mut self, id: WindowId, cx: &mut Context<Self>) {
        self.voice
            .others
            .borrow_mut()
            .retain(|window| window.window_id() != id);
        self.call_window_gone(id, cx);
        if self.pinned.in_window(id) {
            self.pinned = Pane::Closed;
            self.sync_pinned_indicator(cx);
        }
        if self.message_log.in_window(id) {
            self.message_log = Pane::Closed;
        }
        if self.toast.in_window(id) {
            self.toast = Pane::Closed;
            self.toast_dismiss = None;
        }
        if self.voice.focused.remove(&id) {
            self.voice.talk.down = false;
            self.stop_talking(cx);
            self.report_focus(cx);
        }
    }

    fn report_focus(&mut self, cx: &mut Context<Self>) {
        let focused = !self.voice.focused.is_empty();
        self.store
            .update(cx, |store, _| store.set_call_focus(focused));
    }

    #[cfg(test)]
    pub(super) fn has_focus(&self) -> bool {
        !self.voice.focused.is_empty()
    }

    // Main window.

    /// Buttons in the tab bar for the panes docked as tabs.
    pub(super) fn dock_tabs(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let mut tabs = Vec::new();
        let mixer = self.voice.mixer.docked(Dock::Tab).is_some();
        let viewer = self.voice.viewer.docked(Dock::Tab).map(|view| {
            let owner = view.read(cx).owner().clone();
            let name = (self.names(cx))(&owner).unwrap_or_else(|| "Live".into());
            format!("{name}’s stream")
        });
        let buttons = [
            mixer.then(|| (Kind::Mixer, "mixer-tab", SharedString::from("Voice mixer"))),
            viewer.map(|name| (Kind::Viewer, "stream-tab", name.into())),
        ];
        for (kind, id, label) in buttons.into_iter().flatten() {
            tabs.push(
                Button::new(id, label)
                    .flat()
                    .toggled(self.voice.tab == Some(kind))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.voice.tab = Some(kind);
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        tabs
    }

    /// The pane standing in for the conversation.
    pub(super) fn tab_pane(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        match self.voice.tab? {
            Kind::Mixer => self
                .voice
                .mixer
                .docked(Dock::Tab)
                .map(|view| self.framed_pane(Kind::Mixer, view.into(), cx)),
            Kind::Viewer => self
                .voice
                .viewer
                .docked(Dock::Tab)
                .map(|view| self.framed_pane(Kind::Viewer, view.into(), cx)),
        }
    }

    /// The docked view for a `TileContent::Mixer` or `TileContent::Viewer` slot.
    pub(super) fn docked_tool_view(&self, content: &TileContent) -> Option<AnyView> {
        match content {
            TileContent::Mixer => match &self.voice.mixer {
                Pane::Docked { at, view } if *at != Dock::Tab => Some(view.clone().into()),
                _ => None,
            },
            TileContent::Viewer => match &self.voice.viewer {
                Pane::Docked { at, view } if *at != Dock::Tab => Some(view.clone().into()),
                _ => None,
            },
            _ => None,
        }
    }

    /// Moves a docked voice tool pane to a tab when displaced by another split.
    pub(super) fn move_docked_tool_to_tab(&mut self, content: TileContent, cx: &mut Context<Self>) {
        match content {
            TileContent::Mixer => {
                if let Pane::Docked { view, .. } =
                    std::mem::replace(&mut self.voice.mixer, Pane::Closed)
                {
                    self.voice.mixer = Pane::Docked {
                        at: Dock::Tab,
                        view,
                    };
                    self.store.update(cx, |store, cx| {
                        store.edit([], cx, |_, layout| {
                            layout.mixer_placement = "Tab".into();
                        });
                    });
                    self.voice.tab = Some(Kind::Mixer);
                    cx.notify();
                }
            }
            TileContent::Viewer => {
                if let Pane::Docked { view, .. } =
                    std::mem::replace(&mut self.voice.viewer, Pane::Closed)
                {
                    self.voice.viewer = Pane::Docked {
                        at: Dock::Tab,
                        view,
                    };
                    self.store.update(cx, |store, cx| {
                        store.edit([], cx, |_, layout| {
                            layout.stream_placement = "Tab".into();
                        });
                    });
                    self.voice.tab = Some(Kind::Viewer);
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// A docked view under a caption that closes it.
    fn framed_pane(&self, kind: Kind, view: AnyView, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let (title, close) = match kind {
            Kind::Mixer => ("Voice mixer", "Close mixer"),
            Kind::Viewer => ("Stream", "Stop watching"),
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w_0()
            .min_h_0()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_between()
                    .pl(px(8.))
                    .bg(c.bar)
                    .border_b_1()
                    .border_color(c.line)
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(title)
                    .child(
                        Button::glyph(close, glyph::CAPTION_CLOSE, close)
                            .height(px(22.))
                            .on_click(cx.listener(move |this, _, _, cx| match kind {
                                Kind::Mixer => this.close_mixer(cx),
                                Kind::Viewer => this.close_viewer(false, cx),
                            })),
                    ),
            )
            .child(div().flex_1().min_h_0().child(view))
            .into_any_element()
    }
}

impl Preferences {
    /// Whether the talk key or a keyboard shortcut is being chosen.
    pub(super) fn capturing_key(&self, cx: &App) -> bool {
        self.capturing_shortcut()
            || self
                .voice_page()
                .is_some_and(|voice| voice.read(cx).capturing())
    }
}
