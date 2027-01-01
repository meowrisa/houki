//! Screenshots of the conversation view, drawn in windows that are never shown.
//!
//! `cargo run -p aaacord --features shots --example messages_shots [name-filter]`

use aaacord::{
    icons,
    messages::Conversation,
    store::{MessageChange, Store, StoreEvent},
    theme::{self, theme},
};
use aaacord_state::Settings;
use aaacord_types::{
    Attachment, Component, ComponentOption, Embed, EmbedField, Media, Post, Reaction, Role, Sticker,
};
use chrono::{Duration as Ago, Utc};
use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Window, WindowOptions, div, point, px, size,
};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
    time::Duration,
};

const ROOM: &str = "studio/pixel-art";

#[derive(Clone, Copy, PartialEq)]
enum Scene {
    Relay,
    Rich,
    Markdown,
    Hidden,
    Revealed,
    Embeds,
    Attachments,
    Components,
    Deleted,
    ContextMenu,
}

type SceneSpec = (&'static str, Scene, (f32, f32), &'static [bool]);

/// Name, scene, size and the themes to draw.
const SCENES: [SceneSpec; 10] = [
    (
        "context-menu",
        Scene::ContextMenu,
        (520., 460.),
        &[false, true],
    ),
    ("relay", Scene::Relay, (800., 538.), &[false]),
    ("rich", Scene::Rich, (580., 300.), &[false, true]),
    ("markdown", Scene::Markdown, (620., 760.), &[false, true]),
    ("spoilers-hidden", Scene::Hidden, (620., 640.), &[false]),
    (
        "spoilers-revealed",
        Scene::Revealed,
        (620., 1150.),
        &[false],
    ),
    ("embeds", Scene::Embeds, (620., 820.), &[false, true]),
    (
        "attachments",
        Scene::Attachments,
        (620., 1100.),
        &[false, true],
    ),
    (
        "components",
        Scene::Components,
        (620., 700.),
        &[false, true],
    ),
    (
        "deleted-edited",
        Scene::Deleted,
        (580., 420.),
        &[true, false],
    ),
];

struct Host {
    view: Entity<Conversation>,
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        div()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink)
            .child(self.view.clone())
    }
}

fn post(id: u32, author: &str, minutes: i64, text: &str) -> Post {
    let user = if author == "You" { "demo" } else { author };
    let mut post = Post::new(
        format!("{id}"),
        user,
        author,
        text,
        Utc::now() - Ago::minutes(minutes),
    );
    post.synthetic = true;
    post
}

fn reaction(name: &str, count: u32, mine: bool) -> Reaction {
    Reaction {
        name: name.into(),
        id: None,
        animated: false,
        count,
        mine,
    }
}

fn media(url: &str, width: u32, height: u32) -> Media {
    Media {
        url: url.into(),
        width,
        height,
        ..Default::default()
    }
}

fn attachment(name: &str, url: &Path, width: u32, height: u32) -> Attachment {
    let kind = if name.ends_with(".png") {
        "image/png"
    } else if name.ends_with(".mp4") {
        "video/mp4"
    } else {
        "application/octet-stream"
    };
    Attachment {
        id: name.into(),
        name: name.into(),
        url: url.to_string_lossy().as_ref().into(),
        content_type: kind.into(),
        size: 48 * 1024,
        width,
        height,
        ..Default::default()
    }
}

fn button(style: i32, text: &str, url: &str) -> Component {
    Component {
        kind: 2,
        style,
        text: text.into(),
        url: url.into(),
        custom_id: text.into(),
        ..Default::default()
    }
}

fn text(content: &str) -> Component {
    Component {
        kind: 10,
        text: content.into(),
        ..Default::default()
    }
}

fn row(children: Vec<Component>) -> Component {
    Component {
        kind: 1,
        children,
        ..Default::default()
    }
}

