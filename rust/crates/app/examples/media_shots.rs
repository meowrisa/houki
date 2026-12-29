//! Offscreen screenshots of inline chat media (attachments, animated GIF, video player,
//! covered GIF spoiler, and remote-media placeholder) in dark and light themes.
//!
//! `cargo run -p aaacord --features shots --example media_shots`

#[cfg(feature = "shots")]
fn main() {
    shots::main();
}

#[cfg(not(feature = "shots"))]
fn main() {
    eprintln!("media_shots needs --features shots");
}

#[cfg(feature = "shots")]
mod shots {
    use aaacord::{
        frame, icons,
        messages::{Conversation, MediaServices},
        store::Store,
        theme::{self, theme},
        video::{Changed, Engine, OpenOptions, Playback, PlaybackStatus},
    };
    use aaacord_state::Settings;
    use aaacord_types::{Attachment, Embed, Media, Post, Reaction, media::Picture};
    use chrono::{Duration as Ago, Utc};
    use gpui::{
        App, AppContext as _, AsyncApp, Bounds, Context, Entity, IntoElement, ParentElement as _,
        Render, SharedString, Styled as _, Window, WindowOptions, div, point, px, size,
    };
    use std::{
        path::{Path, PathBuf},
        rc::Rc,
        time::Duration,
    };

    const ROOM: &str = "studio/pixel-art";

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

