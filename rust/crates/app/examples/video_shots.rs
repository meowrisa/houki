//! Hidden-window screenshots and a picture-view measurement for the video views. Every
//! source, picture and file here is made up: nothing is captured, listed, played or
//! fetched, and no window is ever shown.
//!
//! `cargo run -p aaacord --features shots --example video_shots`
//! `cargo run -p aaacord --features shots --example video_shots -- --measure`

#[cfg(feature = "shots")]
fn main() {
    shots::main();
}

#[cfg(not(feature = "shots"))]
fn main() {
    eprintln!("video_shots needs --features shots");
}

#[cfg(feature = "shots")]
mod shots {
    use aaacord::{
        calls::CallCenter,
        frame::{self, Frame},
        icons,
        messages::parts::MediaKind,
        store::{Store, StoreEvent},
        theme,
        video::*,
    };
    use aaacord_session::calls::contract::{
        CallSnapshot, CallState, CallTarget, CallUpdate, Participant, Phase, StreamPhase,
        StreamState,
    };
    use aaacord_state::Settings;
    use aaacord_types::{
        RoomKind, VoiceMember,
        media::{CaptureKind, CaptureSource, Picture},
    };
    use gpui::{
        AnyView, App, AppContext as _, AsyncApp, Bounds, Context, Entity, FocusHandle, IntoElement,
        ParentElement as _, Render, SharedString, Styled as _, Window, WindowHandle, WindowOptions,
        div, point, px, size,
    };
    use std::{
        path::{Path, PathBuf},
        rc::Rc,
        sync::Arc,
        time::Duration,
    };

    // ---- synthetic media ----

    fn picture(width: u32, height: u32, color: impl Fn(f32, f32) -> [u8; 3]) -> Picture {
        let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
        for y in 0..height {
            for x in 0..width {
                let [r, g, b] = color(x as f32 / width as f32, y as f32 / height as f32);
                bytes.extend_from_slice(&[b, g, r, 255]);
            }
        }
        Picture::new(width, height, bytes).expect("a picture")
    }

    fn rgb(value: u32) -> [u8; 3] {
        [(value >> 16) as u8, (value >> 8) as u8, value as u8]
    }

    /// Sample Go Live screen-share status bars.
    fn bars(width: u32, height: u32) -> Picture {
        const BARS: [u32; 7] = [
            0xD0CDDA, 0xE8CC70, 0x66CCC0, 0x74C38A, 0xB59AD8, 0xEC8A8A, 0x6478C4,
        ];
        picture(width, height, |x, y| {
            if y < 0.75 {
                rgb(BARS[((x * 7.) as usize).min(6)])
            } else if (0.052..0.135).contains(&x) {
                rgb(0xA8B4FF)
            } else {
                rgb(0x222328)
            }
        })
    }

    /// A made-up window: a title strip and lines of "text".
    fn page(width: u32, height: u32, ink: u32, paper: u32, accent: u32) -> Picture {
        picture(width, height, |x, y| {
            let line = (y * 14.) as u32;
            if y < 0.09 {
                rgb(accent)
            } else if line % 2 == 1
                && x > 0.06
                && x < 0.35 + 0.5 * ((line * 37 % 11) as f32 / 11.)
                && (y * 28.) as u32 % 2 == 0
            {
                rgb(ink)
            } else {
                rgb(paper)
            }
        })
    }

    fn scene(width: u32, height: u32, shift: f32) -> Picture {
        picture(width, height, |x, y| {
            let sun = ((x - 0.7).powi(2) * 3. + (y - 0.3).powi(2)).sqrt() < 0.12;
            let hill = y > 0.62 + 0.1 * ((x + shift) * 9.).sin();
            if hill {
                [40, 90 + (60. * y) as u8, 80]
            } else if sun {
                [250, 215, 130]
            } else {
                [70 + (120. * y) as u8, 90 + (70. * y) as u8, 170]
            }
        })
    }

    fn save_png(path: &Path, source: &Picture) -> PathBuf {
        let mut rgba = source.bgra().to_vec();
        for pixel in rgba.as_chunks_mut::<4>().0 {
            pixel.swap(0, 2);
        }
        image::RgbaImage::from_raw(source.width, source.height, rgba)
            .expect("the size matches")
            .save(path)
            .expect("a picture file");
        path.to_path_buf()
    }

