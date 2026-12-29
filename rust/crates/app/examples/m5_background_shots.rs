//! cargo run -p aaacord --features shots --example m5_background_shots
//! All data is generated here. Exercise the same asynchronous file loader as the shell.

use aaacord::{
    frame, icons,
    shell::{Addons, Cmd, Shell},
    store::Store,
    theme::Palette,
};
use aaacord_state::{
    Settings,
    palette::{blend, channels},
    settings::Background,
};
use aaacord_types::{FRIENDS_ID, NOTIFICATIONS_ID};
use gpui::{
    AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Entity, WindowOptions, point, px, size,
};
use image::{Rgb, RgbImage};
use std::{cell::OnceCell, path::Path, rc::Rc, time::Duration};

/// An alpine lake at dusk. A broad gradient, sharp ridges and reflected
/// highlights make cropping and accidental double-dimming easy to see.
fn lake(x: u32, y: u32) -> Rgb<u8> {
    let (u, v) = (x as f64 / 1920., y as f64 / 1080.);
    let waves = ((v * 370.).sin() + (u * 39. + v * 957.).sin()) * 0.007;
    let horizon = 0.655;
    let h = if v > horizon {
        2. * horizon - v + waves
    } else {
        v
    };
    let disk = ((u - 0.693) * (16. / 9.)).hypot(h - 0.338);
    let sky = if h < 0.28 {
        blend(0x12234c, 0xa674ad, h / 0.28)
    } else {
        blend(0xa674ad, 0xffbc7b, ((h - 0.28) * 4.6).min(1.))
    };
    let mut c = blend(sky, 0xffca85, (1. - disk * 2.9).max(0.).powi(3));
    if disk < 0.078 {
        c = 0xfff4ca;
    }
    for (i, color) in [0xb56282, 0x754575, 0x453563, 0x23274b, 0x131d37]
        .into_iter()
        .enumerate()
    {
        let phase = 2.8 * i as f64;
        let mut ridge = 0.43 + i as f64 * 0.056 - 0.48 * (u - 0.64).powi(2);
        for (freq, amplitude) in [
            (11., 0.069),
            (34., 0.029),
            (89., 0.01),
            (153., 0.006),
            (421., 0.003),
        ] {
            ridge += ((u * freq + phase).sin().asin()) * amplitude;
        }
        if h > ridge {
            c = color;
        }
    }
    if v > horizon {
        c = blend(c, 0x394f7d, 0.32 + waves * 4.);
        if (u - 0.69 + waves * 5.).abs() < (v - horizon) * 0.18 && waves > 0.003 {
            c = blend(c, 0xffcc8a, 0.82);
        }
    }
    if v > 0.89 + 0.06 * (u * 10.).sin() - (u - 0.41).powi(2) * 0.49 {
        c = 0x10162a;
    }
    Rgb(channels(c))
}

fn busy(x: u32, y: u32) -> Rgb<u8> {
    let (u, v) = (x as f64 - 960., y as f64 - 540.);
    let angle = v.atan2(u);
    let band = (u.hypot(v) / 30. + (angle * 9.).sin() * 2.).abs() as usize;
    let segment = (angle.abs() * 12.) as usize;
    let colors = [
        0xffffff, 0x27c8d0, 0x130e18, 0xe35486, 0xf9b737, 0x472fbd, 0x000000,
    ];
    Rgb(channels(colors[(band + segment) % colors.len()]))
}

fn hidden(width: f32, height: f32) -> WindowOptions {
    WindowOptions {
        show: false,
        focus: false,
        ..frame::window_options(
            "Houki",
            Bounds::new(point(px(0.), px(0.)), size(px(width), px(height))),
            frame::minimum_size(),
        )
    }
}

async fn save(window: AnyWindowHandle, shell: &Entity<Shell>, output: &Path, cx: &mut AsyncApp) {
    let mut frames = 0;
    for _ in 0..100 {
        cx.background_executor()
            .timer(Duration::from_millis(40))
            .await;
        let ready = window
            .update(cx, |_, window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
                shell.read(cx).wallpaper_size().is_some()
            })
            .expect("hidden window");
        if ready {
            frames += 1;
            if frames == 3 {
                break;
            }
        }
    }
    assert_eq!(frames, 3, "wallpaper must load before drawing the example");
    let image = window
        .update(cx, |_, window, _| window.render_to_image())
        .unwrap()
        .unwrap();
    image.save(output).expect("write PNG");
    println!("{} {}x{}", output.display(), image.width(), image.height());
}