    fn scene(width: u32, height: u32, shift: f32) -> Picture {
        let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let fx = x as f32 / width as f32;
                let fy = y as f32 / height as f32;
                let sun = ((fx - 0.68).powi(2) * 3. + (fy - 0.32).powi(2)).sqrt() < 0.13;
                let hill = fy > 0.63 + 0.09 * ((fx + shift) * 8.).sin();
                let [r, g, b] = if hill {
                    [42, 72 + (50. * fy) as u8, 88]
                } else if sun {
                    [248, 212, 132]
                } else {
                    [78 + (115. * fy) as u8, 92 + (68. * fy) as u8, 168]
                };
                bytes.extend_from_slice(&[b, g, r, 255]);
            }
        }
        Picture::new(width, height, bytes).expect("synthetic picture")
    }

    fn save_png(path: &Path, picture: &Picture) {
        let mut rgba = picture.bgra().to_vec();
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        image::RgbaImage::from_raw(picture.width, picture.height, rgba)
            .expect("size matches")
            .save(path)
            .expect("writes png");
    }

    fn save_gif(path: &Path) {
        let mut file = std::fs::File::create(path).expect("creates gif");
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut file);
        for step in 0..3u32 {
            let pic = scene(240, 135, step as f32 * 0.25);
            let mut rgba = pic.bgra().to_vec();
            for pixel in rgba.as_chunks_mut::<4>().0 {
                pixel.swap(0, 2);
            }
            let frame = image::Frame::from_parts(
                image::RgbaImage::from_raw(240, 135, rgba).expect("gif frame"),
                0,
                0,
                image::Delay::from_numer_denom_ms(180, 1),
            );
            encoder.encode_frame(frame).expect("encodes frame");
        }
    }

    #[derive(Default)]
    struct StillEngine {
        status: PlaybackStatus,
        picture: Option<Picture>,
    }

    impl Playback for StillEngine {
        fn open(&mut self, _: &Path, _: OpenOptions, changed: Changed) -> Result<(), SharedString> {
            self.status = PlaybackStatus {
                ready: true,
                playing: true,
                has_audio: true,
                duration: Some(Duration::from_secs(62)),
                position: Duration::from_secs(19),
                ..PlaybackStatus::default()
            };
            self.picture = Some(scene(320, 180, 0.35));
            changed();
            Ok(())
        }
        fn play(&mut self) {
            self.status.playing = true;
        }
        fn pause(&mut self) {
            self.status.playing = false;
        }
        fn seek(&mut self, to: Duration) {
            self.status.position = to;
        }
        fn set_looping(&mut self, _: bool) {}
        fn set_volume(&mut self, _: f32) {}
        fn set_muted(&mut self, _: bool) {}
        fn set_visible(&mut self, _: bool) {}
        fn status(&self) -> PlaybackStatus {
            self.status.clone()
        }
        fn take_picture(&mut self) -> Option<Picture> {
            self.picture.take()
        }
    }

    fn post(id: u32, author: &str, minutes: i64, text: &str) -> Post {
        let mut post = Post::new(
            id.to_string(),
            author,
            author,
            text,
            Utc::now() - Ago::minutes(minutes),
        );
        post.synthetic = true;
        post
    }

    fn posts(photo: &Path, gif: &Path, video: &Path) -> Vec<Post> {
        let mut p1 = post(1, "Mika", 18, "Captured the dusk frame.");
        p1.attachments = vec![Attachment {
            id: "a1".into(),
            name: "east-platform.png".into(),
            url: photo.to_string_lossy().as_ref().into(),
            content_type: "image/png".into(),
            size: 48 * 1024,
            width: 320,
            height: 180,
            ..Default::default()
        }];
        p1.reactions = vec![Reaction {
            name: "✨".into(),
            id: None,
            animated: false,
            count: 3,
            mine: true,
        }];

        let mut p2 = post(2, "Rowan", 12, "Animated loop and preview clip:");
        p2.attachments = vec![
            Attachment {
                id: "a2".into(),
                name: "clouds.gif".into(),
                url: gif.to_string_lossy().as_ref().into(),
                content_type: "image/gif".into(),
                size: 120 * 1024,
                width: 240,
                height: 135,
                ..Default::default()
            },
            Attachment {
                id: "a3".into(),
                name: "walk-cycle.mp4".into(),
                url: video.to_string_lossy().as_ref().into(),
                content_type: "video/mp4".into(),
                size: 256 * 1024,
                width: 320,
                height: 180,
                ..Default::default()
            },
        ];

        let p3 = post(
            3,
            "nico",
            6,
            "Spoiler GIF stays covered: ||https://media.tenor.com/abc/twist.gif||",
        );

        let mut p4 = post(4, "Tess", 2, "||https://example.invalid/hidden-card||");
        p4.embeds = vec![Embed {
            kind: "gifv".into(),
            title: "Hidden embed".into(),
            url: "https://media.tenor.com/abc/hidden.gif".into(),
            video: Some(Media {
                url: "https://media.tenor.com/abc/hidden.mp4".into(),
                width: 280,
                height: 160,
                ..Default::default()
            }),
            ..Default::default()
        }];

        vec![p1, p2, p3, p4]
    }

    async fn settle(window: gpui::AnyWindowHandle, cx: &mut AsyncApp) {
        for _ in 0..6 {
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
        light: bool,
        photo: &Path,
        gif: &Path,
        video: &Path,
        out: &Path,
        cx: &mut AsyncApp,
    ) -> Result<(), String> {
        let wanted = size(px(640.), px(845.));
        let options = WindowOptions {
            show: false,
            focus: false,
            ..frame::window_options(
                "Houki",
                Bounds::new(point(px(0.), px(0.)), wanted),
                size(px(100.), px(100.)),
            )
        };
        let built = posts(photo, gif, video);
        let opening = cx.update(|cx| {
            theme::install(cx, theme::Palette::Relay, light);
            let engine: Engine = Rc::new(|| Box::new(StillEngine::default()));
            MediaServices {
                loader: None,
                engine: Some(engine),
            }
            .install(cx);
            let settings = Settings {
                light,
                remote_images: false,
                ..Default::default()
            };
            let store = cx.new(|_| Store::demo(settings, None));
            store.update(cx, |store, cx| {
                store.edit([], cx, |space, _| {
                    if let Some(room) = space.room_mut(ROOM) {
                        room.messages.clear();
                        for post in built {
                            room.add(post);
                        }
                    }
                });
            });
            cx.open_window(options, move |window, cx| {
                window.resize(wanted);
                let view = cx.new(|cx| Conversation::new(store, ROOM.into(), window, cx));
                let host = cx.new(|_| Host { view });
                cx.new(|cx| gpui_component::Root::new(host, window, cx))
            })
        });
        let window: gpui::AnyWindowHandle = opening.await.map_err(|e| e.to_string())?.into();
        settle(window, cx).await;
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let path = out.join(format!(
            "media-chat-{}.png",
            if light { "light" } else { "dark" }
        ));
        image.save(&path).map_err(|e| e.to_string())?;
        println!("{} {}x{}", path.display(), image.width(), image.height());
        Ok(())
    }

    pub fn main() {
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("shots");
        gpui_platform::application()
            .with_assets(icons::Assets)
            .run(move |cx: &mut App| {
                aaacord::init(cx, Default::default(), false);
                cx.spawn(async move |cx| {
                    let dir = std::env::temp_dir()
                        .join(format!("aaacord-media-shots-{}", std::process::id()));
                    let _ = std::fs::create_dir_all(&dir);
                    let _ = std::fs::create_dir_all(&out);
                    let photo = dir.join("east-platform.png");
                    let gif = dir.join("clouds.gif");
                    let video = dir.join("walk-cycle.mp4");
                    save_png(&photo, &scene(320, 180, 0.0));
                    save_gif(&gif);
                    let _ = std::fs::write(&video, b"synthetic");

                    for light in [false, true] {
                        if let Err(error) = capture(light, &photo, &gif, &video, &out, cx).await {
                            eprintln!("media-chat-{light}: {error}");
                        }
                    }
                    let _ = std::fs::remove_dir_all(&dir);
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
    }
}
