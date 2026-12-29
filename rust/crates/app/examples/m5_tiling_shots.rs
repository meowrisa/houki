//! Hidden-window screenshots for workspace tiling & split panes.
//!
//! `cargo run -p aaacord --features shots --example m5_tiling_shots`

#[cfg(not(feature = "shots"))]
fn main() {
    eprintln!("Rebuild with `--features shots` to run m5_tiling_shots.");
}

#[cfg(feature = "shots")]
mod shots {
    use aaacord::{
        icons,
        shell::tiling::{
            TileChrome, TileContent, TileSlot, TilingState, ToolsDock, render_tile_frame,
            render_tiled_workspace,
        },
        theme::{self, theme},
    };
    use gpui::{
        AnyElement, AnyWindowHandle, App, AppContext as _, AsyncApp, Bounds, Context, Entity,
        IntoElement, ParentElement as _, Render, Styled as _, Window, WindowOptions, div, point,
        px, size,
    };
    use std::{
        path::{Path, PathBuf},
        rc::Rc,
        time::Duration,
    };

    fn message_row(author: &str, time: &str, body: &str, accent: bool, cx: &App) -> AnyElement {
        let c = theme(cx).colors;
        div()
            .flex()
            .flex_col()
            .gap(px(2.))
            .px(px(12.))
            .py(px(6.))
            .border_b_1()
            .border_color(c.line.opacity(0.4))
            .child(
                div()
                    .flex()
                    .items_baseline()
                    .gap(px(8.))
                    .child(
                        div()
                            .text_size(px(13.))
                            .text_color(if accent { c.accent } else { c.ink })
                            .child(author.to_string()),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(c.faint)
                            .child(time.to_string()),
                    ),
            )
            .child(
                div()
                    .text_size(px(13.))
                    .text_color(c.ink)
                    .child(body.to_string()),
            )
            .into_any_element()
    }