/// Sample lounge conversation with rich formatting and deleted messages.
fn lounge(deleted: bool) -> Vec<Post> {
    let first = post(
        1,
        "Rowan",
        32,
        "This is a local conversation. Try sending a message or opening another tab.",
    );
    let mut notes = post(
        2,
        "You",
        2,
        "**Build notes**    `relay.exe`   ·   ||spoiler||\n```cs\nvar level = 100;\n```",
    );
    notes.edited = true;
    notes.pinned = true;
    let mut draft = post(3, "You", 2, "unsent draft");
    draft.reply_to = Some("2".into());
    draft.quote = Some(if deleted {
        "Original message deleted".into()
    } else {
        "You   Contains a spoiler".into()
    });
    draft.attachments = vec![Attachment {
        name: "clipboard.png".into(),
        size: 2,
        ..Default::default()
    }];
    let mut notice = post(
        4,
        "Mika",
        2,
        "For <@123> · [Notes](https://example.org) **please read**",
    );
    notice.mentions = vec![("123".into(), "Tess".into())];
    notice.embeds = vec![Embed {
        kind: "rich".into(),
        title: "Build changelog".into(),
        body: "New microphone controls and direct share presets.".into(),
        url: "https://example.org".into(),
        provider: "Release notes".into(),
        ..Default::default()
    }];
    notice.reactions = vec![reaction("🎉", 4, true)];
    if deleted {
        notice.text = "New revision".into();
        notice.deleted = true;
    }
    vec![first, notes, draft, notice]
}

fn markdown() -> Vec<Post> {
    let mut all = post(
        1,
        "Mika",
        40,
        "# Release checklist\n## Audio\n### Small heading\n-# subtext under the heading\n\
         **bold** *italic* __underline__ ~~struck~~ ***both*** `inline code`\n\
         > quoted line one\n> quoted line two\n\
         - first item\n  - nested item\n1. numbered\n2. next\n\
         ```rs\nfn dusk(frame: u32) -> bool {\n    frame == 18\n}\n```",
    );
    all.reactions = vec![reaction("✨", 2, false), reaction("💜", 1, true)];
    let mut mentions = post(
        2,
        "nico",
        30,
        "<@123> <@&456> <#999> @everyone @here\n\
         [masked link](https://example.invalid/a) and https://example.invalid/bare\n\
         <:pixelcat:123456789012345678> inline 🌅 🎨 👨‍👩‍👧 🏳️‍🌈 1️⃣\n\
         <t:1798070400:F> · <t:1798070400:d> · <t:1798070400:R>",
    );
    mentions.mentions = vec![("123".into(), "Tess".into())];
    let jumbo = post(3, "Tess", 20, "🔥 💜 ✨ 🌅");
    let mut edited = post(
        4,
        "Rowan",
        10,
        "A long line that has to wrap across the width of the window, with a ||hidden phrase \
         that also wraps|| in the middle of it and then carries on for a while longer.",
    );
    edited.edited = true;
    edited.pinned = true;
    let mut join = post(5, "Rowan", 5, "Rowan joined the server.");
    join.kind = 7;
    vec![all, mentions, jumbo, edited, join]
}

fn spoilers(picture: &Path) -> Vec<Post> {
    let mut words = post(
        1,
        "Mika",
        40,
        "The ending is ||everyone takes the train home||.",
    );
    words.reactions = vec![reaction("👀", 3, false)];
    let mut file = post(2, "Tess", 30, "final frame, careful");
    file.attachments = vec![attachment("SPOILER_last-frame.png", picture, 320, 144)];
    let gif = post(
        3,
        "nico",
        20,
        "||https://media.tenor.com/abc/plot-twist.gif||",
    );
    let mut link = post(4, "Rowan", 10, "||https://example.invalid/walkthrough||");
    link.embeds = vec![Embed {
        kind: "article".into(),
        title: "Walkthrough: the last station".into(),
        body: "Everything that happens after frame 18.".into(),
        url: "https://example.invalid/walkthrough".into(),
        ..Default::default()
    }];
    let mut app = post(5, "PixelBot", 5, "");
    app.bot = true;
    app.flags = Post::FLAG_COMPONENTS_V2;
    app.components = vec![Component {
        kind: 17,
        spoiler: true,
        children: vec![text("Secret platform: **East, 7 pm**")],
        ..Default::default()
    }];
    let mut reply = post(6, "Mika", 2, "no spoilers in replies either");
    reply.reply_to = Some("2".into());
    reply.quote = Some("Tess   SPOILER_last-frame.png".into());
    vec![words, file, gif, link, app, reply]
}

