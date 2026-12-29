//! Screenshots of the composer, emoji picker and member pane, drawn in windows
//! that are never shown.
//!
//! `cargo run -p aaacord --features shots --example lane_shots [name-filter]`

use aaacord::{
    composer::Composer,
    icons,
    members::Members,
    store::{Store, StoreEvent},
    theme::{self, theme},
};
use aaacord_state::Settings;
use gpui::{
    AnyView, App, AppContext as _, AsyncApp, Bounds, Context, Entity, IntoElement, Keystroke,
    ParentElement as _, Render, Styled as _, Window, WindowOptions, div, point, px, size,
};
use std::{cell::RefCell, path::PathBuf, rc::Rc, time::Duration};

const ART: &str = "studio/pixel-art";

#[derive(Clone, Copy, PartialEq)]
enum Scene {
    Idle,
    Banner,
    Edit,
    Mentions,
    EmojiNames,
    Picker,
    Members,
    Minimal,
}

const SCENES: [(&str, Scene, (f32, f32)); 8] = [
    ("composer-idle", Scene::Idle, (800., 120.)),
    ("composer-reply-files", Scene::Banner, (800., 200.)),
    ("composer-edit", Scene::Edit, (800., 140.)),
    ("composer-mentions", Scene::Mentions, (800., 320.)),
    ("composer-emoji-names", Scene::EmojiNames, (800., 380.)),
    ("emoji-picker", Scene::Picker, (800., 420.)),
    ("members-channel", Scene::Members, (800., 568.)),
    ("members-minimal", Scene::Minimal, (800., 346.)),
];

/// The view under test: the composer at the bottom, or the pane at the right.
struct Host {
    view: AnyView,
    pane: bool,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let host = div().size_full().flex().bg(c.base).text_color(c.ink);
        if self.pane {
            host.justify_end().child(self.view.clone())
        } else {
            host.flex_col().justify_end().child(self.view.clone())
        }
    }
}

enum Under {
    Composer(Entity<Composer>),
    Members,
}

fn settings(scene: Scene) -> Settings {
    Settings {
        silent_messages: scene == Scene::Banner,
        minimal_members: scene == Scene::Minimal,
        round_avatars: scene == Scene::Members,
        ..Default::default()
    }
}

fn prepare(store: &Entity<Store>, scene: Scene, cx: &mut App) {
    store.update(cx, |store, cx| {
        store.edit(
            [StoreEvent::Tabs, StoreEvent::Composer(ART.into())],
            cx,
            |space, layout| {
                if matches!(scene, Scene::Members | Scene::Minimal) {
                    space.open("studio/lounge", layout);
                    return;
                }
                space.open(ART, layout);
                let Some(room) = space.room_mut(ART) else {
                    return;
                };
                match scene {
                    Scene::Banner => {
                        room.reply = room.messages.first().cloned();
                        room.silent = true;
                    }
                    Scene::Edit => {
                        if let Some(post) = room.messages.first().cloned() {
                            room.begin_edit(post);
                        }
                    }
                    _ => {}
                }
            },
        );
    });
}

fn arrange(scene: Scene, under: &Under, files: &[PathBuf], window: &mut Window, cx: &mut App) {
    let Under::Composer(composer) = under else {
        return;
    };
    composer.update(cx, |composer, cx| {
        composer.focus(window, cx);
        match scene {
            Scene::Banner => composer.stage_paths(files.to_vec(), window, cx),
            Scene::Mentions => composer.insert("Can you check this, @", window, cx),
            Scene::EmojiNames => composer.insert("Looks great :spark", window, cx),
            Scene::Picker => composer.toggle_picker(window, cx),
            _ => {}
        }
    });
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
    (name, scene, dimensions): (&str, Scene, (f32, f32)),
    light: bool,
    files: &[PathBuf],
    out: &std::path::Path,
    previous: &mut Option<gpui::AnyWindowHandle>,
    cx: &mut AsyncApp,
) -> Result<(), String> {
    let wanted = size(px(dimensions.0), px(dimensions.1));
    let options = WindowOptions {
        show: false,
        focus: false,
        ..aaacord::frame::window_options(
            "Houki",
            Bounds::new(point(px(0.), px(0.)), wanted),
            size(px(100.), px(100.)),
        )
    };
    let built = Rc::new(RefCell::new(None));
    let keep = built.clone();
    let opening = cx.update(|cx| {
        theme::install(cx, Default::default(), light);
        let store = cx.new(|_| Store::demo(settings(scene), None));
        prepare(&store, scene, cx);
        cx.open_window(options, move |window, cx| {
            window.resize(wanted);
            let (view, pane) = if matches!(scene, Scene::Members | Scene::Minimal) {
                let members = cx.new(|cx| Members::new(store.clone(), window, cx));
                *keep.borrow_mut() = Some(Under::Members);
                (AnyView::from(members), true)
            } else {
                let composer = cx.new(|cx| Composer::new(store.clone(), ART.into(), window, cx));
                *keep.borrow_mut() = Some(Under::Composer(composer.clone()));
                (AnyView::from(composer), false)
            };
            let host = cx.new(|_| Host { view, pane });
            cx.new(|cx| gpui_component::Root::new(host, window, cx))
        })
    });
    let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
    // Close the previous window only after the next exists so GPUI doesn't quit on zero windows.
    if let Some(old) = previous.replace(window) {
        let _ = old.update(cx, |_, window, _| window.remove_window());
    }
    let under = built.borrow_mut().take().ok_or("nothing was built")?;
    settle(window, cx).await;
    window
        .update(cx, |_, window, cx| {
            arrange(scene, &under, files, window, cx)
        })
        .map_err(|e| e.to_string())?;
    settle(window, cx).await;
    if scene == Scene::Picker {
        // Arrow once, to show the keyboard selection.
        let _ = window.update(cx, |_, window, cx| {
            if let Ok(key) = Keystroke::parse("down") {
                window.dispatch_keystroke(key, cx);
            }
        });
        settle(window, cx).await;
    }
    let image = window
        .update(cx, |_, window, _| window.render_to_image())
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let path = out.join(format!(
        "{name}-{}.png",
        if light { "light" } else { "dark" }
    ));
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
            aaacord::init(cx, Default::default(), false);
            cx.spawn(async move |cx| {
                let dir =
                    std::env::temp_dir().join(format!("aaacord-shots-{}", std::process::id()));
                let files = vec![dir.join("east-platform.png"), dir.join("frame-notes.txt")];
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::write(&files[0], vec![0; 48 * 1024]);
                let _ = std::fs::write(&files[1], b"dusk is frame 18");
                let _ = std::fs::create_dir_all(&out);
                let mut previous = None;
                for (name, scene, dimensions) in SCENES {
                    if !name.contains(&filter) {
                        continue;
                    }
                    for light in [false, true] {
                        if let Err(problem) = capture(
                            (name, scene, dimensions),
                            light,
                            &files,
                            &out,
                            &mut previous,
                            cx,
                        )
                        .await
                        {
                            eprintln!("{name}: {problem}");
                        }
                    }
                }
                let _ = std::fs::remove_dir_all(&dir);
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