    fn channel_body(title: &str, messages: &[(&str, &str, &str, bool)], cx: &App) -> AnyElement {
        let c = theme(cx).colors;
        let mut feed = div().flex().flex_col().flex_1().min_h_0().overflow_hidden();
        for &(author, time, body, accent) in messages {
            feed = feed.child(message_row(author, time, body, accent, cx));
        }
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(c.panel)
            .child(
                div()
                    .flex_none()
                    .px(px(12.))
                    .py(px(8.))
                    .border_b_1()
                    .border_color(c.line)
                    .bg(c.base)
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(format!("Topic: {title}")),
            )
            .child(feed)
            .child(
                div()
                    .flex_none()
                    .m(px(8.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(3.))
                    .bg(c.base)
                    .border_1()
                    .border_color(c.line)
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child("Message channel…"),
            )
            .into_any_element()
    }

    fn primary_pane(cx: &App) -> AnyElement {
        let c = theme(cx).colors;
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(32.))
                    .px(px(12.))
                    .bg(c.bar)
                    .border_b_1()
                    .border_color(c.line)
                    .text_size(px(13.))
                    .text_color(c.ink)
                    .child("#general · Nightshift Studio"),
            )
            .child(channel_body(
                "Daily notes and workspace layout reviews",
                &[
                    (
                        "Mika",
                        "12:41",
                        "Docked the tools pane on the right to compare against the old WPF spacing.",
                        true,
                    ),
                    (
                        "Rowan",
                        "12:43",
                        "5px splitters match Tiling.cs nicely and flex-grow avoids any overflow.",
                        false,
                    ),
                    (
                        "Tess",
                        "12:47",
                        "Mixed 3-pane right-then-below feels crisp at 1120×720.",
                        false,
                    ),
                    (
                        "Nico",
                        "12:51",
                        "Swap-with-primary clicks work cleanly from the pane header title.",
                        true,
                    ),
                ],
                cx,
            ))
            .into_any_element()
    }

    struct TwoPaneHost;
    impl Render for TwoPaneHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let state = TilingState {
                secondary: Some(TileSlot {
                    content: TileContent::Room("pixel-art".into()),
                    below: false,
                }),
                tertiary: None,
                fraction1: 0.4,
                fraction2: 0.3,
                drag_zone: None,
            };
            let secondary = render_tile_frame(
                "tile-secondary",
                TileChrome {
                    title: "#pixel-art".into(),
                    swap_label: Some("Swap with primary pane"),
                    toggle_axis: None,
                    close_label: "Close split pane",
                    body: channel_body(
                        "Sprites, palettes, and dusk studies",
                        &[
                            (
                                "Mika",
                                "12:38",
                                "320×144 east platform frame, scaled up nearest-neighbor.",
                                true,
                            ),
                            (
                                "Rowan",
                                "12:44",
                                "Cooler shadows make the station lamps pop much better.",
                                false,
                            ),
                        ],
                        cx,
                    ),
                },
                Some(Rc::new(|_, _| {})),
                |_, _| {},
                cx,
            );
            let c = theme(cx).colors;
            div()
                .size_full()
                .p(px(8.))
                .bg(c.base)
                .child(render_tiled_workspace(
                    primary_pane(cx),
                    Some(secondary),
                    None,
                    &state,
                    |_, _, _| {},
                    |_, _, _| {},
                    |_, _| {},
                    cx,
                ))
        }
    }

    struct ThreePaneMixedHost;
    impl Render for ThreePaneMixedHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let state = TilingState {
                secondary: Some(TileSlot {
                    content: TileContent::Room("design".into()),
                    below: false,
                }),
                tertiary: Some(TileSlot {
                    content: TileContent::Room("build-log".into()),
                    below: true,
                }),
                fraction1: 0.42,
                fraction2: 0.38,
                drag_zone: None,
            };
            let secondary = render_tile_frame(
                "tile-sec-mixed",
                TileChrome {
                    title: "#design".into(),
                    swap_label: Some("Swap with primary pane"),
                    toggle_axis: None,
                    close_label: "Close split pane",
                    body: channel_body(
                        "Header & splitter contrast review",
                        &[
                            (
                                "Tess",
                                "12:20",
                                "Header bar height is 26px with c.bar fill.",
                                false,
                            ),
                            (
                                "Nico",
                                "12:24",
                                "Close glyph aligns flush right without clipping.",
                                true,
                            ),
                        ],
                        cx,
                    ),
                },
                Some(Rc::new(|_, _| {})),
                |_, _| {},
                cx,
            );
            let tertiary = render_tile_frame(
                "tile-ter-mixed",
                TileChrome {
                    title: "#build-log".into(),
                    swap_label: Some("Swap with primary pane"),
                    toggle_axis: None,
                    close_label: "Close third pane",
                    body: channel_body(
                        "Offline verification checks",
                        &[
                            ("CI", "12:52", "shell::tiling tests passed (11/11).", true),
                            ("CI", "12:53", "clippy -D warnings clean.", false),
                        ],
                        cx,
                    ),
                },
                Some(Rc::new(|_, _| {})),
                |_, _| {},
                cx,
            );
            let c = theme(cx).colors;
            div()
                .size_full()
                .p(px(8.))
                .bg(c.base)
                .child(render_tiled_workspace(
                    primary_pane(cx),
                    Some(secondary),
                    Some(tertiary),
                    &state,
                    |_, _, _| {},
                    |_, _, _| {},
                    |_, _| {},
                    cx,
                ))
        }
    }

    struct ToolsDockHost {
        tools: Entity<ToolsDock>,
    }
    impl Render for ToolsDockHost {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let state = TilingState {
                secondary: Some(TileSlot {
                    content: TileContent::Tools,
                    below: false,
                }),
                tertiary: None,
                fraction1: 0.28,
                fraction2: 0.3,
                drag_zone: None,
            };
            let tools_frame = render_tile_frame(
                "tile-tools",
                TileChrome {
                    title: "Tools".into(),
                    swap_label: None,
                    toggle_axis: None,
                    close_label: "Close tools",
                    body: self.tools.clone().into_any_element(),
                },
                None,
                |_, _| {},
                cx,
            );
            let c = theme(cx).colors;
            div()
                .size_full()
                .p(px(8.))
                .bg(c.base)
                .child(render_tiled_workspace(
                    primary_pane(cx),
                    Some(tools_frame),
                    None,
                    &state,
                    |_, _, _| {},
                    |_, _, _| {},
                    |_, _| {},
                    cx,
                ))
        }
    }

    async fn settle(window: AnyWindowHandle, cx: &mut AsyncApp) {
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

    async fn save_shot<V: Render + 'static>(
        name: &str,
        dims: (f32, f32),
        light: bool,
        out: &Path,
        prev: Option<AnyWindowHandle>,
        cx: &mut AsyncApp,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) -> Result<AnyWindowHandle, String> {
        let wanted = size(px(dims.0), px(dims.1));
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
            cx.open_window(options, move |window, cx| {
                window.resize(wanted);
                let view = build(window, cx);
                cx.new(|cx| gpui_component::Root::new(view, window, cx))
            })
        });
        let window: AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
        // Close previous window ONLY after the new window is open so GPUI doesn't quit early.
        if let Some(old) = prev {
            let _ = old.update(cx, |_, w, _| w.remove_window());
        }
        settle(window, cx).await;
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let path = out.join(name);
        image.save(&path).map_err(|e| e.to_string())?;
        println!("{} {}x{}", path.display(), image.width(), image.height());
        Ok(window)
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
                    let mut prev = None;
                    let mut errors = Vec::new();

                    for light in [false, true] {
                        let suffix = if light { "light" } else { "dark" };
                        match save_shot(
                            &format!("m5-tiling-2pane-right-{suffix}.png"),
                            (1040., 640.),
                            light,
                            &out,
                            prev,
                            cx,
                            |_, cx| cx.new(|_| TwoPaneHost),
                        )
                        .await
                        {
                            Ok(win) => prev = Some(win),
                            Err(err) => errors.push(err),
                        }

                        match save_shot(
                            &format!("m5-tiling-3pane-mixed-{suffix}.png"),
                            (1120., 700.),
                            light,
                            &out,
                            prev,
                            cx,
                            |_, cx| cx.new(|_| ThreePaneMixedHost),
                        )
                        .await
                        {
                            Ok(win) => prev = Some(win),
                            Err(err) => errors.push(err),
                        }

                        match save_shot(
                            &format!("m5-tiling-tools-dock-{suffix}.png"),
                            (1040., 720.),
                            light,
                            &out,
                            prev,
                            cx,
                            |_, cx| {
                                let tools = cx.new(|_| ToolsDock::new());
                                cx.new(|_| ToolsDockHost { tools })
                            },
                        )
                        .await
                        {
                            Ok(win) => prev = Some(win),
                            Err(err) => errors.push(err),
                        }
                    }

                    if !errors.is_empty() {
                        for err in errors {
                            eprintln!("m5_tiling_shots error: {err}");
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
