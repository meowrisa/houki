//! The call views in a test window, against a sink that only records.

use super::{memo::MemoState, ring::Ringing, *};
use crate::store::{Store, StoreEvent};
use aaacord_session::calls::contract::{
    CallCmd, CallSnapshot, CallState, CallTarget, CallUpdate, DeviceList, Participant, Phase,
    StartOptions,
};
use aaacord_state::{
    Settings,
    settings::{MicMode, VoiceOptions},
    shortcuts::{Action, Chord, Key, Mods},
    workspace::DM_GROUP_ID,
};
use aaacord_types::{Id, RoomKind, VoiceMember};
use aaacord_voice::cues::Cue;
use gpui::{
    AnyView, AppContext as _, Context, Entity, IntoElement, Modifiers, ParentElement as _, Render,
    Styled as _, TestAppContext, VisualTestContext, Window, div, px, size,
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

const LOUNGE: &str = "studio/lounge";

/// Shows one view, or nothing, and counts how often the window was drawn.
struct Host {
    children: Vec<AnyView>,
    frames: Rc<Cell<usize>>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        self.frames.set(self.frames.get() + 1);
        div()
            .size_full()
            .flex()
            .flex_col()
            .children(self.children.clone())
    }
}

struct Rig<'a> {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    host: Entity<Host>,
    frames: Rc<Cell<usize>>,
    sent: Rc<RefCell<Vec<String>>>,
    cx: &'a mut VisualTestContext,
}

impl Rig<'_> {
    /// Runs what is pending. A test window is drawn at the end of a flush, so state that a
    /// frame stopped using is released by the next one.
    fn settle(&mut self) {
        self.cx.run_until_parked();
        // Through the app, so this works after the window has closed.
        std::ops::DerefMut::deref_mut(&mut *self.cx).update(|_| {});
        self.cx.run_until_parked();
    }

    /// The commands sent since the last call.
    fn take(&mut self) -> Vec<String> {
        self.settle();
        std::mem::take(&mut *self.sent.borrow_mut())
    }

    fn sent(&mut self, expected: &[CallCmd]) {
        let expected: Vec<String> = expected.iter().map(|c| format!("{c:?}")).collect();
        assert_eq!(self.take(), expected);
    }

    fn show<V: Render>(&mut self, view: &Entity<V>) {
        let view: AnyView = view.clone().into();
        self.host.update(self.cx, |host, cx| {
            host.children = vec![view];
            cx.notify();
        });
        self.settle();
    }

    fn hide(&mut self) {
        self.host.update(self.cx, |host, cx| {
            host.children.clear();
            cx.notify();
        });
        self.settle();
    }

    fn click(&mut self, probe: &'static str) {
        let bounds = self
            .cx
            .debug_bounds(probe)
            .unwrap_or_else(|| panic!("{probe} is not drawn"));
        self.cx
            .simulate_click(bounds.center(), Modifiers::default());
        self.settle();
    }

    fn drawn(&mut self, probe: &'static str) -> bool {
        self.cx.debug_bounds(probe).is_some()
    }

    fn apply(&mut self, update: CallUpdate) {
        self.center
            .update(self.cx, |center, cx| center.apply(update, cx));
        self.cx.run_until_parked();
    }

    fn snapshot(&mut self, snapshot: CallSnapshot) {
        self.apply(CallUpdate::Snapshot(Arc::new(snapshot)));
    }

    fn call(&mut self, call: CallState) {
        self.snapshot(CallSnapshot {
            call: Some(call),
            ..CallSnapshot::default()
        });
    }

    fn settings(&mut self) -> Settings {
        self.store.read_with(self.cx, |s, _| s.settings().clone())
    }

    fn configure(&mut self, change: impl FnOnce(&mut Settings)) {
        self.store.update(self.cx, |s, cx| s.configure(cx, change));
        self.cx.run_until_parked();
    }

    fn open(&mut self, room: &str) {
        let room = room.to_string();
        self.store.update(self.cx, |store, cx| {
            store.edit([StoreEvent::Tabs], cx, |space, layout| {
                assert!(space.open(&room, layout) || space.current_id().is_some());
            });
        });
        self.cx.run_until_parked();
    }

    fn advance(&mut self, by: Duration) {
        self.cx.executor().advance_clock(by);
        self.cx.run_until_parked();
    }

    /// The demo's first DM.
    fn dm(&mut self) -> Id {
        self.store.read_with(self.cx, |store, _| {
            let space = store.workspace();
            let group = space.group(DM_GROUP_ID).expect("demo DMs");
            group
                .rooms
                .iter()
                .find(|id| {
                    space
                        .room(id)
                        .is_some_and(|r| r.channel.kind == RoomKind::Dm)
                })
                .cloned()
                .expect("a demo DM")
        })
    }
}

