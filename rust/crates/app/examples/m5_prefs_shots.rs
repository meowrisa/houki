//! Hidden-window screenshots for Preferences & Message Log:
//! - `m5-prefs-{general,messages,privacy,notifications,sounds,shortcuts}-{dark,light}.png`
//! - `m5-message-log-{dark,light}.png`
//!
//! `cargo run -p aaacord --features shots --example m5_prefs_shots`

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
        shell::{Preferences, PreferencesPage, message_log::MessageLogWindow},
        store::Store,
        theme::{self, Palette},
    };
    use aaacord_state::Settings;
    use aaacord_types::Post;
    use chrono::Utc;
    use gpui::{
        AnyView, AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Entity, WindowOptions,
        point, px, size,
    };
    use std::{
        path::{Path, PathBuf},
        time::Duration,
    };

    const PREFS_SIZE: (f32, f32) = (706., 580.);
    const LOG_SIZE: (f32, f32) = (500., 430.);

    fn seed_message_log(store: &Entity<Store>, cx: &mut App) {
        store.update(cx, |store, cx| {
            let p1 = Post::new(
                "log-1",
                "mika",
                "Mika",
                "Shipping the build at 3pm today — please verify release notes first.",
                Utc::now() - chrono::Duration::minutes(12),
            );
            store.record_message_change(
                "#general",
                &p1,
                Some("Shipping the build at 4pm today — please verify release notes first."),
                false,
                cx,
            );
            let p2 = Post::new(
                "log-2",
                "nico",
                "Nico",
                "Oops, wrong channel! ||hidden spoiler text||",
                Utc::now() - chrono::Duration::minutes(4),
            );
            store.record_message_change("#announcements", &p2, None, false, cx);
            let p3 = Post::new(
                "log-3",
                "tess",
                "Tess",
                "Updated the theme contrast tokens for Catppuccin Latte and Mocha.",
                Utc::now() - chrono::Duration::minutes(1),
            );
            store.record_message_change(
                "#design",
                &p3,
                Some(
                    "Updated the theme contrast tokens for Catppuccin Latte, Mocha, and Rosé Pine.",
                ),
                false,
                cx,
            );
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
                    let pages = [
                        ("general", PreferencesPage::General),
                        ("messages", PreferencesPage::Messages),
                        ("privacy", PreferencesPage::Privacy),
                        ("notifications", PreferencesPage::Notifications),
                        ("sounds", PreferencesPage::Notifications),
                        ("shortcuts", PreferencesPage::Shortcuts),
                    ];
                    for (suffix, palette, light) in [
                        ("dark", Palette::Relay, false),
                        ("light", Palette::Catppuccin, true),
                    ] {
                        for (slug, page) in pages {
                            let name = format!("m5-prefs-{slug}-{suffix}");
                            save(
                                &name,
                                &dir,
                                palette,
                                light,
                                PREFS_SIZE,
                                move |window, cx| {
                                    let s = Settings {
                                        palette,
                                        light,
                                        message_log: true,
                                        sound_volume: 75,
                                        ..Default::default()
                                    };
                                    let store = cx.new(|_| Store::demo(s, None));
                                    cx.new(|cx| {
                                        let mut prefs = Preferences::new(store, window, cx);
                                        prefs.assume_active(true);
                                        prefs.show_page(page, window, cx);
                                        if slug == "sounds" {
                                            prefs.scroll_notifications();
                                        }
                                        prefs
                                    })
                                    .into()
                                },
                                &mut previous,
                                cx,
                            )
                            .await;
                        }

                        let log_name = format!("m5-message-log-{suffix}");
                        save(
                            &log_name,
                            &dir,
                            palette,
                            light,
                            LOG_SIZE,
                            move |window, cx| {
                                let s = Settings {
                                    palette,
                                    light,
                                    message_log: true,
                                    ..Default::default()
                                };
                                let store = cx.new(|_| Store::demo(s, None));
                                seed_message_log(&store, cx);
                                cx.new(|cx| {
                                    let mut view = MessageLogWindow::new(store, window, cx);
                                    view.assume_active(true);
                                    view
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
