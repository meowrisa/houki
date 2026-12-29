//! Hidden-window screenshots of the search, thread, forum, and picker views.
//!
//! `cargo run -p aaacord --features shots --example tools_shots`

use aaacord::{
    icons,
    theme::{self, theme},
    tools::{
        AppCommand, CommandChoice, CommandModal, CommandModalDialog, CommandOption,
        CommandOptionBar, CommandOptionType, CreateThreadDialog, ForumPostItem, ForumView,
        ForumViewModel, GifItem, GifPicker, GifPickerModel, GifTab, ModalField, SearchArea,
        SearchHit, SearchView, SearchViewModel, SlashPopup, StagedCommand, StickerPack,
        StickerPicker, StickerPickerModel, ThreadBar, ThreadDrawer, ThreadItem, ThreadListModel,
    },
};
use aaacord_directory::threads::new_snowflake;
use aaacord_types::{Channel, ForumInfo, ForumTag, Post, RoomKind, Sticker, ThreadInfo};
use chrono::{Duration, TimeZone, Utc};
use gpui::{
    App, AppContext as _, AsyncApp, Bounds, Context, Entity, IntoElement, ParentElement as _,
    Render, Styled as _, Window, WindowOptions, div, point, px, size,
};
use std::{path::Path, path::PathBuf, time::Duration as StdDuration};

struct SearchHost(Entity<SearchView>);
impl Render for SearchHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(theme(cx).colors.panel)
            .child(self.0.clone())
    }
}

struct ForumHost(Entity<ForumView>);
impl Render for ForumHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .bg(theme(cx).colors.panel)
            .child(self.0.clone())
    }
}

struct ThreadsHost {
    bar: Entity<ThreadBar>,
    drawer: Entity<ThreadDrawer>,
    dialog: Entity<CreateThreadDialog>,
}
impl Render for ThreadsHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        div()
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .child(self.bar.clone())
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .flex()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .items_center()
                            .justify_center()
                            .p(px(16.))
                            .bg(c.base)
                            .child(self.dialog.clone()),
                    )
                    .child(div().w(px(340.)).h_full().child(self.drawer.clone())),
            )
    }
}

struct PickersHost {
    gifs: Entity<GifPicker>,
    stickers: Entity<StickerPicker>,
}
impl Render for PickersHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        div()
            .size_full()
            .flex()
            .items_start()
            .justify_center()
            .gap(px(16.))
            .p(px(16.))
            .bg(c.panel)
            .child(self.gifs.clone())
            .child(self.stickers.clone())
    }
}

struct CommandsHost {
    popup: Entity<SlashPopup>,
    bar: Entity<CommandOptionBar>,
    modal: Entity<CommandModalDialog>,
}
impl Render for CommandsHost {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        div()
            .flex()
            .flex_col()
            .gap(px(14.))
            .size_full()
            .p(px(16.))
            .bg(c.panel)
            .child(self.bar.clone())
            .child(
                div()
                    .flex_1()
                    .flex()
                    .items_start()
                    .gap(px(18.))
                    .child(self.popup.clone())
                    .child(self.modal.clone()),
            )
    }
}