fn main() {
    let workspace = Path::new(env!("CARGO_MANIFEST_DIR"))
        .ancestors()
        .nth(2)
        .unwrap();
    let output = workspace.join("shots");
    let fixtures = workspace.join("target/astra-bg");
    std::fs::create_dir_all(&fixtures).unwrap();
    std::fs::create_dir_all(&output).unwrap();
    let sunset = fixtures.join("Lake at dusk.png");
    let pattern = fixtures.join("Kaleidoscope.png");
    RgbImage::from_fn(1920, 1080, lake).save(&sunset).unwrap();
    RgbImage::from_fn(1920, 1080, busy).save(&pattern).unwrap();

    gpui_platform::application()
        .with_assets(icons::Assets)
        .run(move |cx: &mut App| {
            aaacord::init(cx, Palette::Relay, false);
            let store = cx.new(|_| Store::demo(Settings::default(), None));
            // Only this example's pixel-art room has a member column. Leave the
            // demo and benchmark workspace unmodified.
            store.update(cx, |store, cx| {
                store.edit([], cx, |space, layout| {
                    space.room_mut("studio/pixel-art").unwrap().channel.guild_id =
                        Some("studio".into());
                    space.open("studio/pixel-art", layout);
                })
            });
            cx.spawn(async move |cx| {
                let view = Rc::new(OnceCell::new());
                let main = cx
                    .update(|cx| {
                        let store = store.clone();
                        let view = view.clone();
                        cx.open_window(hidden(1220., 799.), move |window, cx| {
                            window.resize(size(px(1220.), px(799.)));
                            let shell = cx.new(|cx| {
                                let mut shell = Shell::new(store, window, cx);
                                shell.assume_active(true);
                                shell
                            });
                            view.set(shell.clone()).ok();
                            cx.new(|cx| gpui_component::Root::new(shell, window, cx))
                        })
                    })
                    .await
                    .expect("open hidden shell");
                let shell = view.get().expect("mounted shell");
                for (name, file, light, opacity, tint, contrast, accent) in [
                    ("dark", &sunset, false, 75, 70, 55, None),
                    ("light", &sunset, true, 68, 60, 55, None),
                    ("busy", &pattern, false, 100, 70, 70, None),
                    ("strong", &sunset, false, 100, 100, 100, Some("#FFBC82")),
                ] {
                    store.update(cx, |store, cx| {
                        store.configure(cx, |s| {
                            s.light = light;
                            s.background = Background {
                                enabled: true,
                                path: file.to_str().unwrap().to_owned(),
                                opacity,
                                tint,
                                contrast,
                                accent: accent.map(String::from),
                                ..Default::default()
                            };
                        })
                    });
                    save(
                        main.into(),
                        shell,
                        &output.join(format!("background-{name}.png")),
                        cx,
                    )
                    .await;
                }
                store.update(cx, |store, cx| {
                    store.configure(cx, |s| {
                        s.background.opacity = 75;
                        s.background.tint = 65;
                        s.background.contrast = 55;
                    })
                });
                // The Friends and Notifications pages let the wallpaper through too.
                for (name, light) in [("pages-dark", false), ("pages-light", true)] {
                    store.update(cx, |store, cx| store.configure(cx, |s| s.light = light));
                    if !light {
                        let _ = cx.update_window(main.into(), |_, window, cx| {
                            shell.update(cx, |shell, cx| {
                                for command in [
                                    Cmd::SplitRight(Some(FRIENDS_ID.into())),
                                    Cmd::SplitBelow(Some(NOTIFICATIONS_ID.into())),
                                ] {
                                    shell.run(command, window, cx);
                                }
                            })
                        });
                    }
                    save(
                        main.into(),
                        shell,
                        &output.join(format!("background-{name}.png")),
                        cx,
                    )
                    .await;
                }
                store.update(cx, |store, cx| store.configure(cx, |s| s.light = false));
                let prefs = cx
                    .update(|cx| {
                        let options = WindowOptions {
                            window_min_size: Some(size(px(655.), px(390.))),
                            ..hidden(706., 580.)
                        };
                        cx.open_window(options, move |window, cx| {
                            window.resize(size(px(706.), px(580.)));
                            let view = cx.new(|cx| {
                                let mut prefs = Addons::new(store, window, cx);
                                prefs.assume_active(true);
                                prefs.show("background", window, cx);
                                prefs
                            });
                            cx.new(|cx| gpui_component::Root::new(view, window, cx))
                        })
                    })
                    .await
                    .expect("open hidden preferences");
                save(
                    prefs.into(),
                    shell,
                    &output.join("background-prefs.png"),
                    cx,
                )
                .await;
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
