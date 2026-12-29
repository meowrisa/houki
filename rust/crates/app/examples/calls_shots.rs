//! Hidden-window screenshots of the call views, from made-up engine snapshots.
//!
//! `cargo run -p aaacord --features shots --example calls_shots [filter]`
//!
//! No engine is started: the sink only drops commands, so no device or network is touched.

#[cfg(feature = "shots")]
fn main() {
    shots::main();
}

#[cfg(not(feature = "shots"))]
fn main() {
    eprintln!("run with --features shots");
}

#[cfg(feature = "shots")]
mod shots {
    use aaacord::{
        calls::{
            CallCenter, ConnectedStrip, MemoPanel, Mixer, RingBar, VoicePreferences, VoiceStage,
        },
        icons,
        store::{Store, StoreEvent},
        theme::{self, Palette, theme},
    };
    use aaacord_session::calls::contract::{
        CallSnapshot, CallState, CallTarget, CallUpdate, DeviceList, Levels, Participant, Phase,
    };
    use aaacord_state::{Settings, settings::MicMode, workspace::DM_GROUP_ID};
    use aaacord_types::{Id, RoomKind};
    use gpui::{
        AnyView, App, AppContext as _, AsyncApp, Bounds, Context, Entity, IntoElement,
        ParentElement as _, Render, SharedString, Styled as _, Window, WindowOptions, div, point,
        prelude::FluentBuilder as _, px, size,
    };
    use std::{
        path::PathBuf,
        sync::Arc,
        time::{Duration, Instant},
    };

    const LOUNGE: &str = "studio/lounge";

    type Change = fn(&mut CallState);

    #[derive(Clone, Copy, PartialEq)]
    enum Scene {
        Strip,
        StripStates,
        Bar,
        Stage,
        StageList,
        Lobby,
        Mixer,
        MixerWaiting,
        Ring,
        Memo,
        Preferences,
        PreferencesActivity,
        Unavailable,
    }

    const SCENES: [(&str, Scene, (f32, f32)); 13] = [
        ("strip", Scene::Strip, (240., 260.)),
        ("strip-states", Scene::StripStates, (240., 820.)),
        ("bar", Scene::Bar, (760., 130.)),
        ("stage", Scene::Stage, (800., 754.)),
        ("stage-list", Scene::StageList, (520., 754.)),
        ("lobby", Scene::Lobby, (800., 754.)),
        ("mixer", Scene::Mixer, (322., 520.)),
        ("mixer-waiting", Scene::MixerWaiting, (322., 421.)),
        ("ring", Scene::Ring, (640., 120.)),
        ("memo", Scene::Memo, (418., 560.)),
        ("preferences", Scene::Preferences, (580., 800.)),
        (
            "preferences-activity",
            Scene::PreferencesActivity,
            (580., 800.),
        ),
        ("unavailable", Scene::Unavailable, (640., 640.)),
    ];

    struct Board {
        framed: bool,
        items: Vec<(Option<&'static str>, AnyView)>,
    }

    impl Render for Board {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let c = theme(cx).colors;
            div()
                .size_full()
                .flex()
                .flex_col()
                .bg(c.base)
                .text_color(c.ink)
                .text_size(px(13.))
                .children(self.items.iter().map(|(caption, view)| {
                    let full = self.items.len() == 1;
                    div()
                        .flex()
                        .flex_col()
                        .when(full, |d| d.flex_1().min_h_0())
                        .when(!full, |d| d.flex_none())
                        .children(caption.map(|text| {
                            div()
                                .px(px(6.))
                                .pt(px(6.))
                                .pb(px(2.))
                                .text_size(px(10.))
                                .text_color(c.faint)
                                .child(SharedString::from(text))
                        }))
                        .child(view.clone())
                        .when(self.framed && !full, |d| {
                            d.pb(px(4.)).border_b_1().border_color(c.line)
                        })
                }))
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

    fn call(target: CallTarget) -> CallState {
        let mut mika = person("Mika");
        mika.speaking = true;
        let mut tess = person("Tess");
        tess.muted = true;
        let mut nico = person("nico");
        nico.deafened = true;
        nico.muted = true;
        let mut rowan = person("Rowan");
        rowan.streaming = true;
        CallState {
            target,
            phase: Phase::Ready,
            started_at: Instant::now().checked_sub(Duration::from_secs(754)),
            latency_ms: Some(38),
            muted: false,
            deafened: false,
            server_muted: false,
            server_deafened: false,
            can_toggle_mic: true,
            can_toggle_deafen: true,
            speaking: false,
            ringing_out: false,
            participants: vec![mika, tess, nico, rowan],
        }
    }