/// A demo store with a recording sink in place of the engine, or no engine at all.
fn rig(cx: &mut TestAppContext, connected: bool) -> Rig<'_> {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::install(cx, Default::default(), false);
        crate::ui::init(cx);
    });
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let center = cx.new(|_| CallCenter::default());
    let sent = Rc::new(RefCell::new(Vec::new()));
    if connected {
        let log = sent.clone();
        let me = store.read_with(cx, |s, _| s.workspace().id().clone());
        center.update(cx, |center, cx| {
            center.connect(
                me,
                Some(Box::new(move |c| log.borrow_mut().push(format!("{c:?}")))),
                cx,
            )
        });
    }
    let frames = Rc::new(Cell::new(0));
    let counted = frames.clone();
    let (host, cx) = cx.add_window_view(move |_, _| Host {
        children: Vec::new(),
        frames: counted,
    });
    cx.simulate_resize(size(px(900.), px(800.)));
    Rig {
        store,
        center,
        host,
        frames,
        sent,
        cx,
    }
}

fn person(id: &str) -> Participant {
    Participant {
        id: id.into(),
        speaking: false,
        muted: false,
        deafened: false,
        streaming: false,
        volume: 100,
    }
}

fn lounge_call() -> CallState {
    CallState {
        target: CallTarget::Guild {
            guild: "studio".into(),
            channel: LOUNGE.into(),
        },
        phase: Phase::Ready,
        started_at: Some(Instant::now()),
        latency_ms: Some(42),
        muted: false,
        deafened: false,
        server_muted: false,
        server_deafened: false,
        can_toggle_mic: true,
        can_toggle_deafen: true,
        speaking: false,
        ringing_out: false,
        participants: vec![person("Mika"), person("Tess")],
    }
}

fn join_lounge(options: StartOptions) -> CallCmd {
    CallCmd::Join {
        target: CallTarget::Guild {
            guild: "studio".into(),
            channel: LOUNGE.into(),
        },
        options,
    }
}

const SPEAKING: StartOptions = StartOptions {
    can_speak: true,
    muted: false,
    deafened: false,
    watch: false,
};

fn memo_data() -> CallCenterMemo {
    (Arc::from(vec![1u8; 2048]), 1.5, Arc::from(vec![100u8; 64]))
}

type CallCenterMemo = (Arc<[u8]>, f64, Arc<[u8]>);

// Stage and joining.

#[gpui::test]
fn joining_takes_a_click_and_sends_the_saved_volumes(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.store.update(rig.cx, |store, cx| {
        store.edit([], cx, |_, layout| {
            layout.volumes.insert("Mika".into(), 150);
        });
    });
    rig.open(LOUNGE);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let stage = rig.cx.new(|cx| VoiceStage::new(store, center, cx));
    rig.show(&stage);
    rig.sent(&[]);
    let button = rig.cx.debug_bounds("stage-join").expect("a join button");
    rig.cx
        .simulate_mouse_move(button.center(), None, Modifiers::default());
    rig.sent(&[]);
    rig.click("stage-join");
    rig.sent(&[
        join_lounge(SPEAKING),
        CallCmd::Volume {
            user: "Mika".into(),
            percent: 150,
        },
    ]);
}

