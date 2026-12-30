//! Hidden-window screenshots for the social views.
//!
//! `cargo run -p aaacord --features shots --example social_shots`

use aaacord::{
    art,
    icons::{self, glyph, symbol},
    social::{
        FriendsTab, FriendsView, NotificationsTab, NotificationsView, ProfileView, SelfProfileView,
        model::demo, self_profile_popover,
    },
    theme::{self, Palette, theme},
    ui::{Avatar, Presence},
};
use gpui::{
    AnyView, App, AppContext as _, AsyncApp, Bounds, Context, Entity, FontWeight, ImageSource,
    IntoElement, ParentElement as _, Render, Styled as _, Window, WindowOptions, div, img, point,
    px, size,
};
use std::{path::PathBuf, time::Duration};

#[derive(Clone, Copy)]
enum Scene {
    Friends,
    Profile,
    SelfDark,
    SelfLight,
    Notifications(NotificationsTab),
}

const SCENES: [(&str, Scene, bool, (f32, f32)); 7] = [
    ("social-friends-dark", Scene::Friends, false, (820., 540.)),
    ("social-profile-dark", Scene::Profile, false, (322., 505.)),
    ("social-self-dark", Scene::SelfDark, false, (316., 466.)),
    ("social-self-light", Scene::SelfLight, true, (316., 466.)),
    (
        "social-notifications-dark",
        Scene::Notifications(NotificationsTab::ForYou),
        false,
        (820., 460.),
    ),
    (
        "social-notifications-mentions-light",
        Scene::Notifications(NotificationsTab::Broad),
        true,
        (820., 460.),
    ),
    (
        "social-notifications-settings-dark",
        Scene::Notifications(NotificationsTab::Settings),
        false,
        (820., 460.),
    ),
];

struct PopoutHost {
    title: &'static str,
    body: AnyView,
}

impl Render for PopoutHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let icon = art::icon(cx, 32);
        div()
            .size_full()
            .flex()
            .flex_col()
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(24.))
                    .px(px(8.))
                    .bg(c.base)
                    .border_b_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .items_center()
                            .gap(px(6.))
                            .min_w_0()
                            .children(icon.map(|src| img(ImageSource::Render(src)).size(px(14.))))
                            .child(
                                div()
                                    .text_size(px(11.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(c.ink)
                                    .child(self.title),
                            ),
                    )
                    .child(div().text_color(c.faint).child(symbol(
                        glyph::CAPTION_CLOSE,
                        px(10.),
                        cx,
                    ))),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .overflow_hidden()
                    .child(self.body.clone()),
            )
    }
}

struct SelfAnchorHost {
    popover: Entity<SelfProfileView>,
}

impl Render for SelfAnchorHost {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let round = theme(cx).metrics.round_avatars;
        let h = window.viewport_size().height;
        let pixels = (23. * window.scale_factor()).round() as u32;
        let footer = div()
            .flex()
            .items_center()
            .w_full()
            .h(px(39.))
            .pl(px(9.))
            .pr(px(8.))
            .bg(c.panel)
            .border_t_1()
            .border_color(c.line)
            .child(
                Avatar::new("Local demo", px(23.))
                    .image(art::portrait(cx, "demo", pixels))
                    .round(round)
                    .presence(Some(Presence::Online))
                    .backdrop(c.panel),
            )
            .child(
                div()
                    .flex_1()
                    .ml(px(7.))
                    .text_size(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.ink)
                    .child("Local demo"),
            );
        div()
            .relative()
            .flex()
            .flex_col()
            .justify_end()
            .size_full()
            .bg(c.base)
            .child(footer)
            .child(self_profile_popover(
                &self.popover,
                point(px(6.), h - px(45.)),
                |_, _| {},
            ))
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
    (name, scene, light, (w, h)): (&str, Scene, bool, (f32, f32)),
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
            size(px(100.), px(100.)),
        )
    };
    let opening = cx.update(|cx| {
        theme::install(cx, Palette::Relay, light);
        cx.open_window(options, move |window, cx| {
            window.resize(wanted);
            let root_view: AnyView = match scene {
                Scene::Friends => {
                    let view = cx.new(|cx| {
                        let mut v = FriendsView::new(demo::friends(), window, cx);
                        v.set_tab(FriendsTab::Online, cx);
                        v
                    });
                    view.into()
                }
                Scene::Notifications(tab) => {
                    let view = cx.new(|cx| {
                        let mut v = NotificationsView::new(demo::notifications(), window, cx);
                        v.set_tab(tab, cx);
                        v
                    });
                    view.into()
                }
                Scene::Profile => {
                    let body = cx.new(|cx| ProfileView::new(demo::profile(), window, cx));
                    cx.new(|_| PopoutHost {
                        title: "Profile - Houki",
                        body: body.into(),
                    })
                    .into()
                }
                Scene::SelfDark | Scene::SelfLight => {
                    let popover =
                        cx.new(|cx| SelfProfileView::new(demo::self_profile(), window, cx));
                    cx.new(|_| SelfAnchorHost { popover }).into()
                }
            };
            cx.new(|cx| gpui_component::Root::new(root_view, window, cx))
        })
    });
    let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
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

fn main() {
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
                for scene in SCENES {
                    if !scene.0.contains(&filter) {
                        continue;
                    }
                    if let Err(err) = capture(scene, &out, &mut previous, cx).await {
                        eprintln!("{}: {err}", scene.0);
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
