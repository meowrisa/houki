//! Hidden-window screenshots of calls placed in the full shell: sidebar participants &
//! connected strip, voice stage, incoming ring bar, and Preferences Voice & video page.
//! Every snapshot is synthetic; no network, audio device, capture or visible window is used.
//!
//! `cargo run -p aaacord --features shots --example call_shell_shots [filter]`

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
        calls::CallCenter,
        icons,
        shell::{Cmd, Preferences, Shell},
        store::{Store, StoreEvent},
        theme::{self, Palette},
    };
    use aaacord_session::calls::contract::{
        CallSnapshot, CallState, CallTarget, CallUpdate, DeviceList, Levels, Participant, Phase,
    };
    use aaacord_state::{Settings, settings::MicMode};
    use aaacord_types::{Id, RoomKind, VoiceMember};
    use gpui::{
        AnyView, AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Entity, WindowOptions,
        point, px, size,
    };
    use std::{
        path::{Path, PathBuf},
        sync::Arc,
        time::{Duration, Instant},
    };

    const LOUNGE: &str = "studio/lounge";
    const MAIN_SIZE: (f32, f32) = (1024., 754.);
    const PREFS_SIZE: (f32, f32) = (706., 580.);

    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Scene {
        Sidebar,
        Stage,
        Ring,
        Preferences,
    }

    const SCENES: [(&str, Scene, (f32, f32)); 4] = [
        ("sidebar", Scene::Sidebar, MAIN_SIZE),
        ("stage", Scene::Stage, MAIN_SIZE),
        ("ring", Scene::Ring, MAIN_SIZE),
        ("preferences", Scene::Preferences, PREFS_SIZE),
    ];

    fn seed_lounge(store: &Entity<Store>, cx: &mut App) {
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Sidebar], cx, |space, _| {
                if space.room(LOUNGE).is_none() {
                    let mut ch = aaacord_types::Channel::new(LOUNGE, "Lounge", RoomKind::Voice);
                    ch.guild_id = Some("studio".into());
                    ch.topic = "Voice chat".into();
                    ch.access.join = true;
                    ch.access.speak = true;
                    ch.access.stream = true;
                    space.add_channel("studio", ch);
                }
                if let Some(room) = space.room_mut(LOUNGE) {
                    room.listeners.clear();
                    for (id, name, muted, deafened, streaming) in [
                        ("demo", "Local demo", false, false, false),
                        ("u-mika", "Mika", false, false, true),
                        ("u-tess", "Tess", true, false, false),
                        ("u-nico", "nico", false, false, false),
                        ("u-rowan", "Rowan", false, true, false),
                    ] {
                        room.listeners.insert(
                            id.into(),
                            VoiceMember {
                                id: id.into(),
                                name: name.into(),
                                avatar: None,
                                guild_id: Some("studio".into()),
                                guild_avatar: None,
                                muted,
                                deafened,
                                streaming,
                            },
                        );
                    }
                }
            });
            store.configure(cx, |s| {
                s.voice_tiles = true;
                s.call_timer = true;
                s.audio.mode = MicMode::PushToTalk;
            });
        });
    }

    fn connected_snapshot() -> CallSnapshot {
        CallSnapshot {
            call: Some(CallState {
                target: CallTarget::Guild {
                    guild: "studio".into(),
                    channel: LOUNGE.into(),
                },
                phase: Phase::Ready,
                started_at: Some(Instant::now() - Duration::from_secs(247)),
                latency_ms: Some(32),
                muted: false,
                deafened: false,
                server_muted: false,
                server_deafened: false,
                can_toggle_mic: true,
                can_toggle_deafen: true,
                speaking: true,
                ringing_out: false,
                participants: vec![
                    Participant {
                        id: "demo".into(),
                        speaking: true,
                        muted: false,
                        deafened: false,
                        streaming: false,
                        volume: 100,
                    },
                    Participant {
                        id: "u-mika".into(),
                        speaking: false,
                        muted: false,
                        deafened: false,
                        streaming: true,
                        volume: 100,
                    },
                    Participant {
                        id: "u-tess".into(),
                        speaking: false,
                        muted: true,
                        deafened: false,
                        streaming: false,
                        volume: 100,
                    },
                    Participant {
                        id: "u-nico".into(),
                        speaking: false,
                        muted: false,
                        deafened: false,
                        streaming: false,
                        volume: 100,
                    },
                    Participant {
                        id: "u-rowan".into(),
                        speaking: false,
                        muted: false,
                        deafened: true,
                        streaming: false,
                        volume: 100,
                    },
                ],
            }),
            ..CallSnapshot::default()
        }
    }

    fn ring_snapshot() -> CallSnapshot {
        CallSnapshot {
            incoming: Some(Id::from("dm/Mika")),
            ..CallSnapshot::default()
        }
    }

    fn sample_devices() -> DeviceList {
        DeviceList {
            inputs: vec![("mic-1".into(), "Studio USB Microphone".into())],
            outputs: vec![("out-1".into(), "Desktop Headphones".into())],
        }
    }

    fn attach_fake_engine(center: &Entity<CallCenter>, snapshot: CallSnapshot, cx: &mut App) {
        center.update(cx, |c, cx| {
            c.connect("demo".into(), Some(Box::new(|_| {})), cx);
            c.apply(CallUpdate::Devices(sample_devices()), cx);
            c.apply(CallUpdate::Snapshot(Arc::new(snapshot)), cx);
            c.apply(
                CallUpdate::Levels(Levels {
                    microphone: 58,
                    output: 34,
                    participants: vec![("u-mika".into(), 42)],
                }),
                cx,
            );
        });
    }

    async fn settle(window: AnyWindowHandle, cx: &mut AsyncApp) {
        for _ in 0..3 {
            cx.background_executor()
                .timer(Duration::from_millis(20))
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
        out: &Path,
        previous: &mut Option<AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Result<(), String> {
        let wanted = size(px(w), px(h));
        let options = WindowOptions {
            show: false,
            focus: false,
            ..aaacord::frame::window_options(
                "Houki",
                Bounds::new(point(px(0.), px(0.)), wanted),
                size(px(200.), px(150.)),
            )
        };
        let opening = cx.update(|cx| {
            theme::install(cx, Palette::Relay, light);
            let settings = Settings {
                light,
                palette: Palette::Relay,
                ..Settings::default()
            };
            let store = cx.new(|_| Store::demo(settings, None));
            seed_lounge(&store, cx);
            cx.open_window(options, move |window, cx| {
                window.resize(wanted);
                let view: AnyView = match scene {
                    Scene::Preferences => {
                        let center = cx.new(|_| CallCenter::default());
                        store.update(cx, |s, cx| s.attach_calls(center.clone(), cx));
                        attach_fake_engine(&center, CallSnapshot::default(), cx);
                        let prefs = cx.new(|cx| {
                            let mut prefs = Preferences::new(store.clone(), window, cx);
                            prefs.assume_active(true);
                            prefs.show_page(aaacord::shell::PreferencesPage::Voice, window, cx);
                            prefs
                        });
                        prefs.into()
                    }
                    Scene::Sidebar | Scene::Stage | Scene::Ring => {
                        let shell = cx.new(|cx| {
                            let mut shell = Shell::new(store.clone(), window, cx);
                            shell.assume_active(true);
                            shell
                        });
                        if let Some(center) = store.read(cx).calls().cloned() {
                            let snap = match scene {
                                Scene::Ring => ring_snapshot(),
                                _ => connected_snapshot(),
                            };
                            attach_fake_engine(&center, snap, cx);
                        }
                        if scene == Scene::Stage {
                            shell.update(cx, |shell, cx| {
                                shell.run(Cmd::Open(Id::from(LOUNGE)), window, cx);
                            });
                        } else if scene == Scene::Sidebar {
                            shell.update(cx, |shell, cx| {
                                shell.run(Cmd::Open(Id::from("studio/general")), window, cx);
                            });
                        }
                        shell.into()
                    }
                };
                cx.new(|cx| gpui_component::Root::new(view, window, cx))
            })
        });
        let window: AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
        if let Some(old) = previous.replace(window) {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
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
                            let file = format!("shell-call-{name}-{suffix}");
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