#[gpui::test]
fn the_join_state_follows_the_settings(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.configure(|s| s.join_deafened = true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    rig.cx.update(|_, cx| {
        assert!(actions::join(&store, &center, LOUNGE, cx));
        // Not a voice room.
        assert!(!actions::join(&store, &center, "studio/general", cx));
    });
    rig.sent(&[join_lounge(StartOptions {
        muted: true,
        deafened: true,
        ..SPEAKING
    })]);
}

#[gpui::test]
fn a_dm_is_called_as_a_private_channel(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let id = dm.clone();
    rig.cx.update(|_, cx| {
        assert!(start_call_button(&store, &center, &id, cx).is_some());
        assert!(start_call_button(&store, &center, LOUNGE, cx).is_none());
        assert!(actions::join(&store, &center, &id, cx));
    });
    rig.sent(&[CallCmd::Join {
        target: CallTarget::Private { channel: dm },
        options: SPEAKING,
    }]);
}

#[gpui::test]
fn without_an_engine_nothing_can_be_started(cx: &mut TestAppContext) {
    let mut rig = rig(cx, false);
    rig.open(LOUNGE);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let stage = rig.cx.new(|cx| VoiceStage::new(store, center, cx));
    rig.show(&stage);
    rig.click("stage-join");
    rig.sent(&[]);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    rig.cx.update(|_, cx| {
        let s = store.read(cx);
        let room = s.workspace().room(LOUNGE).expect("lounge");
        assert_eq!(
            actions::join_blocked(s, center.read(cx), room),
            Some("Voice is unavailable in the demo.")
        );
        assert!(!actions::join(&store, &center, LOUNGE, cx));
    });
    // The mixer keeps no volume it cannot apply.
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let mixer = rig.cx.new(|cx| Mixer::new(store, center, cx));
    mixer.update(rig.cx, |m, cx| m.set_volume("Mika".into(), 150, cx));
    rig.show(&mixer);
    assert!(
        rig.store
            .read_with(rig.cx, |s, _| s.layout().volumes.is_empty())
    );
    // Memo and microphone test refuse too.
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let dm = rig.dm();
    let memo = rig.cx.new(|cx| MemoPanel::new(store, center, dm, cx));
    rig.show(&memo);
    rig.click("memo-record");
    memo.update(rig.cx, |m, cx| m.record(cx));
    assert!(memo.read_with(rig.cx, |m, _| matches!(m.state(), MemoState::Idle)));
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let page = rig.cx.new(|cx| VoicePreferences::new(store, center, cx));
    page.update(rig.cx, |p, cx| p.toggle_test(cx));
    assert!(!page.read_with(rig.cx, |p, _| p.testing()));
    rig.sent(&[]);
}

fn add_locked_voice_channel(rig: &mut Rig) {
    rig.store.update(rig.cx, |store, cx| {
        store.edit([StoreEvent::Sidebar], cx, |space, _| {
            let mut channel = aaacord_types::Channel::new(
                "studio/locked",
                "Locked",
                aaacord_types::RoomKind::Voice,
            );
            channel.guild_id = Some("studio".into());
            channel.access.join = false;
            space.add_channel("studio", channel);
        });
    });
    rig.cx.run_until_parked();
}

#[gpui::test]
fn a_locked_voice_channel_says_why_it_cannot_be_joined_or_switched(cx: &mut TestAppContext) {
    {
        let mut offline = rig(cx, false);
        add_locked_voice_channel(&mut offline);
        let (store, center) = (offline.store.clone(), offline.center.clone());
        offline.cx.update(|_, cx| {
            let s = store.read(cx);
            let c = center.read(cx);
            let room = s.workspace().room("studio/locked").expect("locked room");
            assert_eq!(
                actions::join_blocked(s, c, room),
                Some(actions::LOCKED_REASON)
            );
            assert_eq!(
                actions::switch_blocked(s, c, room),
                Some(actions::LOCKED_REASON)
            );
            assert!(!actions::join(&store, &center, "studio/locked", cx));
            assert!(!actions::switch(&store, &center, "studio/locked", cx));
        });
        offline.sent(&[]);
    }

    // While connected to another call, the locked room still says it is locked.
    let mut connected = rig(cx, true);
    add_locked_voice_channel(&mut connected);
    connected.call(lounge_call());
    connected.take();
    let (store, center) = (connected.store.clone(), connected.center.clone());
    connected.cx.update(|_, cx| {
        let s = store.read(cx);
        let c = center.read(cx);
        let room = s.workspace().room("studio/locked").expect("locked room");
        assert_eq!(
            actions::join_blocked(s, c, room),
            Some(actions::LOCKED_REASON)
        );
        assert_eq!(
            actions::switch_blocked(s, c, room),
            Some(actions::LOCKED_REASON)
        );
        assert!(!actions::join(&store, &center, "studio/locked", cx));
        assert!(!actions::switch(&store, &center, "studio/locked", cx));
    });
    connected.sent(&[]);
}

#[gpui::test]
fn watching_from_outside_joins_muted_then_watches_once(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.store.update(rig.cx, |store, cx| {
        store.edit([StoreEvent::Sidebar], cx, |space, _| {
            let room = space.room_mut(LOUNGE).expect("lounge");
            room.listeners.insert(
                "Mika".into(),
                VoiceMember {
                    id: "Mika".into(),
                    name: "Mika".into(),
                    streaming: true,
                    ..VoiceMember::default()
                },
            );
        });
    });
    rig.open(LOUNGE);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let stage = rig.cx.new(|cx| VoiceStage::new(store, center, cx));
    rig.show(&stage);
    rig.sent(&[]);
    rig.click("watch-Mika");
    rig.sent(&[join_lounge(StartOptions {
        muted: true,
        watch: true,
        ..SPEAKING
    })]);
    let mut call = lounge_call();
    call.phase = Phase::Connecting;
    call.muted = true;
    rig.call(call.clone());
    rig.sent(&[]);
    call.phase = Phase::Ready;
    call.participants[0].streaming = true;
    rig.call(call.clone());
    rig.sent(&[CallCmd::Watch {
        owner: "Mika".into(),
    }]);
    call.latency_ms = Some(50);
    rig.call(call);
    rig.sent(&[]);
}

#[gpui::test]
fn the_tile_toggle_is_a_setting_and_sends_nothing(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.open(LOUNGE);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let stage = rig.cx.new(|cx| VoiceStage::new(store, center, cx));
    rig.show(&stage);
    rig.call(lounge_call());
    let before = rig.settings().voice_tiles;
    assert_eq!(rig.drawn("tile-Mika"), before);
    rig.click("stage-toggle");
    assert_eq!(rig.settings().voice_tiles, !before);
    assert_eq!(rig.drawn("tile-Mika"), !before);
    rig.sent(&[]);
}

// Strip and ringing.

#[gpui::test]
fn strip_buttons_send_one_command_each(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let strip = rig.cx.new(|cx| ConnectedStrip::new(store, center, cx));
    rig.show(&strip);
    assert!(!rig.drawn("strip-leave"), "nothing without a call");
    rig.call(lounge_call());
    rig.sent(&[CallCmd::Meters(true)]);
    rig.click("strip-mute");
    rig.sent(&[CallCmd::Mute(true)]);
    rig.click("strip-deafen");
    rig.sent(&[CallCmd::Deafen(true)]);
    // The demo room grants no streaming, so Go Live is disabled.
    rig.click("strip-share");
    rig.sent(&[]);
    rig.click("strip-leave");
    rig.sent(&[CallCmd::Leave]);
    rig.snapshot(CallSnapshot {
        call: Some(lounge_call()),
        sharing: Some(aaacord_session::calls::contract::StreamState {
            owner: "demo".into(),
            phase: aaacord_session::calls::contract::StreamPhase::Live,
            source: None,
            sound: false,
            viewers: Vec::new(),
            size: None,
        }),
        ..CallSnapshot::default()
    });
    rig.click("strip-share");
    rig.sent(&[CallCmd::StopStream]);
}

#[gpui::test]
fn a_server_mute_disables_the_microphone_button(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let strip = rig.cx.new(|cx| ConnectedStrip::new(store, center, cx));
    rig.show(&strip);
    let mut call = lounge_call();
    call.server_muted = true;
    call.muted = true;
    call.can_toggle_mic = false;
    rig.call(call);
    rig.take();
    rig.click("strip-mute");
    rig.sent(&[]);
}

#[gpui::test]
fn bottom_icons_change_the_join_state_outside_a_call(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    rig.cx
        .update(|_, cx| actions::self_deafen(&store, &center, cx));
    let settings = rig.settings();
    assert!(settings.join_muted && settings.join_deafened);
    rig.cx
        .update(|_, cx| actions::self_mute(&store, &center, cx));
    let settings = rig.settings();
    assert!(!settings.join_muted && !settings.join_deafened);
    // Nothing drives a call: only one sound for each click.
    rig.sent(&[CallCmd::Cue(Cue::Deafen), CallCmd::Cue(Cue::Undeafen)]);
    for _ in 0..2 {
        rig.cx
            .update(|_, cx| actions::self_mute(&store, &center, cx));
    }
    rig.sent(&[CallCmd::Cue(Cue::Mute), CallCmd::Cue(Cue::Unmute)]);
    rig.call(lounge_call());
    rig.cx
        .update(|_, cx| actions::self_mute(&store, &center, cx));
    rig.sent(&[CallCmd::Mute(true)]);
}

#[gpui::test]
fn an_incoming_ring_is_answered_or_declined_by_click(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let ring = rig.cx.new(|cx| RingBar::new(store, center, cx));
    rig.show(&ring);
    assert!(!rig.drawn("ring-answer"));
    let incoming = CallSnapshot {
        incoming: Some(dm.clone()),
        ..CallSnapshot::default()
    };
    rig.snapshot(incoming.clone());
    rig.sent(&[]);
    assert!(rig.cx.update(|window, cx| window.focused(cx)).is_none());
    rig.click("ring-decline");
    rig.sent(&[CallCmd::Decline {
        channel: dm.clone(),
    }]);
    rig.click("ring-answer");
    rig.sent(&[CallCmd::Answer {
        channel: dm.clone(),
        options: SPEAKING,
    }]);
    let current = rig
        .store
        .read_with(rig.cx, |s, _| s.workspace().current_id().cloned());
    assert_eq!(
        current,
        Some(dm.clone()),
        "answering opens the conversation"
    );

    // In another call, Answer is disabled.
    rig.snapshot(CallSnapshot {
        call: Some(lounge_call()),
        ..incoming
    });
    rig.click("ring-answer");
    rig.sent(&[]);
}

#[gpui::test]
fn an_outgoing_ring_can_be_cancelled(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let ring = rig.cx.new(|cx| RingBar::new(store, center, cx));
    rig.show(&ring);
    let mut call = lounge_call();
    call.target = CallTarget::Private { channel: dm };
    call.phase = Phase::WaitingForPeers;
    call.ringing_out = true;
    rig.call(call);
    assert!(matches!(
        ring.read_with(rig.cx, |r, cx| r.ringing(cx)),
        Some(Ringing::Outgoing { .. })
    ));
    rig.click("ring-cancel");
    rig.sent(&[CallCmd::Leave]);
}

// Meters and timers.

#[gpui::test]
fn meters_are_released_when_the_views_are_hidden(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let strip = rig.cx.new(|cx| ConnectedStrip::new(store, center, cx));
    rig.call(lounge_call());
    rig.sent(&[]);
    rig.show(&strip);
    rig.sent(&[CallCmd::Meters(true)]);
    rig.hide();
    rig.sent(&[CallCmd::Meters(false)]);
    rig.show(&strip);
    rig.sent(&[CallCmd::Meters(true)]);
    // A muted microphone has nothing to show.
    let mut call = lounge_call();
    call.muted = true;
    rig.call(call);
    rig.sent(&[CallCmd::Meters(false)]);
}

#[gpui::test]
fn the_mixer_releases_meters_when_its_window_closes(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let mixer = rig.cx.new(|cx| Mixer::new(store, center, cx));
    rig.call(lounge_call());
    rig.show(&mixer);
    rig.sent(&[CallCmd::Meters(true)]);
    rig.cx.update(|window, _| window.remove_window());
    rig.sent(&[CallCmd::Meters(false)]);
}

#[gpui::test]
fn the_timer_ticks_only_for_a_visible_call(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.configure(|s| s.call_timer = true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let strip = rig.cx.new(|cx| ConnectedStrip::new(store, center, cx));
    rig.show(&strip);
    let still = |rig: &mut Rig| {
        let before = rig.frames.get();
        rig.advance(Duration::from_secs(5));
        rig.frames.get() == before
    };
    assert!(still(&mut rig), "no call");
    rig.call(lounge_call());
    for _ in 0..3 {
        let before = rig.frames.get();
        rig.advance(Duration::from_secs(1));
        assert!(rig.frames.get() > before, "the timer redraws each second");
    }
    rig.hide();
    assert!(still(&mut rig), "hidden");
    rig.show(&strip);
    rig.snapshot(CallSnapshot::default());
    assert!(still(&mut rig), "the call ended");
    rig.configure(|s| s.call_timer = false);
    rig.call(lounge_call());
    assert!(still(&mut rig), "timer off");
}

// Mixer.

#[gpui::test]
fn volumes_are_saved_clamped_and_sent(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let mixer = rig.cx.new(|cx| Mixer::new(store, center, cx));
    let saved = |rig: &mut Rig| {
        rig.store
            .read_with(rig.cx, |s, _| s.layout().volumes.get("Mika").copied())
    };
    let volume = |percent| CallCmd::Volume {
        user: "Mika".into(),
        percent,
    };
    mixer.update(rig.cx, |m, cx| m.set_volume("Mika".into(), 500, cx));
    let max = aaacord_types::MAX_VOLUME;
    assert_eq!(saved(&mut rig), Some(max));
    rig.sent(&[volume(max)]);
    mixer.update(rig.cx, |m, cx| m.set_volume("Mika".into(), max, cx));
    rig.sent(&[]);
    mixer.update(rig.cx, |m, cx| m.set_volume("Mika".into(), 100, cx));
    assert_eq!(saved(&mut rig), None, "the default is not stored");
    rig.sent(&[volume(100)]);
}

#[gpui::test]
fn mixer_sliders_apply_at_once_and_the_buttons_toggle(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let mixer = rig.cx.new(|cx| Mixer::new(store, center, cx));
    rig.call(lounge_call());
    rig.show(&mixer);
    rig.take();
    mixer.update(rig.cx, |m, cx| {
        m.set_gain(150, cx);
        m.set_gain(150, cx);
    });
    let audio = VoiceOptions {
        gain: 150,
        ..VoiceOptions::default()
    };
    assert_eq!(rig.settings().audio, audio);
    rig.sent(&[CallCmd::Options(audio)]);
    rig.click("mixer-mute");
    rig.sent(&[CallCmd::Mute(true)]);
    rig.click("mixer-deafen");
    rig.sent(&[CallCmd::Deafen(true)]);
    let pinned = rig.settings().mixer_on_top;
    rig.click("mixer-pin");
    assert_eq!(rig.settings().mixer_on_top, !pinned);
    rig.sent(&[]);
    rig.click("mixer-leave");
    rig.sent(&[CallCmd::Leave]);
}

#[gpui::test]
fn the_mixer_asks_to_close_when_the_call_ends(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.call(lounge_call());
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let mixer = rig.cx.new(|cx| Mixer::new(store, center, cx));
    let events = Rc::new(RefCell::new(Vec::new()));
    let log = events.clone();
    let _watch = rig.cx.update(|_, cx| {
        cx.subscribe(&mixer, move |_, event: &MixerEvent, _| {
            log.borrow_mut().push(event.clone())
        })
    });
    rig.show(&mixer);
    rig.click("mixer-place");
    rig.click("place-Tab");
    rig.snapshot(CallSnapshot::default());
    assert_eq!(
        *events.borrow(),
        [MixerEvent::Place("Tab"), MixerEvent::Close]
    );
}

// Voice memo.

#[gpui::test]
fn a_memo_is_recorded_finished_and_attached_without_sending(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    rig.open(&dm);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let id = dm.clone();
    let memo = rig.cx.new(|cx| MemoPanel::new(store, center, id, cx));
    rig.show(&memo);
    rig.sent(&[]);
    rig.click("memo-record");
    rig.sent(&[CallCmd::RecordMemo, CallCmd::Meters(true)]);
    rig.snapshot(CallSnapshot {
        recording_since: Some(Instant::now()),
        ..CallSnapshot::default()
    });
    rig.click("memo-record");
    rig.sent(&[CallCmd::FinishMemo, CallCmd::Meters(false)]);
    let (data, seconds, waveform) = memo_data();
    rig.apply(CallUpdate::Memo {
        data: data.clone(),
        seconds,
        waveform,
    });
    rig.click("memo-play");
    rig.sent(&[CallCmd::PlayMemo(data)]);
    rig.click("memo-attach");
    rig.sent(&[CallCmd::StopMemo]);
    let (uploads, sending, name) = rig.store.read_with(rig.cx, |s, _| {
        let room = s.workspace().room(&dm).expect("dm");
        (
            room.uploads.len(),
            room.sending,
            room.uploads.first().map(|u| u.name.to_string()),
        )
    });
    assert_eq!((uploads, sending), (1, false));
    assert_eq!(name.as_deref(), Some(memo::FILE_NAME));
}

#[gpui::test]
fn recording_ends_at_the_limit(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let memo = rig.cx.new(|cx| MemoPanel::new(store, center, dm, cx));
    rig.show(&memo);
    memo.update(rig.cx, |m, cx| m.record(cx));
    rig.take();
    rig.advance(memo::LIMIT - Duration::from_secs(1));
    rig.sent(&[]);
    rig.advance(Duration::from_secs(1));
    rig.sent(&[CallCmd::FinishMemo, CallCmd::Meters(false)]);
}

#[gpui::test]
fn a_hidden_or_closed_memo_panel_stops_the_microphone(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let memo = rig
        .cx
        .new(|cx| MemoPanel::new(store, center, dm.clone(), cx));
    rig.show(&memo);
    rig.click("memo-record");
    rig.take();
    rig.hide();
    let mut sent = rig.take();
    sent.sort();
    assert_eq!(sent, ["CancelMemo", "Meters(false)"]);

    // Released while recording and never drawn.
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let second = rig.cx.new(|cx| MemoPanel::new(store, center, dm, cx));
    second.update(rig.cx, |m, cx| m.record(cx));
    rig.sent(&[CallCmd::RecordMemo]);
    drop(second);
    rig.cx.update(|_, _| {});
    rig.sent(&[CallCmd::CancelMemo]);
}

#[gpui::test]
fn no_memo_during_a_call_and_discard_cancels(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let memo = rig.cx.new(|cx| MemoPanel::new(store, center, dm, cx));
    rig.show(&memo);
    rig.call(lounge_call());
    rig.click("memo-record");
    rig.sent(&[]);
    rig.snapshot(CallSnapshot::default());
    rig.click("memo-record");
    rig.take();
    rig.click("memo-discard");
    let mut sent = rig.take();
    sent.sort();
    assert_eq!(sent, ["CancelMemo", "Meters(false)"]);
}

#[gpui::test]
fn memo_playback_stops_on_toggle_discard_retake_hide_and_drop(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let dm = rig.dm();
    rig.open(&dm);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let memo = rig.cx.new(|cx| MemoPanel::new(store, center, dm, cx));
    rig.show(&memo);
    let (data, seconds, waveform) = memo_data();

    // Ready -> Play -> Stop -> Play -> Discard sends StopMemo.
    memo.update(rig.cx, |m, cx| m.record(cx));
    rig.take();
    rig.apply(CallUpdate::Memo {
        data: data.clone(),
        seconds,
        waveform: waveform.clone(),
    });
    rig.settle();
    rig.take();
    rig.click("memo-play");
    rig.sent(&[CallCmd::PlayMemo(data.clone())]);
    rig.snapshot(CallSnapshot {
        playing_memo: true,
        ..CallSnapshot::default()
    });
    rig.click("memo-play");
    rig.sent(&[CallCmd::StopMemo]);
    rig.snapshot(CallSnapshot::default());
    rig.click("memo-play");
    rig.sent(&[CallCmd::PlayMemo(data.clone())]);
    rig.click("memo-discard");
    rig.sent(&[CallCmd::StopMemo]);

    // Ready -> Play -> Retake sends StopMemo then RecordMemo.
    memo.update(rig.cx, |m, cx| m.record(cx));
    rig.take();
    rig.apply(CallUpdate::Memo {
        data: data.clone(),
        seconds,
        waveform: waveform.clone(),
    });
    rig.click("memo-play");
    rig.take();
    rig.click("memo-record");
    assert_eq!(rig.take(), ["StopMemo", "RecordMemo", "Meters(true)"]);

    // Ready -> Play -> Hide sends StopMemo.
    rig.apply(CallUpdate::Memo {
        data: data.clone(),
        seconds,
        waveform: waveform.clone(),
    });
    rig.take();
    rig.click("memo-play");
    rig.take();
    rig.hide();
    rig.sent(&[CallCmd::StopMemo]);

    // Ready -> Play -> Drop sends StopMemo.
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let dm = rig.dm();
    let dropped = rig.cx.new(|cx| MemoPanel::new(store, center, dm, cx));
    dropped.update(rig.cx, |m, cx| m.record(cx));
    rig.take();
    rig.apply(CallUpdate::Memo {
        data: data.clone(),
        seconds,
        waveform,
    });
    dropped.update(rig.cx, |m, cx| m.toggle_play(cx));
    rig.sent(&[CallCmd::PlayMemo(data)]);
    drop(dropped);
    rig.cx.update(|_, _| {});
    rig.sent(&[CallCmd::StopMemo]);
}

// Voice preferences.

#[gpui::test]
fn preferences_are_a_draft_until_applied(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let page = rig.cx.new(|cx| VoicePreferences::new(store, center, cx));
    rig.sent(&[CallCmd::ListDevices]);
    let before = rig.settings();
    rig.show(&page);
    page.update(rig.cx, |p, cx| {
        p.edit(cx, |d| {
            d.audio.gain = 130;
            d.join_muted = true;
            d.restore = !d.restore;
        })
    });
    assert_eq!(rig.settings(), before);
    page.update(rig.cx, |p, cx| p.reset(cx));
    assert!(!page.read_with(rig.cx, |p, cx| p.dirty(cx)));

    page.update(rig.cx, |p, cx| {
        p.edit(cx, |d| {
            d.audio.gain = 130;
            d.join_muted = true;
            d.restore = !d.restore;
        });
        assert!(p.apply(cx));
    });
    let settings = rig.settings();
    assert!(settings.join_muted);
    // Only this page's settings are written.
    assert_eq!(settings.restore, before.restore);
    rig.sent(&[CallCmd::Options(settings.audio)]);
    page.update(rig.cx, |p, cx| assert!(p.apply(cx)));
    rig.sent(&[]);
}

#[gpui::test]
fn a_talk_key_that_is_also_a_shortcut_is_refused(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.configure(|s| {
        s.shortcuts.insert(
            Action::ALL[0].id().into(),
            Chord::from_keys(&[Key::F9], Mods(0)),
        );
    });
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let page = rig.cx.new(|cx| VoicePreferences::new(store, center, cx));
    page.update(rig.cx, |p, cx| {
        p.set_talk_key(Key::F9, cx);
        assert!(!p.apply(cx));
        assert!(p.feedback().contains("push-to-talk"), "{}", p.feedback());
    });
    assert_eq!(rig.settings().audio.talk_key, Key::F8);
}

#[gpui::test]
fn capture_takes_allowed_keys_and_refuses_the_rest(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let page = rig.cx.new(|cx| VoicePreferences::new(store, center, cx));
    let held = Rc::new(RefCell::new(Vec::new()));
    let probe = held.clone();
    page.update(rig.cx, |p, _| {
        p.set_key_probe(Rc::new(move || probe.borrow().clone()))
    });
    rig.show(&page);
    let key =
        |rig: &mut Rig| page.read_with(rig.cx, |p, _| (p.draft().audio.talk_key, p.capturing()));

    rig.click("voice-capture");
    assert_eq!(key(&mut rig), (Key::F8, true));
    for refused in ["a", "f1", "enter", "space"] {
        rig.cx.simulate_keystrokes(refused);
        assert_eq!(key(&mut rig), (Key::F8, true), "{refused}");
        assert!(page.read_with(rig.cx, |p, _| p.feedback().starts_with("Use F2")));
    }
    rig.cx.simulate_keystrokes("f9");
    assert_eq!(key(&mut rig), (Key::F9, false));

    rig.click("voice-capture");
    rig.cx.simulate_keystrokes("escape");
    assert_eq!(key(&mut rig), (Key::F9, false));

    // Modifiers arrive without a key name; the keyboard says which side is down.
    rig.click("voice-capture");
    held.borrow_mut().push(Key::RIGHT_CTRL);
    rig.cx.simulate_modifiers_change(Modifiers::control());
    assert_eq!(key(&mut rig), (Key::RIGHT_CTRL, false));
    held.borrow_mut().clear();
    rig.cx.simulate_modifiers_change(Modifiers::default());

    // Without a capture open, typing changes nothing.
    rig.cx.simulate_keystrokes("f10");
    assert_eq!(key(&mut rig), (Key::RIGHT_CTRL, false));
    assert_eq!(rig.settings().audio.talk_key, Key::F8, "still a draft");
}

#[gpui::test]
fn a_missing_device_is_kept_and_named(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    rig.configure(|s| s.audio.input = "gone".into());
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let page = rig.cx.new(|cx| VoicePreferences::new(store, center, cx));
    rig.show(&page);
    rig.apply(CallUpdate::Devices(DeviceList {
        inputs: vec![("usb".into(), "USB microphone".into())],
        outputs: Vec::new(),
    }));
    assert_eq!(
        page.read_with(rig.cx, |p, _| p.draft().audio.input.clone()),
        "gone"
    );
    page.update(rig.cx, |p, cx| assert!(p.apply(cx)));
    assert_eq!(rig.settings().audio.input, "gone");
}

#[gpui::test]
fn the_microphone_test_uses_the_draft_and_restores(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let page = rig.cx.new(|cx| VoicePreferences::new(store, center, cx));
    rig.show(&page);
    rig.take();
    page.update(rig.cx, |p, cx| p.edit(cx, |d| d.audio.gain = 150));
    let testing = VoiceOptions {
        gain: 150,
        mode: MicMode::Open,
        ..VoiceOptions::default()
    };
    let start = [
        CallCmd::Options(testing),
        CallCmd::TestMicrophone(true),
        CallCmd::Meters(true),
    ];
    let stop = [
        CallCmd::TestMicrophone(false),
        CallCmd::Options(VoiceOptions::default()),
        CallCmd::Meters(false),
    ];
    page.update(rig.cx, |p, cx| p.toggle_test(cx));
    rig.sent(&start);
    page.update(rig.cx, |p, cx| p.toggle_test(cx));
    rig.sent(&stop);

    // It stops by itself after a minute.
    page.update(rig.cx, |p, cx| p.toggle_test(cx));
    rig.sent(&start);
    rig.advance(preferences::TEST_LIMIT);
    rig.sent(&stop);

    // And when the page stops being shown.
    page.update(rig.cx, |p, cx| p.toggle_test(cx));
    rig.sent(&start);
    rig.hide();
    let mut sent = rig.take();
    let mut expected: Vec<String> = stop.iter().map(|c| format!("{c:?}")).collect();
    sent.sort();
    expected.sort();
    assert_eq!(sent, expected);
    assert!(!page.read_with(rig.cx, |p, _| p.testing()));

    // Never during a call.
    rig.call(lounge_call());
    page.update(rig.cx, |p, cx| p.toggle_test(cx));
    rig.sent(&[]);
}

#[gpui::test]
fn meters_stay_on_until_the_last_view_goes(cx: &mut TestAppContext) {
    let mut rig = rig(cx, true);
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let strip = rig.cx.new(|cx| ConnectedStrip::new(store, center, cx));
    let (store, center) = (rig.store.clone(), rig.center.clone());
    let mixer = rig.cx.new(|cx| Mixer::new(store, center, cx));
    rig.call(lounge_call());
    let both: Vec<AnyView> = vec![strip.clone().into(), mixer.clone().into()];
    rig.host.update(rig.cx, |host, cx| {
        host.children = both;
        cx.notify();
    });
    rig.settle();
    rig.sent(&[CallCmd::Meters(true)]);
    rig.show(&strip);
    rig.sent(&[]);
    rig.hide();
    rig.sent(&[CallCmd::Meters(false)]);
}