fn embeds(picture: &Path) -> Vec<Post> {
    let thumb = picture.to_string_lossy().to_string();
    let mut card = post(1, "Mika", 50, "The notes are up.");
    card.embeds = vec![Embed {
        kind: "rich".into(),
        color: Some(0x57_9a_cb),
        provider: "Nightshift Studio".into(),
        author: "Mika".into(),
        title: "East platform, frame 18".into(),
        url: "https://example.invalid/frame-18".into(),
        body: "Dusk starts here. **Lights** flicker on and the water turns `#43395f`.".into(),
        thumbnail: Some(media(&thumb, 160, 72)),
        fields: vec![
            EmbedField {
                name: "Palette".into(),
                value: "32 colors".into(),
                inline: true,
            },
            EmbedField {
                name: "Size".into(),
                value: "320 × 144".into(),
                inline: true,
            },
            EmbedField {
                name: "Notes".into(),
                value: "Clouds share one layer.".into(),
                inline: false,
            },
        ],
        footer: "Build 204".into(),
        timestamp: Some(Utc::now()),
        ..Default::default()
    }];
    let mut shot = post(2, "Tess", 40, "https://example.invalid/shot.png");
    shot.embeds = vec![Embed {
        kind: "image".into(),
        url: "https://example.invalid/shot.png".into(),
        thumbnail: Some(media(&thumb, 320, 144)),
        ..Default::default()
    }];
    let mut watch = post(3, "nico", 30, "trailer https://video.example.invalid/w/1");
    watch.embeds = vec![Embed {
        kind: "video".into(),
        provider: "Video example".into(),
        title: "Trailer".into(),
        url: "https://video.example.invalid/w/1".into(),
        ..Default::default()
    }];
    vec![card, shot, watch]
}

fn attachments(picture: &Path) -> Vec<Post> {
    let gif = post(4, "Rowan", 20, "https://media.tenor.com/abc/train.gif");
    let mut files = post(5, "Mika", 10, "everything from today");
    files.attachments = vec![
        attachment("east-platform.png", picture, 320, 144),
        attachment("walk-cycle.mp4", Path::new(""), 640, 360),
        attachment("palette.aseprite", Path::new(""), 0, 0),
    ];
    let mut sticker = post(6, "Tess", 5, "");
    sticker.stickers = vec![
        Sticker {
            id: "1".into(),
            name: "Wave".into(),
            format: 1,
            ..Default::default()
        },
        Sticker {
            id: "2".into(),
            name: "Spin".into(),
            format: 3,
            ..Default::default()
        },
    ];
    vec![gif, files, sticker]
}

fn components(picture: &Path) -> Vec<Post> {
    let local = picture.to_string_lossy().to_string();
    let mut poll = post(1, "PixelBot", 20, "Which dusk palette ships on Friday?");
    poll.bot = true;
    poll.interaction_name = "poll".into();
    poll.interaction_user = "Mika".into();
    let mut off = button(2, "Closed", "");
    off.disabled = true;
    poll.components = vec![
        row(vec![
            button(1, "Warm", ""),
            button(3, "Cool", ""),
            button(4, "Neither", ""),
            off,
            button(5, "Preview", "https://example.invalid/preview"),
        ]),
        row(vec![Component {
            kind: 3,
            placeholder: "Pick a frame".into(),
            custom_id: "frame".into(),
            options: vec![ComponentOption {
                label: "Frame 18".into(),
                value: "18".into(),
                ..Default::default()
            }],
            ..Default::default()
        }]),
    ];
    let mut card = post(2, "PixelBot", 10, "");
    card.bot = true;
    card.ephemeral_flags();
    card.components = vec![Component {
        kind: 17,
        color: Some(0x65_be_b2),
        children: vec![
            Component {
                kind: 9,
                children: vec![
                    text("## Build 204"),
                    text("Ready for the handheld. See the **changelog**."),
                ],
                accessory: Some(Box::new(Component {
                    kind: 11,
                    media: Some(media(&local, 320, 144)),
                    ..Default::default()
                })),
                ..Default::default()
            },
            Component {
                kind: 14,
                divider: true,
                spacing: 1,
                ..Default::default()
            },
            Component {
                kind: 12,
                children: vec![Component {
                    kind: 11,
                    media: Some(media(&local, 320, 144)),
                    ..Default::default()
                }],
                ..Default::default()
            },
            row(vec![button(2, "Install", "")]),
        ],
        ..Default::default()
    }];
    vec![poll, card]
}

trait Ephemeral {
    fn ephemeral_flags(&mut self);
}

impl Ephemeral for Post {
    fn ephemeral_flags(&mut self) {
        self.flags |= Post::FLAG_COMPONENTS_V2 | 64;
    }
}