fn search_model() -> SearchViewModel {
    let at = |h: u32, m: u32| Utc.with_ymd_and_hms(2026, 12, 23, h, m, 0).unwrap();
    let hit =
        |id: &str, group: &str, label: &str, dm: bool, h: u32, m: u32, text: &str| SearchHit {
            room_id: Some(format!("{group}/{label}").into()),
            room_label: label.into(),
            room_group: group.into(),
            dm,
            channel_id: label.into(),
            message_id: id.into(),
            post: Some(Post::new(id, "mika", "Mika", text, at(h, m))),
        };
    SearchViewModel {
        self_id: "me".into(),
        active_channel_label: Some("#pixel-art".into()),
        active_group_name: Some("Nightshift Studio".into()),
        areas: SearchArea::ALL.to_vec(),
        initial_area: SearchArea::LoadedMessages,
        initial_query: "from:Mika".into(),
        loaded: vec![
            hit(
                "1",
                "Nightshift Studio",
                "Lounge",
                false,
                13,
                6,
                "For @user · Notes please read",
            ),
            hit(
                "2",
                "Nightshift Studio",
                "#pixel-art",
                false,
                12,
                55,
                "320 × 144, scaled up with nearest neighbor. All the clouds share one layer.",
            ),
            hit(
                "3",
                "Direct Messages",
                "Mika",
                true,
                12,
                48,
                "Found the color ramp you asked about. It's in the shared palette.",
            ),
            hit(
                "4",
                "Nightshift Studio",
                "#pixel-art",
                false,
                12,
                43,
                "Frame 18. Here's the view from the east platform at 7 pm.",
            ),
            hit(
                "5",
                "Nightshift Studio",
                "#pixel-art",
                false,
                12,
                26,
                "Mostly! I shifted the shadows a little bluer so the lights stand out.",
            ),
            hit(
                "6",
                "Nightshift Studio",
                "#pixel-art",
                false,
                12,
                13,
                "Perfect, I was just about to redo the water.",
            ),
        ],
        page_size: 25,
        ..Default::default()
    }
}

fn forum_model() -> ForumViewModel {
    let now = Utc::now();
    let make_post = |seq: u64,
                     created: i64,
                     active: i64,
                     name: &str,
                     author: &str,
                     preview: &str,
                     tags: &[&str],
                     replies: u32,
                     unread: u32,
                     pinned: bool,
                     archived: bool,
                     locked: bool,
                     tint: Option<u32>,
                     mlabel: Option<&str>| {
        let mut ch = Channel::new(
            new_snowflake(now - Duration::minutes(created), seq),
            name,
            RoomKind::Thread,
        );
        ch.last_id = Some(new_snowflake(now - Duration::minutes(active), seq + 50).into());
        ch.thread = Some(ThreadInfo {
            message_count: replies,
            archived,
            locked,
            applied_tags: tags.iter().map(|t| (*t).into()).collect(),
            ..Default::default()
        });
        ForumPostItem {
            channel: ch,
            author: author.into(),
            preview: preview.into(),
            unread,
            loaded_messages: replies as usize + 1,
            pinned,
            media_tint: tint,
            media_label: mlabel.map(str::to_owned),
        }
    };
    ForumViewModel {
        room_id: "forum-showcase".into(),
        room_name: "showcase".into(),
        topic: "Share pixel art, palettes, and engine notes".into(),
        is_media: true,
        can_post: true,
        forum: ForumInfo {
            tags: vec![
                ForumTag {
                    id: "t-art".into(),
                    name: "Pixel Art".into(),
                    emoji_name: "🎨".into(),
                    ..Default::default()
                },
                ForumTag {
                    id: "t-palette".into(),
                    name: "Palette".into(),
                    emoji_name: "🌈".into(),
                    ..Default::default()
                },
                ForumTag {
                    id: "t-audio".into(),
                    name: "Audio".into(),
                    emoji_name: "🎵".into(),
                    ..Default::default()
                },
            ],
            ..Default::default()
        },
        posts: vec![
            make_post(
                1,
                240,
                120,
                "Submission guidelines & sprite rules",
                "Nico",
                "Please include canvas dimensions and palette count.",
                &["t-art"],
                4,
                0,
                true,
                false,
                true,
                Some(0x3a4659),
                Some("GUIDE"),
            ),
            make_post(
                2,
                90,
                5,
                "East platform, frame 18 dusk pass",
                "Mika",
                "Shifted the shadows cooler so the warm station lamps pop.",
                &["t-art", "t-palette"],
                18,
                2,
                false,
                false,
                false,
                Some(0x463a5f),
                Some("320×144"),
            ),
            make_post(
                3,
                180,
                40,
                "Rain loop synth stems",
                "Rowan",
                "Three layered stems with soft low-pass filtering.",
                &["t-audio"],
                9,
                0,
                false,
                false,
                false,
                Some(0x2f4f4d),
                Some("WAV 48k"),
            ),
            make_post(
                4,
                900,
                720,
                "2025 winter palette archive",
                "Tess",
                "Finalized 32-color ramp exported for Aseprite.",
                &["t-palette"],
                27,
                0,
                false,
                true,
                false,
                Some(0x4f4338),
                Some("32 COL"),
            ),
        ],
    }
}