    fn sources() -> Vec<CaptureSource> {
        let make = |kind, handle: isize, title: &str, detail: &str| CaptureSource {
            kind,
            handle,
            process: handle as u32,
            title: title.into(),
            detail: detail.into(),
        };
        vec![
            make(
                CaptureKind::Monitor,
                1,
                "Display 1",
                "1920 × 1080 · Primary",
            ),
            make(CaptureKind::Monitor, 2, "Display 2", "2560 × 1440"),
            make(CaptureKind::Window, 3, "Aaacord", "Houki"),
            make(CaptureKind::Window, 4, "Notepad", "notes.txt - Notepad"),
            make(CaptureKind::Window, 5, "Terminal", "pwsh"),
        ]
    }

    fn thumbnail(source: &CaptureSource) -> Picture {
        match source.handle {
            1 => scene(368, 208, 0.0),
            2 => scene(368, 208, 0.4),
            3 => page(368, 208, 0x8A8FA8, 0x1F2027, 0x343746),
            4 => page(368, 208, 0x333333, 0xF4F4F4, 0xD8DCE8),
            _ => page(368, 208, 0x7AD7BC, 0x101114, 0x23252D),
        }
    }

    // ---- synthetic engine ----

    fn joined() -> CallState {
        CallState {
            target: CallTarget::Guild {
                guild: "1".into(),
                channel: "2".into(),
            },
            phase: Phase::Ready,
            started_at: None,
            latency_ms: None,
            muted: false,
            deafened: false,
            server_muted: false,
            server_deafened: false,
            can_toggle_mic: true,
            can_toggle_deafen: true,
            speaking: false,
            ringing_out: false,
            participants: Vec::new(),
        }
    }

    fn stream(owner: &str, phase: StreamPhase, viewers: usize) -> StreamState {
        StreamState {
            owner: owner.into(),
            phase,
            source: None,
            sound: true,
            viewers: (0..viewers).map(|n| n.to_string().into()).collect(),
            size: Some((1280, 720)),
        }
    }

    fn center(cx: &mut App) -> Entity<CallCenter> {
        let center = cx.new(|_| CallCenter::default());
        center.update(cx, |center, cx| {
            // A sink that ignores everything.
            center.connect("9".into(), Some(Box::new(|_| {})), cx);
        });
        center
    }

    fn apply(center: &Entity<CallCenter>, update: CallUpdate, cx: &mut App) {
        center.update(cx, |center, cx| center.apply(update, cx));
    }

