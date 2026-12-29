//! Hidden-window pictures of every Preferences page and of a favorite server in the sidebar,
//! dark, light and wallpaper-matched, into `shots/density`.
//!
//! `cargo run -p aaacord --features shots --example density_shots`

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
        shell::{AddonFilter, Addons, Preferences, PreferencesPage, Shell},
        store::Store,
        theme::{self, Palette},
    };
    use aaacord_state::{Settings, settings::Background};
    use gpui::{
        AnyView, AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Entity, WindowOptions,
        point, px, size,
    };
    use image::{Rgb, RgbImage};
    use std::{cell::OnceCell, path::Path, rc::Rc, time::Duration};

    fn hidden(width: f32, height: f32) -> WindowOptions {
        let bounds = Bounds::new(point(px(0.), px(0.)), size(px(width), px(height)));
        WindowOptions {
            show: false,
            focus: false,
            ..aaacord::frame::window_options("Houki", bounds, size(px(300.), px(200.)))
        }
    }

    async fn open(
        width: f32,
        height: f32,
        cx: &mut AsyncApp,
        build: impl FnOnce(&mut gpui::Window, &mut App) -> AnyView + 'static,
    ) -> AnyWindowHandle {
        cx.update(|cx| {
            cx.open_window(hidden(width, height), move |window, cx| {
                window.resize(size(px(width), px(height)));
                let view = build(window, cx);
                cx.new(|cx| gpui_component::Root::new(view, window, cx))
            })
        })
        .await
        .expect("open hidden window")
        .into()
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

    fn save(window: AnyWindowHandle, path: &Path, cx: &mut AsyncApp) {
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .expect("window alive")
            .expect("render image");
        image.save(path).expect("save screenshot");
        println!("{} {}x{}", path.display(), image.width(), image.height());
    }

    fn settings(palette: Palette, light: bool) -> Settings {
        let mut settings = Settings {
            palette,
            light,
            message_log: true,
            ..Default::default()
        };
        let layout = settings.profile_mut("demo");
        // Two favorite servers (one muted) beside one that is not, and a starred channel.
        layout.favorite_servers.insert("dev".into());
        layout.favorite_servers.insert("fm".into());
        layout.muted.insert("fm".into());
        layout.stars.insert("studio/general".into());
        settings
    }

    fn shell(store: &Entity<Store>, cx: &mut App, window: &mut gpui::Window) -> Entity<Shell> {
        let store = store.clone();
        cx.new(|cx| {
            let mut shell = Shell::new(store, window, cx);
            shell.assume_active(true);
            shell
        })
    }

    fn preferences(
        store: Entity<Store>,
        page: PreferencesPage,
        window: &mut gpui::Window,
        cx: &mut App,
    ) -> AnyView {
        cx.new(|cx| {
            let mut prefs = Preferences::new(store, window, cx);
            prefs.assume_active(true);
            prefs.show_page(page, window, cx);
            prefs
        })
        .into()
    }

    /// A dusk-purple picture, so the matched scheme comes out like a violet wallpaper.
    fn dusk(x: u32, y: u32) -> Rgb<u8> {
        let t = y as f32 / 720.;
        let glow =
            (1. - ((x as f32 - 900.).powi(2) + (y as f32 - 260.).powi(2)).sqrt() / 420.).max(0.);
        let mix = |a: f32, b: f32| (a + (b - a) * t + glow * 70.).clamp(0., 255.) as u8;
        Rgb([mix(96., 30.), mix(72., 20.), mix(150., 52.)])
    }

    pub fn main() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"))
            .ancestors()
            .nth(2)
            .expect("workspace root");
        let dir = root.join("shots/density");
        let fixtures = root.join("target/astra-bg");
        std::fs::create_dir_all(&dir).expect("create shots dir");
        std::fs::create_dir_all(&fixtures).expect("create fixtures dir");
        let wallpaper = fixtures.join("Dusk.png");
        RgbImage::from_fn(1280, 720, dusk)
            .save(&wallpaper)
            .expect("write wallpaper");
        gpui_platform::application()
            .with_assets(icons::Assets)
            .run(move |cx: &mut App| {
                aaacord::init(cx, Palette::Relay, false);
                cx.spawn(async move |cx| {
                    let pages = [
                        ("general", PreferencesPage::General),
                        ("appearance", PreferencesPage::Appearance),
                        ("messages", PreferencesPage::Messages),
                        ("privacy", PreferencesPage::Privacy),
                        ("notifications", PreferencesPage::Notifications),
                        ("voice", PreferencesPage::Voice),
                        ("shortcuts", PreferencesPage::Shortcuts),
                    ];
                    // Windows stay open: closing the last one would quit the app.
                    let mut previous = Vec::new();
                    for (suffix, palette, light, matched) in [
                        ("dark", Palette::Relay, false, false),
                        ("light", Palette::Catppuccin, true, false),
                        ("matched", Palette::Catppuccin, true, true),
                    ] {
                        let mut s = settings(palette, light);
                        if matched {
                            s.background = Background {
                                enabled: true,
                                path: wallpaper.to_str().expect("utf-8 path").to_owned(),
                                match_colors: true,
                                accent: Some("#C7A7F7".into()),
                                ..Default::default()
                            };
                        }
                        let _ = cx.update(|cx| theme::apply(cx, &s));
                        let store = cx.new(|_| Store::demo(s, None));
                        store.update(cx, |store, cx| {
                            let calls = cx.new(|_| CallCenter::default());
                            store.attach_calls(calls, cx);
                        });

                        // The shell loads the wallpaper the matched colors come from.
                        let view = Rc::new(OnceCell::new());
                        let main = {
                            let (store, view) = (store.clone(), view.clone());
                            open(1100., 760., cx, move |window, cx| {
                                let shell = shell(&store, cx, window);
                                view.set(shell.clone()).ok();
                                shell.into()
                            })
                            .await
                        };
                        let view = view.get().expect("mounted shell").clone();
                        for _ in 0..100 {
                            settle(main, cx).await;
                            if !matched || cx.update(|cx| view.read(cx).wallpaper_size().is_some())
                            {
                                break;
                            }
                        }
                        settle(main, cx).await;
                        save(main, &dir.join(format!("sidebar-{suffix}.png")), cx);

                        for (slug, page) in pages {
                            let store = store.clone();
                            let window = open(706., 580., cx, move |window, cx| {
                                preferences(store, page, window, cx)
                            })
                            .await;
                            settle(window, cx).await;
                            save(window, &dir.join(format!("{slug}-{suffix}.png")), cx);
                            let _ = window.update(cx, |_, window, _| window.remove_window());
                        }
                        // The smallest the window goes, where clipping would show first.
                        // The Add-ons window: the gallery, a filter, a search with no
                        // matches, and two add-ons open.
                        let made = Rc::new(OnceCell::new());
                        let addons = {
                            let (store, made) = (store.clone(), made.clone());
                            open(660., 500., cx, move |window, cx| {
                                let view = cx.new(|cx| Addons::new(store, window, cx));
                                view.update(cx, |view, cx| {
                                    view.assume_active(true);
                                    view.edit(cx, |s| {
                                        s.silent_messages = true;
                                        s.call_timer = true;
                                    });
                                });
                                made.set(view.clone()).ok();
                                view.into()
                            })
                            .await
                        };
                        let view = made.get().expect("add-ons").clone();
                        for state in ["gallery", "filtered", "empty", "logger", "background"] {
                            let _ = addons.update(cx, |_, window, cx| {
                                view.update(cx, |view, cx| match state {
                                    "filtered" => view.set_filter(AddonFilter::Tag("Messages"), cx),
                                    "empty" => view.search("nothing like it", window, cx),
                                    "logger" => view.show("message-logger", window, cx),
                                    "background" => view.show("background", window, cx),
                                    _ => {}
                                })
                            });
                            settle(addons, cx).await;
                            save(
                                addons,
                                &dir.join(format!("addons-{state}-{suffix}.png")),
                                cx,
                            );
                        }
                        if suffix == "dark" {
                            // Its smallest size.
                            for state in ["gallery", "background"] {
                                let store = store.clone();
                                let window = open(480., 360., cx, move |window, cx| {
                                    let view = cx.new(|cx| Addons::new(store, window, cx));
                                    view.update(cx, |view, cx| {
                                        if state == "background" {
                                            view.show(state, window, cx);
                                        }
                                    });
                                    view.into()
                                })
                                .await;
                                settle(window, cx).await;
                                save(window, &dir.join(format!("addons-{state}-small.png")), cx);
                                previous.push(window);
                            }
                        }
                        previous.push(addons);

                        if suffix == "dark" {
                            for (slug, page) in pages {
                                let store = store.clone();
                                let window = open(655., 390., cx, move |window, cx| {
                                    preferences(store, page, window, cx)
                                })
                                .await;
                                settle(window, cx).await;
                                save(window, &dir.join(format!("{slug}-small.png")), cx);
                                let _ = window.update(cx, |_, window, _| window.remove_window());
                            }
                        }
                        previous.push(main);
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
    }
}
