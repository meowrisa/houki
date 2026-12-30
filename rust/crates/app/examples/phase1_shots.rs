//! Hidden-window screenshots for Phase 1 UI verification:
//! - Filled theme-synced notification badges (dark, light, Rose Pine pastel accent)
//! - Single-digit (`1`, `3`, `4`) and multi-digit (`12`, `999+`) badge centering
//! - Pinned messages pop-out window (no header top strip)
//! - Add-ons window
//!
//! `cargo run -p aaacord --features shots --example phase1_shots`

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
        icons,
        shell::{Addons, PinnedWindow, Shell},
        store::{Store, StoreEvent},
        theme::{self, Palette},
    };
    use aaacord_state::Settings;
    use aaacord_types::{Id, Post};
    use gpui::{
        AnyView, AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Entity, WindowOptions,
        point, px, size,
    };
    use std::{
        path::{Path, PathBuf},
        time::Duration,
    };

    const MAIN_SIZE: (f32, f32) = (1024., 754.);
    const PINNED_SIZE: (f32, f32) = (440., 520.);
    const PREFS_SIZE: (f32, f32) = (706., 580.);

    fn seed_badges_and_pins(store: &Entity<Store>, cx: &mut App) {
        store.update(cx, |store, cx| {
            // Circles count mentions; announcements only has ordinary messages.
            for (room, count) in [("studio/gameplay", 1250), ("studio/pixel-art", 12)] {
                let post = Post::new("1", "mika", "Mika", "hey", chrono::Utc::now());
                let item = aaacord_session::NotificationItem::from_post(
                    room.into(),
                    "studio".into(),
                    &post,
                    aaacord_state::alerts::Ping::You,
                );
                let waiting = std::iter::repeat_n(item, count);
                store.live_mut().notifications.extend(waiting);
            }
            store.edit([StoreEvent::Sidebar], cx, |space, _| {
                if let Some(room) = space.room_mut("studio/announcements") {
                    room.unread = 12;
                }
                if let Some(room) = space.room_mut("studio/gameplay") {
                    room.unread = 1250;
                }
                if let Some(room) = space.room_mut("studio/general") {
                    let mut p1 = Post::new(
                        "pin-demo-1",
                        "mika",
                        "Mika",
                        "Welcome to the studio! Check the release notes before shipping builds.",
                        chrono::Utc::now() - chrono::Duration::hours(2),
                    );
                    p1.pinned = true;
                    let mut p2 = Post::new(
                        "pin-demo-2",
                        "nico",
                        "nico",
                        "Checklist: ||do not spoil the ending|| in general chat.",
                        chrono::Utc::now() - chrono::Duration::days(1),
                    );
                    p2.pinned = true;
                    room.messages.push(std::sync::Arc::new(p1));
                    room.messages.push(std::sync::Arc::new(p2));
                }
            });
        });
    }

    async fn settle(window: AnyWindowHandle, cx: &mut AsyncApp) {
        for _ in 0..3 {
            cx.background_executor()
                .timer(Duration::from_millis(50))
                .await;
            let _ = window.update(cx, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            });
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn save(
        name: &str,
        dir: &Path,
        palette: Palette,
        light: bool,
        dims: (f32, f32),
        build: impl FnOnce(&mut gpui::Window, &mut App) -> AnyView + 'static,
        previous: &mut Option<AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) {
        let settings = Settings {
            palette,
            light,
            ..Default::default()
        };
        let _ = cx.update(|cx| theme::apply(cx, &settings));
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(dims.0), px(dims.1)));
        let options = WindowOptions {
            show: false,
            focus: false,
            ..aaacord::frame::window_options("Houki", bounds, size(px(300.), px(200.)))
        };
        let window: AnyWindowHandle = cx
            .update(|cx| {
                cx.open_window(options, move |window, cx| {
                    window.resize(size(px(dims.0), px(dims.1)));
                    let view = build(window, cx);
                    cx.new(|cx| gpui_component::Root::new(view, window, cx))
                })
            })
            .await
            .expect("open hidden window")
            .into();
        if let Some(old) = previous.replace(window) {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
        settle(window, cx).await;
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .expect("window alive")
            .expect("render image");
        let path = dir.join(format!("{name}.png"));
        image.save(&path).expect("save screenshot");
        println!("{} {}x{}", path.display(), image.width(), image.height());
    }

    pub fn main() {
        let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shots");
        std::fs::create_dir_all(&dir).expect("create shots dir");
        gpui_platform::application()
            .with_assets(icons::Assets)
            .run(move |cx: &mut App| {
                aaacord::init(cx, Palette::Relay, false);
                cx.spawn(async move |cx| {
                    let mut previous = None;
                    let shell_cases = [
                        ("phase1-shell-dark", Palette::Relay, false),
                        ("phase1-shell-light", Palette::Catppuccin, true),
                        ("phase1-shell-rosepine", Palette::RosePine, false),
                    ];
                    for (name, palette, light) in shell_cases {
                        save(
                            name,
                            &dir,
                            palette,
                            light,
                            MAIN_SIZE,
                            move |window, cx| {
                                let s = Settings {
                                    palette,
                                    light,
                                    ..Default::default()
                                };
                                let store = cx.new(|_| Store::demo(s, None));
                                seed_badges_and_pins(&store, cx);
                                cx.new(|cx| {
                                    let mut shell = Shell::new(store, window, cx);
                                    shell.assume_active(true);
                                    shell
                                })
                                .into()
                            },
                            &mut previous,
                            cx,
                        )
                        .await;
                    }

                    for (suffix, palette, light) in [
                        ("dark", Palette::Relay, false),
                        ("light", Palette::Catppuccin, true),
                    ] {
                        let name = format!("phase1-pinned-{suffix}");
                        save(
                            &name,
                            &dir,
                            palette,
                            light,
                            PINNED_SIZE,
                            move |window, cx| {
                                let s = Settings {
                                    palette,
                                    light,
                                    ..Default::default()
                                };
                                let store = cx.new(|_| Store::demo(s, None));
                                seed_badges_and_pins(&store, cx);
                                cx.new(|cx| {
                                    let mut view = PinnedWindow::new(
                                        store,
                                        Id::from("studio/general"),
                                        window,
                                        cx,
                                    );
                                    view.assume_active(true);
                                    view
                                })
                                .into()
                            },
                            &mut previous,
                            cx,
                        )
                        .await;

                        let prefs_name = format!("phase1-prefs-addons-{suffix}");
                        save(
                            &prefs_name,
                            &dir,
                            palette,
                            light,
                            PREFS_SIZE,
                            move |window, cx| {
                                let s = Settings {
                                    palette,
                                    light,
                                    message_log: true,
                                    silent_messages: true,
                                    ..Default::default()
                                };
                                let store = cx.new(|_| Store::demo(s, None));
                                cx.new(|cx| {
                                    let mut prefs = Addons::new(store, window, cx);
                                    prefs.assume_active(true);
                                    prefs.show("background", window, cx);
                                    prefs
                                })
                                .into()
                            },
                            &mut previous,
                            cx,
                        )
                        .await;
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
    }
}