    fn snapshot(center: &Entity<CallCenter>, sharing: Option<StreamState>, cx: &mut App) {
        apply(
            center,
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call: Some(joined()),
                sharing,
                ..CallSnapshot::default()
            })),
            cx,
        );
    }

    /// Who is in the lounge, and whether they share.
    const LOUNGE: [(&str, &str, bool); 6] = [
        ("9", "Local demo", false),
        ("7", "Harper", true),
        ("8", "Mika", true),
        ("6", "nico", true),
        ("5", "Tess", false),
        ("4", "Rowan", false),
    ];

    /// A demo store whose lounge has these people in it.
    fn lounge(cx: &mut App) -> Entity<Store> {
        let store = cx.new(|_| Store::demo(Settings::default(), None));
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Sidebar], cx, |space, _| {
                let mut channel = aaacord_types::Channel::new("2", "Lounge", RoomKind::Voice);
                channel.guild_id = Some("studio".into());
                space.add_channel("studio", channel);
                let room = space.room_mut("2").expect("just added");
                for (id, name, streaming) in LOUNGE {
                    let member = VoiceMember {
                        id: id.into(),
                        name: name.into(),
                        avatar: None,
                        guild_id: Some("studio".into()),
                        guild_avatar: None,
                        muted: false,
                        deafened: false,
                        streaming,
                    };
                    room.listeners.insert(id.into(), member);
                }
            });
        });
        store
    }

    /// The lounge's call with these streams being watched.
    fn crowd(center: &Entity<CallCenter>, watching: Vec<StreamState>, cx: &mut App) {
        let person = |(id, _, streaming): (&str, &str, bool)| Participant {
            id: id.into(),
            speaking: id == "5",
            muted: id == "4",
            deafened: false,
            streaming,
            volume: 100,
        };
        let snapshot = CallSnapshot {
            call: Some(CallState {
                participants: LOUNGE.map(person).into(),
                ..joined()
            }),
            watching,
            ..CallSnapshot::default()
        };
        apply(center, CallUpdate::Snapshot(Arc::new(snapshot)), cx);
    }

    type Arrange = fn(&mut StreamViewer, &mut Context<StreamViewer>);

    /// Name, window size, phase, whose streams, and what is done to the view.
    type Scene = (
        &'static str,
        (f32, f32),
        StreamPhase,
        &'static [&'static str],
        Arrange,
    );

    /// The stream view alone, small, with several streams, and with all of them alike.
    const WATCHING: [Scene; 5] = [
        (
            "watch",
            (420., 345.),
            StreamPhase::Starting,
            &["7"],
            |_, _| {},
        ),
        (
            "watch-live",
            VIEWER_SIZE,
            StreamPhase::Live,
            &["7"],
            |view, cx| view.toggle_people(cx),
        ),
        (
            "watch-several",
            VIEWER_SIZE,
            StreamPhase::Live,
            &["7", "8"],
            |_, _| {},
        ),
        (
            "watch-beside",
            (1100., 540.),
            StreamPhase::Live,
            &["7", "8", "6"],
            |view, cx| view.toggle_beside(Tile::Stream("8".into()), cx),
        ),
        (
            "watch-grid",
            VIEWER_SIZE,
            StreamPhase::Live,
            &["7", "8", "6"],
            |view, cx| view.toggle_grid(cx),
        ),
    ];

    #[derive(Default)]
    struct StillEngine {
        status: PlaybackStatus,
        picture: Option<Picture>,
    }

    impl Playback for StillEngine {
        fn open(&mut self, _: &Path, _: OpenOptions, changed: Changed) -> Result<(), SharedString> {
            self.status = PlaybackStatus {
                ready: true,
                has_audio: true,
                duration: Some(Duration::from_secs(95)),
                position: Duration::from_secs(38),
                ..PlaybackStatus::default()
            };
            self.picture = Some(scene(640, 360, 0.2));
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

    // ---- hosts ----

    /// The window chrome around one view, as the shell shows it.
    struct Window_ {
        title: SharedString,
        focus: FocusHandle,
        content: AnyView,
    }

    impl Render for Window_ {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Frame::new(self.title.clone(), &self.focus, self.content.clone()).active(true)
        }
    }

    /// Four players: playing, a GIF, a covered spoiler and one that cannot be had.
    struct Board(Vec<Entity<MediaPlayer>>);

    impl Render for Board {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            let c = theme::theme(cx).colors;
            div()
                .size_full()
                .flex()
                .flex_wrap()
                .gap(px(10.))
                .p(px(10.))
                .bg(c.base)
                .text_color(c.ink)
                .children(
                    self.0
                        .iter()
                        .map(|player| div().w(px(378.)).h(px(250.)).child(player.clone())),
                )
        }
    }

    // ---- capture ----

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

    async fn open_hidden<V: Render + 'static>(
        wanted: (f32, f32),
        cx: &mut AsyncApp,
        build: impl FnOnce(&mut Window, &mut App) -> Entity<V> + 'static,
    ) -> Result<WindowHandle<gpui_component::Root>, String> {
        let wanted = size(px(wanted.0), px(wanted.1));
        let options = WindowOptions {
            show: false,
            focus: false,
            ..frame::window_options(
                "Houki",
                Bounds::new(point(px(0.), px(0.)), wanted),
                size(px(100.), px(100.)),
            )
        };
        let opening = cx.update(|cx| {
            cx.open_window(options, move |window, cx| {
                window.resize(wanted);
                let view = build(window, cx);
                cx.new(|cx| gpui_component::Root::new(view, window, cx))
            })
        });
        opening.await.map_err(|e| e.to_string())
    }

    /// Draws the view, lets `then` answer what it asked for, and saves the picture.
    async fn shot<V: Render + 'static>(
        name: String,
        title: &'static str,
        wanted: (f32, f32),
        out: &Path,
        cx: &mut AsyncApp,
        build: impl FnOnce(&mut Window, &mut App) -> (Entity<V>, Box<dyn FnOnce(&mut App)>) + 'static,
    ) -> Result<(), String> {
        let later = Rc::new(std::cell::RefCell::new(None));
        let keep = later.clone();
        let window = open_hidden(wanted, cx, move |window, cx| {
            let (view, then) = build(window, cx);
            *keep.borrow_mut() = Some(then);
            let focus = cx.focus_handle();
            cx.new(|_| Window_ {
                title: title.into(),
                focus,
                content: view.into(),
            })
        })
        .await?;
        let window: gpui::AnyWindowHandle = window.into();
        settle(window, cx).await;
        let then = later.borrow_mut().take();
        if let Some(then) = then {
            cx.update(then);
        }
        settle(window, cx).await;
        let image = window
            .update(cx, |_, window, _| window.render_to_image())
            .map_err(|e| e.to_string())?
            .map_err(|e| e.to_string())?;
        let path = out.join(name);
        image.save(&path).map_err(|e| e.to_string())?;
        println!("{} {}x{}", path.display(), image.width(), image.height());
        // Left open: closing the last window would end the app before the next shot.
        Ok(())
    }

    fn nothing() -> Box<dyn FnOnce(&mut App)> {
        Box::new(|_| {})
    }

    async fn all(out: PathBuf, files: PathBuf, cx: &mut AsyncApp) -> Result<(), String> {
        let video = files.join("clip.mp4");
        std::fs::write(&video, b"made up").map_err(|e| e.to_string())?;
        let photo = save_png(&files.join("valley.png"), &scene(960, 540, 0.1));
        let tiles: Vec<PathBuf> = (0..9)
            .map(|n| {
                save_png(
                    &files.join(format!("tile{n}.png")),
                    &if n % 3 == 1 {
                        page(296, 220, 0x555B77, 0xEDEFF6, 0x9CA7E8)
                    } else {
                        scene(296, 220, n as f32 * 0.13)
                    },
                )
            })
            .collect();

        for light in [false, true] {
            cx.update(|cx| theme::install(cx, theme::Palette::Relay, light));
            let tone = if light { "light" } else { "dark" };
            let name = |view: &str| format!("video-{view}-{tone}.png");

            for (view, applications) in [("picker", false), ("picker-apps", true)] {
                shot(
                    name(view),
                    PICKER_TITLE,
                    PICKER_SIZE,
                    &out,
                    cx,
                    move |window, cx| {
                        let center = center(cx);
                        let c = center.clone();
                        let picker = cx.new(|cx| CapturePicker::new(c, window, cx));
                        apply(&center, CallUpdate::Sources(sources()), cx);
                        if applications {
                            picker.update(cx, |picker, cx| {
                                picker.set_tab(PickerTab::Applications, cx);
                                picker.select(&sources()[3], cx);
                            });
                        }
                        let then: Box<dyn FnOnce(&mut App)> = Box::new(move |cx| {
                            for source in sources() {
                                let picture = Some(thumbnail(&source));
                                apply(&center, CallUpdate::Thumbnail { source, picture }, cx);
                            }
                        });
                        (picker, then)
                    },
                )
                .await?;
            }

            shot(
                name("golive"),
                "Go Live  ·  Lounge",
                GO_LIVE_SIZE,
                &out,
                cx,
                |window, cx| {
                    let center = center(cx);
                    snapshot(&center, None, cx);
                    let settings = Settings {
                        go_live_height: 1440,
                        go_live_fps: 60,
                        ..Settings::default()
                    };
                    let c = center.clone();
                    let view = cx.new(|cx| GoLiveView::new(c, &settings, window, cx));
                    let source = sources()[3].clone();
                    view.update(cx, |view, cx| view.chosen(source.clone(), window, cx));
                    let then: Box<dyn FnOnce(&mut App)> = Box::new(move |cx| {
                        apply(
                            &center,
                            CallUpdate::Thumbnail {
                                source,
                                picture: Some(bars(640, 360)),
                            },
                            cx,
                        );
                    });
                    (view, then)
                },
            )
            .await?;

            shot(
                name("golive-empty"),
                "Go Live  ·  Lounge",
                GO_LIVE_MIN_SIZE,
                &out,
                cx,
                |window, cx| {
                    let center = center(cx);
                    snapshot(&center, None, cx);
                    let view =
                        cx.new(|cx| GoLiveView::new(center, &Settings::default(), window, cx));
                    (view, nothing())
                },
            )
            .await?;

            shot(
                name("golive-live"),
                "Go Live  ·  Lounge",
                GO_LIVE_SIZE,
                &out,
                cx,
                |window, cx| {
                    let center = center(cx);
                    snapshot(&center, None, cx);
                    let c = center.clone();
                    let view = cx.new(|cx| GoLiveView::new(c, &Settings::default(), window, cx));
                    let source = sources()[3].clone();
                    view.update(cx, |view, cx| {
                        view.chosen(source, window, cx);
                        view.go_live(cx);
                    });
                    snapshot(&center, Some(stream("9", StreamPhase::Live, 3)), cx);
                    let then: Box<dyn FnOnce(&mut App)> = Box::new(move |cx| {
                        apply(&center, CallUpdate::SharedPicture(bars(1280, 720)), cx);
                    });
                    (view, then)
                },
            )
            .await?;

            for (view, size, phase, watching, arrange) in WATCHING {
                shot(
                    name(view),
                    "Streams  ·  Lounge",
                    size,
                    &out,
                    cx,
                    move |window, cx| {
                        let center = center(cx);
                        let (store, c) = (lounge(cx), center.clone());
                        let view =
                            cx.new(|cx| StreamViewer::new(store, c, Look::default(), window, cx));
                        let states = watching.iter().map(|id| stream(id, phase, 2)).collect();
                        crowd(&center, states, cx);
                        view.update(cx, |view, cx| {
                            view.show(watching[0].into(), window, cx);
                            view.set_volume(watching[0], 75, cx);
                            arrange(view, cx);
                        });
                        let then: Box<dyn FnOnce(&mut App)> = Box::new(move |cx| {
                            for (n, owner) in watching.iter().enumerate() {
                                let update = CallUpdate::WatchedPicture {
                                    owner: (*owner).into(),
                                    picture: scene(1280, 720, 0.3 + n as f32 * 0.35),
                                };
                                if phase == StreamPhase::Live {
                                    apply(&center, update, cx);
                                }
                            }
                        });
                        (view, then)
                    },
                )
                .await?;
            }

            let (video, photo_for_board) = (video.clone(), photo.clone());
            shot(
                name("player"),
                "Media players",
                (800., 560.),
                &out,
                cx,
                move |window, cx| {
                    let setup = PlayerSetup {
                        engine: Some(Rc::new(|| Box::new(StillEngine::default()))),
                        loader: None,
                        autoplay_gifs: false,
                        shown: true,
                        revealed: false,
                    };
                    let local = |key: &'static str, name: &'static str, kind| {
                        let mut item = MediaItem::local(key, name, kind, &video);
                        item.poster = Location::Local(photo_for_board.as_path().into());
                        item
                    };
                    let items = [
                        local("a", "valley.mp4", MediaKind::Video),
                        local("b", "loop.mp4", MediaKind::GifVideo),
                        local("c", "SPOILER_end.mp4", MediaKind::Video),
                        MediaItem::new(
                            "d",
                            "remote.mp4",
                            MediaKind::Video,
                            Location::Remote("https://cdn.invalid/remote.mp4".into()),
                        ),
                    ];
                    let players: Vec<_> = items
                        .into_iter()
                        .map(|item| {
                            let setup = setup.clone();
                            cx.new(|cx| MediaPlayer::new(item, setup, window, cx))
                        })
                        .collect();
                    let first = players[0].clone();
                    let board = cx.new(|_| Board(players));
                    let then: Box<dyn FnOnce(&mut App)> = Box::new(move |cx| {
                        first.update(cx, |player, cx| player.play(cx));
                    });
                    (board, then)
                },
            )
            .await?;

            let photo_for_box = photo.clone();
            shot(
                name("lightbox"),
                "valley.png   ·   1 / 2 - Houki",
                (784., 560.),
                &out,
                cx,
                move |window, cx| {
                    let item = |key: &'static str, name: &'static str| {
                        MediaItem::local(key, name, MediaKind::Picture, &photo_for_box)
                    };
                    let items = vec![item("a", "valley.png"), item("b", "again.png")];
                    let view = cx
                        .new(|cx| Lightbox::new(items, 0, LightboxOptions::default(), window, cx));
                    (view, nothing())
                },
            )
            .await?;

            let tiles = tiles.clone();
            shot(
                name("library"),
                "Media library",
                (720., 480.),
                &out,
                cx,
                move |window, cx| {
                    let names = [
                        "cat wave",
                        "release notes",
                        "good boy",
                        "sunrise",
                        "checklist",
                        "ocean",
                        "hills",
                        "todo",
                        "evening",
                    ];
                    let entries = names
                        .iter()
                        .zip(&tiles)
                        .enumerate()
                        .map(|(n, (title, path))| {
                            let item = MediaItem::local(
                                format!("k{n}"),
                                *title,
                                if n % 4 == 0 {
                                    MediaKind::Gif
                                } else {
                                    MediaKind::Picture
                                },
                                path,
                            );
                            LibraryEntry::new(item.spoiler(n == 5))
                        })
                        .collect();
                    let section = |id: &'static str, name: &'static str, entries| LibrarySection {
                        id: id.into(),
                        name: name.into(),
                        entries,
                    };
                    let sections = vec![
                        section("favorites", "Favorites", entries),
                        section("recent", "Recent", Vec::new()),
                        section("frequent", "Frequently used", Vec::new()),
                        section("local", "Local files", Vec::new()),
                        section("folder", "Reactions", Vec::new()),
                    ];
                    let options = LibraryOptions {
                        favorites: ["k0".into(), "k3".into()].into_iter().collect(),
                        ..LibraryOptions::default()
                    };
                    let view = cx.new(|cx| MediaLibrary::new(sections, options, window, cx));
                    view.update(cx, |view, cx| view.select(&"k2".into(), cx));
                    (view, nothing())
                },
            )
            .await?;
        }
        Ok(())
    }

    // ---- measurement ----

    #[cfg(windows)]
    fn private_bytes() -> u64 {
        use windows::Win32::System::{
            ProcessStatus::{
                GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
            },
            Threading::GetCurrentProcess,
        };
        let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
        let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
        // SAFETY: the structure is the size passed, and the pseudo handle is always valid.
        let read = unsafe {
            GetProcessMemoryInfo(
                GetCurrentProcess(),
                (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
                size,
            )
        };
        if read.is_ok() {
            counters.PrivateUsage as u64
        } else {
            0
        }
    }

    /// Kernel and user time of the whole process.
    #[cfg(windows)]
    fn cpu() -> Duration {
        use windows::Win32::{
            Foundation::FILETIME,
            System::Threading::{GetCurrentProcess, GetProcessTimes},
        };
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: four valid out pointers and the pseudo handle of this process.
        let read = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut created,
                &mut exited,
                &mut kernel,
                &mut user,
            )
        };
        if read.is_err() {
            return Duration::ZERO;
        }
        let ticks = |t: FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
        Duration::from_nanos((ticks(kernel) + ticks(user)) * 100)
    }

    #[cfg(not(windows))]
    async fn measure(_: &mut AsyncApp) -> Result<(), String> {
        Err("--measure requires Windows".into())
    }

    #[cfg(windows)]
    async fn measure(cx: &mut AsyncApp) -> Result<(), String> {
        // `--measure 3000` runs longer, to tell a leak from delayed release.
        let frames: usize = std::env::args().find_map(|a| a.parse().ok()).unwrap_or(600);
        cx.update(|cx| theme::install(cx, theme::Palette::Relay, false));
        let view = Rc::new(std::cell::RefCell::new(None));
        let keep = view.clone();
        let window = open_hidden((1280., 720.), cx, move |window, cx| {
            let picture = cx.new(|cx| PictureView::new("Measured", window, cx));
            *keep.borrow_mut() = Some(picture.clone());
            picture
        })
        .await?;
        let window: gpui::AnyWindowHandle = window.into();
        let view = view.borrow_mut().take().ok_or("no view")?;
        // Made once, so only the view's own work is counted: each differs from the last.
        let pictures: Vec<Picture> = (0..8).map(|n| scene(1280, 720, n as f32 * 0.1)).collect();
        settle(window, cx).await;

        // `flush` draws the frame on the GPU, as presenting a shown window would. Without
        // it Direct3D queues every upload and released texture and never retires them.
        let frame = |n: usize, feed: bool, flush: bool, cx: &mut AsyncApp| {
            if feed {
                view.update(cx, |view, cx| view.set(Some(pictures[n % 8].clone()), cx));
            }
            window
                .update(cx, |_, window, cx| {
                    window.refresh();
                    window.draw(cx).clear(cx);
                    if flush {
                        window.render_to_image().map(drop)
                    } else {
                        Ok(())
                    }
                })
                .and_then(|drawn| drawn)
                .map_err(|e| e.to_string())
        };
        let mib = |bytes: u64| bytes as f64 / 1_048_576.;
        let per = |d: Duration| d.as_secs_f64() * 1000. / frames as f64;
        for n in 1..=50 {
            frame(n, true, true, cx)?;
        }

        let uploads_before = view.read_with(cx, |view, _| view.uploads());
        let warm = private_bytes();
        println!(
            "private bytes after 50 warm-up frames: {:.1} MiB",
            mib(warm)
        );
        let (start_cpu, start) = (cpu(), std::time::Instant::now());
        for n in 1..=frames {
            frame(n + 50, true, true, cx)?;
            if n % (frames / 6).max(1) == 0 {
                let now = private_bytes();
                println!(
                    "  after {n:3} frames: {:.1} MiB ({:+.1} MiB)",
                    mib(now),
                    mib(now) - mib(warm)
                );
            }
        }
        let (new_cpu, new_wall) = (cpu() - start_cpu, start.elapsed());
        let uploads = view.read_with(cx, |view, _| view.uploads()) - uploads_before;
        println!("frames uploaded: {uploads} of {frames} at 1280x720");

        // Everything the pictures held should come back once they stop.
        view.update(cx, |view, cx| view.set(None, cx));
        for _ in 0..3 {
            for _ in 0..20 {
                frame(0, false, true, cx)?;
            }
            cx.background_executor()
                .timer(Duration::from_millis(500))
                .await;
        }
        println!(
            "after releasing the picture: {:.1} MiB ({:+.1} MiB)",
            mib(private_bytes()),
            mib(private_bytes()) - mib(warm)
        );
        view.update(cx, |view, cx| view.set(Some(pictures[0].clone()), cx));

        // The same frames without a new picture, to subtract.
        let (start_cpu, start) = (cpu(), std::time::Instant::now());
        for n in 0..frames {
            frame(n, false, true, cx)?;
        }
        let (same_cpu, same_wall) = (cpu() - start_cpu, start.elapsed());
        println!(
            "drawn and read back, new picture each frame: CPU {:.2} ms, wall {:.2} ms",
            per(new_cpu),
            per(new_wall)
        );
        println!(
            "drawn and read back, same picture:           CPU {:.2} ms, wall {:.2} ms",
            per(same_cpu),
            per(same_wall)
        );
        Ok(())
    }

    pub fn main() {
        let measuring = std::env::args().any(|a| a == "--measure");
        let out = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("..")
            .join("shots");
        let files =
            std::env::temp_dir().join(format!("aaacord-video-shots-{}", std::process::id()));
        let failed = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let status = failed.clone();
        gpui_platform::application()
            .with_assets(icons::Assets)
            .run(move |cx: &mut App| {
                aaacord::init(cx, theme::Palette::Relay, false);
                cx.spawn(async move |cx| {
                    let result = if measuring {
                        measure(cx).await
                    } else {
                        match std::fs::create_dir_all(&out)
                            .and_then(|()| std::fs::create_dir_all(&files))
                        {
                            Ok(()) => all(out, files.clone(), cx).await,
                            Err(error) => Err(error.to_string()),
                        }
                    };
                    let _ = std::fs::remove_dir_all(&files);
                    if let Err(error) = result {
                        eprintln!("video_shots: {error}");
                        status.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                    cx.update(|cx| cx.quit());
                })
                .detach();
            });
        if failed.load(std::sync::atomic::Ordering::SeqCst) {
            std::process::exit(1);
        }
    }
}
