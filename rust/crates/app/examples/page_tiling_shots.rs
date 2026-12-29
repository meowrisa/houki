//! Hidden-window pictures of the real shell with Friends and Notifications tiled, and of
//! the Add account dialog over it.
//!
//! `cargo run -p aaacord --features shots --example page_tiling_shots`

#[cfg(not(feature = "shots"))]
fn main() {
    eprintln!("run with --features shots");
}

#[cfg(feature = "shots")]
fn main() {
    use aaacord::{
        icons,
        shell::{Cmd, Shell},
        signin::SignInMode,
        store::Store,
        theme::{self, Palette},
    };
    use aaacord_state::Settings;
    use aaacord_types::{FRIENDS_ID, NOTIFICATIONS_ID};
    use gpui::{App, AppContext as _, Bounds, WindowOptions, point, px, size};
    use std::{path::PathBuf, time::Duration};

    let dir = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../shots");
    gpui_platform::application()
        .with_assets(icons::Assets)
        .run(move |cx: &mut App| {
            aaacord::init(cx, Palette::Relay, false);
            cx.spawn(async move |cx| {
                for (name, light, signin) in [
                    ("page-tiling-dark", false, false),
                    ("page-tiling-light", true, false),
                    ("page-add-account-dark", false, true),
                ] {
                    let settings = Settings {
                        light,
                        ..Settings::default()
                    };
                    cx.update(|cx| theme::apply(cx, &settings));
                    let dims = size(px(1240.), px(760.));
                    let options = WindowOptions {
                        show: false,
                        focus: false,
                        ..aaacord::frame::window_options(
                            "Houki",
                            Bounds::new(point(px(0.), px(0.)), dims),
                            size(px(300.), px(200.)),
                        )
                    };
                    let slot = std::rc::Rc::new(std::cell::RefCell::new(None));
                    let made = slot.clone();
                    let window: gpui::AnyWindowHandle = cx
                        .update(|cx| {
                            cx.open_window(options, move |window, cx| {
                                window.resize(dims);
                                let store = cx.new(|_| Store::demo(settings, None));
                                let shell = cx.new(|cx| {
                                    let mut shell = Shell::new(store, window, cx);
                                    shell.assume_active(true);
                                    shell
                                });
                                *made.borrow_mut() = Some(shell.clone());
                                cx.new(|cx| gpui_component::Root::new(shell, window, cx))
                            })
                        })
                        .await
                        .expect("open hidden window")
                        .into();
                    let shell: gpui::Entity<Shell> = slot.take().expect("shell made");
                    let _ = cx.update_window(window, |_, window, cx| {
                        shell.update(cx, |shell, cx| {
                            if signin {
                                shell.open_signin(SignInMode::AddAccount, window, cx);
                            } else {
                                for command in [
                                    Cmd::SplitRight(Some(FRIENDS_ID.into())),
                                    Cmd::SplitBelow(Some(NOTIFICATIONS_ID.into())),
                                ] {
                                    shell.run(command, window, cx);
                                }
                            }
                        });
                    });
                    for _ in 0..3 {
                        cx.background_executor()
                            .timer(Duration::from_millis(50))
                            .await;
                        let _ = window.update(cx, |_, window, cx| {
                            window.refresh();
                            window.draw(cx).clear(cx);
                        });
                    }
                    let image = window
                        .update(cx, |_, window, _| window.render_to_image())
                        .expect("window alive")
                        .expect("render image");
                    let path = dir.join(format!("{name}.png"));
                    image.save(&path).expect("save screenshot");
                    println!("{name}");
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