fn fill(store: &Entity<Store>, posts: Vec<Post>, cx: &mut App) {
    store.update(cx, |store, cx| {
        store.edit([], cx, |space, _| {
            if let Some(group) = space.group_mut("studio") {
                group.roles.push(Role {
                    id: "456".into(),
                    name: "Artist".into(),
                    ..Default::default()
                });
            }
            if let Some(room) = space.room_mut(ROOM) {
                room.messages.clear();
                for post in posts {
                    room.add(post);
                }
            }
        })
    });
}

fn prepare(store: &Entity<Store>, scene: Scene, picture: &Path, cx: &mut App) {
    let posts = match scene {
        Scene::Relay => return,
        Scene::ContextMenu | Scene::Rich => lounge(false),
        Scene::Markdown => markdown(),
        Scene::Hidden | Scene::Revealed => spoilers(picture),
        Scene::Embeds => embeds(picture),
        Scene::Attachments => attachments(picture),
        Scene::Components => components(picture),
        Scene::Deleted => lounge(true),
    };
    fill(store, posts, cx);
}

/// What needs the rows measured first.
fn arrange(scene: Scene, view: &Entity<Conversation>, store: &Entity<Store>, cx: &mut App) {
    let list = view.read(cx).list().clone();
    match scene {
        Scene::Revealed => list.update(cx, |list, cx| list.reveal_visible(cx)),
        Scene::Rich => {
            // A newer message arrives while the reader is one line up.
            list.update(cx, |list, cx| list.scroll_by(px(-24.), cx));
            store.update(cx, |store, cx| {
                let event = StoreEvent::Messages {
                    room: ROOM.into(),
                    change: MessageChange::Added("9".into()),
                };
                store.edit([event], cx, |space, _| {
                    if let Some(room) = space.room_mut(ROOM) {
                        room.add(post(9, "Rowan", 0, "One more thing."));
                    }
                })
            });
        }
        _ => {}
    }
}

async fn settle(window: gpui::AnyWindowHandle, cx: &mut AsyncApp) {
    for _ in 0..5 {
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
    scene: Scene,
    dimensions: (f32, f32),
    light: bool,
    picture: &Path,
    out: &Path,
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
        let mut settings = Settings {
            light,
            reveal_all_spoilers: scene == Scene::Revealed,
            ..Default::default()
        };
        if scene == Scene::ContextMenu {
            settings.emoji_usage.extend(
                [
                    ("🐱", 12),
                    ("😭", 10),
                    ("👀", 8),
                    ("💜", 6),
                    ("🔥", 5),
                    ("✅", 4),
                    ("✨", 3),
                    ("👍", 2),
                ]
                .map(|(token, count)| (token.to_owned(), count)),
            );
        }
        let store = cx.new(|_| Store::demo(settings, None));
        prepare(&store, scene, picture, cx);
        cx.open_window(options, move |window, cx| {
            window.resize(wanted);
            let view = cx.new(|cx| Conversation::new(store.clone(), ROOM.into(), window, cx));
            *keep.borrow_mut() = Some((view.clone(), store.clone()));
            let host = cx.new(|_| Host { view });
            cx.new(|cx| gpui_component::Root::new(host, window, cx))
        })
    });
    let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
    let (view, store) = built.borrow_mut().take().ok_or("nothing was built")?;
    settle(window, cx).await;
    window
        .update(cx, |_, window, cx| {
            arrange(scene, &view, &store, cx);
            if scene == Scene::ContextMenu {
                view.update(cx, |view, cx| {
                    view.open_menu_for("4", point(px(170.), px(56.)), window, cx)
                });
            }
        })
        .map_err(|e| e.to_string())?;
    settle(window, cx).await;
    let image = window
        .update(cx, |_, window, _| window.render_to_image())
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let path = out.join(format!(
        "messages-{name}-{}.png",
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
                    std::env::temp_dir().join(format!("aaacord-messages-{}", std::process::id()));
                let _ = std::fs::create_dir_all(&dir);
                let _ = std::fs::create_dir_all(&out);
                let picture = dir.join("east-platform.png");
                // A dusk gradient stands in for a downloaded picture.
                let _ = image::RgbaImage::from_fn(320, 144, |x, y| {
                    let (x, y) = ((x * 255 / 320) as u8, y as u8);
                    image::Rgba([120 + y / 2, 80 + x / 4, 160 - y / 2, 255])
                })
                .save(&picture);
                for (name, scene, dimensions, themes) in SCENES {
                    if !name.contains(&filter) {
                        continue;
                    }
                    for &light in themes {
                        if let Err(problem) =
                            capture(name, scene, dimensions, light, &picture, &out, cx).await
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