fn threads_model() -> ThreadListModel {
    let now = Utc::now();
    let item = |seq: u64,
                mins: i64,
                name: &str,
                author: &str,
                preview: &str,
                ann: bool,
                priv_t: bool,
                arch: bool,
                lock: bool,
                joined: bool,
                unread: u32,
                replies: u32| {
        let mut ch = Channel::new(
            new_snowflake(now - Duration::minutes(mins), seq),
            name,
            RoomKind::Thread,
        );
        ch.parent_id = Some("ann-1".into());
        ch.last_id = Some(new_snowflake(now - Duration::minutes(mins), seq + 40).into());
        ch.thread = Some(ThreadInfo {
            announcement: ann,
            private: priv_t,
            archived: arch,
            locked: lock,
            joined,
            message_count: replies,
            auto_archive_minutes: 1440,
            ..Default::default()
        });
        ThreadItem {
            channel: ch,
            parent_name: "announcements".into(),
            author: author.into(),
            preview: preview.into(),
            unread,
            loaded_messages: replies as usize + 1,
        }
    };
    let current = item(
        1,
        3,
        "Release 0.11 patch notes",
        "Mika",
        "Audio mixer latency improvements",
        true,
        false,
        false,
        false,
        false,
        4,
        14,
    );
    ThreadListModel {
        parent_id: "ann-1".into(),
        parent_name: "announcements".into(),
        is_forum: false,
        can_create: true,
        can_create_private: true,
        current_thread: Some(current.clone()),
        threads: vec![
            current,
            item(
                2,
                18,
                "Bug triage (internal)",
                "Rowan",
                "Tracking window resize edge cases",
                false,
                true,
                false,
                false,
                true,
                1,
                7,
            ),
            item(
                3,
                55,
                "Icon feedback",
                "Tess",
                "Testing crisp 1px vector strokes",
                false,
                false,
                false,
                false,
                false,
                0,
                22,
            ),
            item(
                4,
                300,
                "Release 0.10 launch",
                "Nico",
                "Thanks everyone for testing!",
                true,
                false,
                true,
                true,
                true,
                0,
                41,
            ),
        ],
    }
}

fn gif_model() -> GifPickerModel {
    GifPickerModel {
        remote: false,
        known: Vec::new(),
        trending: vec![
            GifItem {
                id: "g1".into(),
                title: "Dusk train loop".into(),
                tags: vec!["train".into()],
                width: 320,
                height: 180,
                accent_color: 0x3f4e73,
                url: "".into(),
                preview: "".into(),
            },
            GifItem {
                id: "g2".into(),
                title: "Pixel campfire".into(),
                tags: vec!["fire".into()],
                width: 256,
                height: 192,
                accent_color: 0x6b433a,
                url: "".into(),
                preview: "".into(),
            },
            GifItem {
                id: "g3".into(),
                title: "Cat typing fast".into(),
                tags: vec!["cat".into()],
                width: 240,
                height: 240,
                accent_color: 0x513f68,
                url: "".into(),
                preview: "".into(),
            },
            GifItem {
                id: "g4".into(),
                title: "Rain on glass".into(),
                tags: vec!["rain".into()],
                width: 480,
                height: 270,
                accent_color: 0x2f525c,
                url: "".into(),
                preview: "".into(),
            },
            GifItem {
                id: "g5".into(),
                title: "Neon skyline".into(),
                tags: vec!["city".into()],
                width: 360,
                height: 202,
                accent_color: 0x453b61,
                url: "".into(),
                preview: "".into(),
            },
            GifItem {
                id: "g6".into(),
                title: "Thumbs up nod".into(),
                tags: vec!["yes".into()],
                width: 220,
                height: 220,
                accent_color: 0x385749,
                url: "".into(),
                preview: "".into(),
            },
        ],
        favorites: vec!["g1".into(), "g4".into()],
        recent_searches: vec!["pixel".into(), "rain".into(), "cat".into()],
        initial_tab: GifTab::Trending,
    }
}

