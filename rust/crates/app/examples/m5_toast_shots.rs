//! Hidden-window screenshots of `ToastView` cards (normal + spoiler-masked).
//!
//! `cargo run -p aaacord --features shots --example m5_toast_shots`

#[cfg(not(feature = "shots"))]
fn main() {
    eprintln!("Run with --features shots");
}

#[cfg(feature = "shots")]
mod shots {
    use aaacord::{
        art, icons,
        shell::alerts::{ToastView, format_alert},
        theme::{self, theme},
    };
    use aaacord_state::Settings;
    use gpui::{
        App, AppContext as _, AsyncApp, Bounds, Context, Entity, IntoElement, ParentElement as _,
        Render, Styled as _, Window, WindowOptions, div, point, px, size,
    };
    use std::{path::Path, path::PathBuf, time::Duration};

    struct ToastHost {
        normal: Entity<ToastView>,
        spoiler: Entity<ToastView>,
        hidden_preview: Entity<ToastView>,
    }

    impl Render for ToastHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let c = theme(cx).colors;
            let card = ToastView::size(theme(cx));
            let sized =
                |view: &Entity<ToastView>| div().w(card.width).h(card.height).child(view.clone());
            div()
                .size_full()
                .flex()
                .flex_col()
                .items_center()
                .justify_center()
                .gap(px(14.))
                .p(px(20.))
                .bg(c.base)
                .child(sized(&self.normal))
                .child(sized(&self.spoiler))
                .child(sized(&self.hidden_preview))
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
        light: bool,
        out: &Path,
        previous: &mut Option<gpui::AnyWindowHandle>,
        cx: &mut AsyncApp,
    ) -> Result<(), String> {
        let wanted = size(px(400.), px(360.));
        let options = WindowOptions {
            show: false,
            focus: false,
            ..aaacord::frame::window_options(
                "Houki",
                Bounds::new(point(px(0.), px(0.)), wanted),
                size(px(100.), px(100.)),
            )
        };
        let opening = cx.update(|cx| {
            theme::install(cx, theme::Palette::Relay, light);
            let preview_on = Settings {
                show_preview: true,
                ..Default::default()
            };
            let preview_off = Settings {
                show_preview: false,
                ..Default::default()
            };
            // `face` stays None offline, so the preview cards show the sender monogram.
            let mut normal_payload = format_alert(
                &preview_on,
                "Nightshift Studio",
                Some("#pixel-art"),
                "Mika",
                "Frame 18 is up! Shifted the shadows a little bluer so the station lamps pop.",
                true,
            );
            normal_payload.author_color = Some(art::index("Mika"));
            let mut spoiler_payload = format_alert(
                &preview_on,
                "Nightshift Studio",
                Some("#story"),
                "Rowan",
                "Wait until you see ||the hidden east platform ending||",
                false,
            );
            spoiler_payload.author_color = Some(art::index("Rowan"));
            let mut hidden_payload = format_alert(
                &preview_off,
                "Nightshift Studio",
                Some("#general"),
                "Tess",
                "Should stay hidden",
                false,
            );
            hidden_payload.author_color = Some(art::index("Tess"));
            cx.open_window(options, move |window, cx| {
                window.resize(wanted);
                let host = cx.new(|cx| ToastHost {
                    normal: cx.new(|_| ToastView::new(normal_payload)),
                    spoiler: cx.new(|_| ToastView::new(spoiler_payload)),
                    hidden_preview: cx.new(|_| ToastView::new(hidden_payload)),
                });
                cx.new(|cx| gpui_component::Root::new(host, window, cx))
            })
        });
        let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
        // Open next window BEFORE removing previous window so GPUI does not quit early.
        if let Some(old) = previous.replace(window) {
            let _ = old.update(cx, |_, window, _| window.remove_window());
        }
        settle(window, cx).await;
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let path = out.join(name);
        image.save(&path).map_err(|e| e.to_string())?;
        println!("{} {}x{}", path.display(), image.width(), image.height());
        Ok(())
    }

    pub fn run() {
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("shots");
        gpui_platform::application()
            .with_assets(icons::Assets)
            .run(move |cx: &mut App| {
                aaacord::init(cx, theme::Palette::Relay, false);
                cx.spawn(async move |cx| {
                    let _ = std::fs::create_dir_all(&out);
                    let mut previous = None;
                    for (name, light) in
                        [("m5-toast-dark.png", false), ("m5-toast-light.png", true)]
                    {
                        if let Err(err) = capture(name, light, &out, &mut previous, cx).await {
                            eprintln!("m5_toast_shots error ({name}): {err}");
                        }
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
    }
}

#[cfg(feature = "shots")]
fn main() {
    shots::run();
}