    fn lounge() -> CallState {
        call(CallTarget::Guild {
            guild: "studio".into(),
            channel: LOUNGE.into(),
        })
    }

    fn levels() -> Levels {
        Levels {
            microphone: 46,
            output: 62,
            participants: vec![("Mika".into(), 71), ("Rowan".into(), 18)],
        }
    }

    fn demo(cx: &mut App, change: impl FnOnce(&mut Settings)) -> Entity<Store> {
        let mut settings = Settings {
            call_timer: true,
            light: false,
            ..Settings::default()
        };
        change(&mut settings);
        let store = cx.new(|_| Store::demo(settings, None));
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Tabs], cx, |space, layout| {
                space.open(LOUNGE, layout);
                if let Some(room) = space.room_mut(LOUNGE)
                    && let Some(rowan) = room.listeners.get_mut("Rowan")
                {
                    rowan.streaming = true;
                }
            });
        });
        store
    }

    fn center(cx: &mut App, snapshot: Option<CallSnapshot>) -> Entity<CallCenter> {
        let center = cx.new(|_| CallCenter::default());
        center.update(cx, |center, cx| {
            center.connect("demo".into(), Some(Box::new(|_| {})), cx);
            if let Some(snapshot) = snapshot {
                center.apply(CallUpdate::Snapshot(Arc::new(snapshot)), cx);
            }
        });
        center
    }

    fn in_call(cx: &mut App, state: CallState) -> Entity<CallCenter> {
        center(
            cx,
            Some(CallSnapshot {
                call: Some(state),
                ..CallSnapshot::default()
            }),
        )
    }

    fn dm(cx: &App, store: &Entity<Store>) -> Id {
        let space = store.read(cx).workspace();
        space
            .group(DM_GROUP_ID)
            .into_iter()
            .flat_map(|g| g.rooms.iter())
            .find(|id| {
                space
                    .room(id)
                    .is_some_and(|r| r.channel.kind == RoomKind::Dm)
            })
            .cloned()
            .expect("a demo DM")
    }

    /// What to apply once the first frames have asked for meters.
    type Later = Vec<(Entity<CallCenter>, CallUpdate)>;

    fn build(scene: Scene, cx: &mut App) -> (Board, Later) {
        let mut items: Vec<(Option<&'static str>, AnyView)> = Vec::new();
        let mut later: Later = Vec::new();
        let mut framed = true;
        let store = demo(cx, |s| match scene {
            Scene::StageList => s.voice_tiles = false,
            Scene::PreferencesActivity => {
                s.audio.mode = MicMode::VoiceActivity;
                s.audio.threshold = 24;
                s.audio.noise_reduction = 80;
                s.audio.input = "unplugged".into();
            }
            _ => {}
        });
        match scene {
            Scene::Strip => {
                let center = in_call(cx, lounge());
                later.push((center.clone(), CallUpdate::Levels(levels())));
                let view = cx.new(|cx| ConnectedStrip::new(store, center, cx));
                items.push((None, view.into()));
                framed = false;
            }
            Scene::StripStates => {
                let states: [(&str, Change); 5] = [
                    ("joining", |c| {
                        c.phase = Phase::Connecting;
                        c.muted = true;
                        c.started_at = None;
                        c.latency_ms = None;
                    }),
                    ("waiting for peers", |c| {
                        c.phase = Phase::WaitingForPeers;
                        c.participants.clear();
                    }),
                    ("reconnecting", |c| {
                        c.phase = Phase::Resuming;
                        c.muted = true;
                        c.latency_ms = None;
                        c.participants.clear();
                    }),
                    ("server mute", |c| {
                        c.server_muted = true;
                        c.muted = true;
                        c.can_toggle_mic = false;
                        c.participants.clear();
                    }),
                    ("deafened, speaking others", |c| {
                        c.deafened = true;
                        c.muted = true;
                        c.participants.truncate(1);
                    }),
                ];
                for (caption, change) in states {
                    let mut state = lounge();
                    change(&mut state);
                    let center = in_call(cx, state);
                    let store = store.clone();
                    let view = cx.new(|cx| ConnectedStrip::new(store, center, cx));
                    items.push((Some(caption), view.into()));
                }
            }
            Scene::Bar => {
                let mut ringing = call(CallTarget::Private {
                    channel: dm(cx, &store),
                });
                ringing.phase = Phase::WaitingForPeers;
                ringing.ringing_out = true;
                ringing.started_at = None;
                ringing.latency_ms = None;
                ringing.participants.clear();
                for (caption, state) in [("in a voice channel", lounge()), ("calling", ringing)] {
                    let center = in_call(cx, state);
                    later.push((center.clone(), CallUpdate::Levels(levels())));
                    let store = store.clone();
                    let view = cx.new(|cx| ConnectedStrip::bar(store, center, cx));
                    items.push((Some(caption), view.into()));
                }
            }
            Scene::Stage | Scene::StageList => {
                let center = in_call(cx, lounge());
                let view = cx.new(|cx| VoiceStage::new(store, center, cx));
                items.push((None, view.into()));
                framed = false;
            }
            Scene::Lobby => {
                let idle = center(cx, None);
                let view = cx.new(|cx| VoiceStage::new(store.clone(), idle, cx));
                items.push((Some("not connected"), view.into()));
                let busy = in_call(
                    cx,
                    call(CallTarget::Private {
                        channel: dm(cx, &store),
                    }),
                );
                let view = cx.new(|cx| VoiceStage::new(store, busy, cx));
                items.push((Some("in another call"), view.into()));
            }
            Scene::Mixer => {
                let center = in_call(cx, lounge());
                later.push((center.clone(), CallUpdate::Levels(levels())));
                store.update(cx, |store, cx| {
                    store.edit([], cx, |_, layout| {
                        layout.volumes.insert("Rowan".into(), 160);
                        layout.volumes.insert("nico".into(), 45);
                    });
                });
                let view = cx.new(|cx| Mixer::new(store, center, cx));
                items.push((None, view.into()));
                framed = false;
            }
            Scene::MixerWaiting => {
                let mut state = call(CallTarget::Local);
                state.phase = Phase::WaitingForPeers;
                state.muted = true;
                state.participants.clear();
                let center = in_call(cx, state);
                let view = cx.new(|cx| Mixer::new(store, center, cx));
                items.push((None, view.into()));
                framed = false;
            }
            Scene::Ring => {
                let channel = dm(cx, &store);
                let incoming = center(
                    cx,
                    Some(CallSnapshot {
                        incoming: Some(channel.clone()),
                        ..CallSnapshot::default()
                    }),
                );
                let view = cx.new(|cx| RingBar::new(store.clone(), incoming, cx));
                items.push((Some("incoming"), view.into()));
                let mut state = call(CallTarget::Private { channel });
                state.ringing_out = true;
                let outgoing = in_call(cx, state);
                let view = cx.new(|cx| RingBar::new(store, outgoing, cx));
                items.push((Some("outgoing"), view.into()));
            }
            Scene::Memo => {
                let room = dm(cx, &store);
                store.update(cx, |store, cx| {
                    store.edit([StoreEvent::Tabs], cx, |space, layout| {
                        space.open(&room, layout);
                    });
                });
                for caption in ["ready to record", "recording", "recorded"] {
                    let center = center(cx, None);
                    let (store, room, engine) = (store.clone(), room.clone(), center.clone());
                    let view = cx.new(|cx| MemoPanel::new(store, engine, room, cx));
                    if caption != "ready to record" {
                        view.update(cx, |panel, cx| panel.record(cx));
                    }
                    if caption == "recording" {
                        center.update(cx, |center, cx| {
                            center.apply(
                                CallUpdate::Snapshot(Arc::new(CallSnapshot {
                                    recording_since: Instant::now()
                                        .checked_sub(Duration::from_secs(12)),
                                    ..CallSnapshot::default()
                                })),
                                cx,
                            );
                        });
                        later.push((center.clone(), CallUpdate::Levels(levels())));
                    }
                    if caption == "recorded" {
                        let waveform: Vec<u8> = (0..128u32)
                            .map(|i| (30 + (i * 37 % 97) + (i * 11 % 53)).min(255) as u8)
                            .collect();
                        later.push((
                            center.clone(),
                            CallUpdate::Memo {
                                data: Arc::from(vec![0u8; 3994]),
                                seconds: 0.9,
                                waveform: waveform.into(),
                            },
                        ));
                    }
                    items.push((Some(caption), view.into()));
                }
            }
            Scene::Preferences | Scene::PreferencesActivity => {
                let center = center(cx, None);
                let engine = center.clone();
                let view = cx.new(|cx| VoicePreferences::new(store, engine, cx));
                later.push((
                    center,
                    CallUpdate::Devices(DeviceList {
                        inputs: vec![("usb".into(), "Microphone (USB Audio Device)".into())],
                        outputs: vec![("hp".into(), "Headphones (High Definition Audio)".into())],
                    }),
                ));
                items.push((None, view.into()));
                framed = false;
            }
            Scene::Unavailable => {
                let none = cx.new(|_| CallCenter::default());
                let stage = cx.new(|cx| VoiceStage::new(store.clone(), none.clone(), cx));
                items.push((Some("stage"), stage.into()));
                let memo = {
                    let (store, none) = (store.clone(), none.clone());
                    let room = dm(cx, &store);
                    cx.new(|cx| MemoPanel::new(store, none, room, cx))
                };
                items.push((Some("memo"), memo.into()));
                let mixer = cx.new(|cx| Mixer::new(store, none, cx));
                let boxed = cx.new(|_| Fixed {
                    height: 340.,
                    view: mixer.into(),
                });
                items.push((Some("mixer"), boxed.into()));
            }
        }
        (Board { framed, items }, later)
    }

    struct Fixed {
        height: f32,
        view: AnyView,
    }

    impl Render for Fixed {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
                .w(px(322.))
                .h(px(self.height))
                .child(self.view.clone())
        }
    }

    async fn settle(window: gpui::AnyWindowHandle, cx: &mut AsyncApp) {
        for _ in 0..4 {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            let _ = window.update(cx, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
    }

    async fn capture(
        name: &str,
        scene: Scene,
        light: bool,
        (w, h): (f32, f32),
        out: &std::path::Path,
        previous: &mut Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Result<(), String> {
        let wanted = size(px(w), px(h));
        let options = WindowOptions {
            show: false,
            focus: false,
            ..aaacord::frame::window_options(
                "Houki",
                Bounds::new(point(px(0.), px(0.)), wanted),
                size(px(100.), px(60.)),
            )
        };
        let later = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let kept = later.clone();
        let opening = cx.update(|cx| {
            theme::install(cx, Palette::Relay, light);
            cx.open_window(options, move |window, cx| {
                window.resize(wanted);
                let (board, updates) = build(scene, cx);
                *kept.borrow_mut() = updates;
                let view: AnyView = cx.new(|_| board).into();
                cx.new(|cx| gpui_component::Root::new(view, window, cx))
            })
        });
        let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
        if let Some(old) = previous.replace(window) {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
        settle(window, cx).await;
        let updates = std::mem::take(&mut *later.borrow_mut());
        cx.update(|cx| {
            for (center, update) in updates {
                center.update(cx, |center, cx| center.apply(update, cx));
            }
        });
        settle(window, cx).await;
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let path = out.join(format!("{name}.png"));
        image.save(&path).map_err(|e| e.to_string())?;
        println!("{} {}x{}", path.display(), image.width(), image.height());
        Ok(())
    }

    pub fn main() {
        let filter = std::env::args().nth(1).unwrap_or_default();
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("shots");
        gpui_platform::application()
            .with_assets(icons::Assets)
            .run(move |cx: &mut App| {
                aaacord::init(cx, Palette::Relay, false);
                cx.spawn(async move |cx| {
                    let _ = std::fs::create_dir_all(&out);
                    let mut previous = None;
                    for (name, scene, wanted) in SCENES {
                        for (suffix, light) in [("dark", false), ("light", true)] {
                            let file = format!("calls-{name}-{suffix}");
                            if !file.contains(&filter) {
                                continue;
                            }
                            if let Err(err) =
                                capture(&file, scene, light, wanted, &out, &mut previous, cx).await
                            {
                                eprintln!("{file}: {err}");
                            }
                        }
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
    }
}