fn sticker_model() -> StickerPickerModel {
    let s = |id: &str, name: &str, pack: &str, pack_id: &str, format: i32, local: &str| Sticker {
        id: id.into(),
        name: name.into(),
        pack: pack.into(),
        pack_id: pack_id.into(),
        tags: vec![name.to_lowercase().into()],
        format,
        local_path: local.into(),
    };
    StickerPickerModel {
        packs: vec![
            StickerPack {
                id: "std-1".into(),
                name: "Standard Pack".into(),
                is_server: false,
                stickers: vec![
                    s("101", "Wave", "Standard Pack", "std-1", 1, ""),
                    s("102", "GG", "Standard Pack", "std-1", 3, ""),
                    s("103", "Sparkle", "Standard Pack", "std-1", 4, ""),
                    s("104", "Tea", "Standard Pack", "std-1", 2, ""),
                ],
            },
            StickerPack {
                id: "srv-1".into(),
                name: "Nightshift".into(),
                is_server: true,
                stickers: vec![
                    s("201", "Train", "Nightshift", "srv-1", 1, ""),
                    s("202", "Lamp", "Nightshift", "srv-1", 1, ""),
                    s("203", "Shrug", "Nightshift", "srv-1", 4, ""),
                    s("204", "Ship It", "Nightshift", "srv-1", 3, ""),
                ],
            },
        ],
        custom: vec![s(
            "c1",
            "Dusk",
            "Custom",
            "custom",
            1,
            "C:\\local\\dusk.png",
        )],
        favorites: vec!["discord:201".into(), "discord:102".into()],
    }
}

fn sample_commands() -> (Vec<AppCommand>, StagedCommand, CommandModal) {
    let mut format =
        CommandOption::simple(CommandOptionType::String, "format", "Output format", true);
    format.choices = vec![
        CommandChoice {
            name: "PNG sheet".into(),
            value: "png".into(),
        },
        CommandChoice {
            name: "JSON atlas".into(),
            value: "json".into(),
        },
    ];
    let mut scale =
        CommandOption::simple(CommandOptionType::Integer, "scale", "Scale factor", false);
    scale.min_value = Some(1.0);
    scale.max_value = Some(8.0);
    let mut preset =
        CommandOption::simple(CommandOptionType::String, "preset", "Named preset", false);
    preset.autocomplete = true;
    let export = AppCommand {
        id: "cmd-export".into(),
        app_id: "app-pixel".into(),
        app_name: "PixelBot".into(),
        is_server: true,
        name: "export".into(),
        description: "Export sprite sheet or atlas".into(),
        version: "1".into(),
        options: vec![
            format,
            scale,
            CommandOption::simple(CommandOptionType::Boolean, "grid", "Include grid", false),
            CommandOption::simple(CommandOptionType::User, "author", "Filter author", false),
            preset,
        ],
        contexts: vec![0],
    };
    let palette = AppCommand {
        id: "cmd-palette".into(),
        app_id: "app-pixel".into(),
        app_name: "PixelBot".into(),
        is_server: true,
        name: "palette".into(),
        description: "Inspect or swap color ramps".into(),
        version: "1".into(),
        options: vec![CommandOption::simple(
            CommandOptionType::Channel,
            "channel",
            "Target channel",
            false,
        )],
        contexts: vec![0],
    };
    let remind = AppCommand {
        id: "cmd-remind".into(),
        app_id: "app-util".into(),
        app_name: "Nightshift".into(),
        is_server: false,
        name: "remind".into(),
        description: "Set a channel reminder".into(),
        version: "1".into(),
        options: vec![CommandOption::simple(
            CommandOptionType::Role,
            "ping",
            "Role to notify",
            false,
        )],
        contexts: vec![0, 1],
    };
    let mut staged = StagedCommand::new(export.clone(), Vec::new());
    let _ = staged.set_option_raw("format", "png");
    let _ = staged.set_option_raw("grid", "true");
    let modal = CommandModal {
        id: "modal-1".into(),
        custom_id: "feedback".into(),
        title: "Submit build feedback".into(),
        fields: vec![
            ModalField {
                custom_id: "summary".into(),
                label: "Summary".into(),
                description: "Short one-line description".into(),
                placeholder: "e.g. Crisp font rendering".into(),
                value: "Dark mode tool panels".into(),
                multiline: false,
                required: true,
                min_length: 3,
                max_length: 80,
                labelled: false,
            },
            ModalField {
                custom_id: "details".into(),
                label: "Details".into(),
                description: "Steps to reproduce or suggestions".into(),
                placeholder: "Describe what you noticed…".into(),
                value: "All announcement threads now show an explicit badge.".into(),
                multiline: true,
                required: false,
                min_length: 0,
                max_length: 500,
                labelled: false,
            },
        ],
        ..CommandModal::default()
    };
    (vec![export, palette, remind], staged, modal)
}

async fn settle(window: gpui::AnyWindowHandle, cx: &mut AsyncApp) {
    for _ in 0..4 {
        cx.background_executor()
            .timer(StdDuration::from_millis(60))
            .await;
        let _ = window.update(cx, |_, window, cx| {
            window.refresh();
            window.draw(cx).clear(cx);
        });
    }
}

async fn save_shot<V: Render + 'static>(
    name: &str,
    w: f32,
    h: f32,
    out: &Path,
    cx: &mut AsyncApp,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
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
        theme::install(cx, theme::Palette::Relay, false);
        cx.open_window(options, move |window, cx| {
            window.resize(wanted);
            let view = build(window, cx);
            cx.new(|cx| gpui_component::Root::new(view, window, cx))
        })
    });
    let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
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

fn main() {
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
                let shots = [
                    save_shot("tools-search-dark.png", 646., 490., &out, cx, |w, cx| {
                        let v = cx.new(|cx| SearchView::new(search_model(), w, cx));
                        cx.new(|_| SearchHost(v))
                    })
                    .await,
                    save_shot("tools-forum-dark.png", 900., 680., &out, cx, |w, cx| {
                        let v = cx.new(|cx| {
                            let mut f = ForumView::new(forum_model(), w, cx);
                            f.set_composer_open(true, cx);
                            f
                        });
                        cx.new(|_| ForumHost(v))
                    })
                    .await,
                    save_shot("tools-threads-dark.png", 840., 560., &out, cx, |w, cx| {
                        let model = threads_model();
                        let bar = cx.new(|_| ThreadBar::new(model.clone()));
                        let drawer = cx.new(|cx| ThreadDrawer::new(model, w, cx));
                        let dialog = cx.new(|cx| {
                            CreateThreadDialog::new(
                                "New thread",
                                "Release checklist",
                                false,
                                true,
                                w,
                                cx,
                            )
                        });
                        cx.new(|_| ThreadsHost {
                            bar,
                            drawer,
                            dialog,
                        })
                    })
                    .await,
                    save_shot("tools-pickers-dark.png", 980., 430., &out, cx, |w, cx| {
                        let gifs = cx.new(|cx| GifPicker::new(gif_model(), w, cx));
                        let stickers = cx.new(|cx| StickerPicker::new(sticker_model(), w, cx));
                        cx.new(|_| PickersHost { gifs, stickers })
                    })
                    .await,
                    save_shot("tools-commands-dark.png", 900., 430., &out, cx, |w, cx| {
                        let (cmds, staged, modal) = sample_commands();
                        let popup = cx.new(|_| SlashPopup::new(cmds, false, ""));
                        let bar = cx.new(|_| CommandOptionBar::new(staged));
                        let modal = cx.new(|cx| CommandModalDialog::new(modal, w, cx));
                        cx.new(|_| CommandsHost { popup, bar, modal })
                    })
                    .await,
                ];
                for res in shots {
                    if let Err(err) = res {
                        eprintln!("tools_shots error: {err}");
                    }
                }
                cx.update(|cx| cx.quit());
            })
            .detach();
        });
}
