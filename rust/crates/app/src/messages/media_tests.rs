//! Offline tests for inline chat media: attachments, embeds, GIF-in-spoiler covers,
//! autoplay settings, `.gif` animation lifecycle, player eviction, lightbox gallery
//! events, and favorite-GIF context-menu actions. Everything uses fakes or local temp
//! files; no network, audio device, capture, or visible window is ever touched.

use super::{
    animation::{self, GifView, Origin},
    inline::{Key, MediaServices},
    parts::{MediaKind, Part},
    *,
};
use crate::{
    chat_list::{ChatEvent, ChatList},
    media,
    video::{
        Changed, Engine, Loaded, Location, MediaLoader, OpenOptions, Playback, PlaybackStatus,
        gif_autoplays,
    },
};
use aaacord_state::Settings;
use aaacord_types::{Attachment, Embed, Media, Post};
use chrono::{DateTime, TimeZone, Utc};
use gpui::{App, Task, TestAppContext, VisualTestContext};
use std::{
    cell::RefCell,
    io::Cursor,
    path::{Path, PathBuf},
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
    },
    time::Duration,
};

const ROOM: &str = "studio/pixel-art";

fn at(second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 23, 14, 5, second).unwrap()
}

fn post(id: &str, text: &str) -> Post {
    Post::new(id, "nico", "nico", text, at(0))
}

fn temp_dir(tag: &str) -> PathBuf {
    let dir =
        std::env::temp_dir().join(format!("aaacord-media-tests-{}-{tag}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

fn png_bytes(width: u32, height: u32) -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::from_pixel(width, height, image::Rgba([90, 130, 210, 255]))
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

fn loaded_png(width: u32, height: u32) -> Loaded {
    let image = crate::art::from_rgba(image::RgbaImage::from_pixel(
        width,
        height,
        image::Rgba([90, 130, 210, 255]),
    ));
    Loaded {
        image,
        original: Some(png_bytes(width, height).into()),
    }
}

#[derive(Default)]
struct FakeLoader {
    pictures: RefCell<Vec<String>>,
    files: RefCell<Vec<String>>,
    answer_file: RefCell<Option<PathBuf>>,
    answer_gif: RefCell<Option<Vec<u8>>>,
    fail: AtomicBool,
}

impl FakeLoader {
    fn picture_requests(&self) -> Vec<String> {
        self.pictures.borrow().clone()
    }

    fn file_requests(&self) -> Vec<String> {
        self.files.borrow().clone()
    }
}

impl MediaLoader for FakeLoader {
    fn picture(&self, address: &str, _: &mut App) -> Task<Option<Loaded>> {
        self.pictures.borrow_mut().push(address.to_string());
        if self.fail.load(Ordering::SeqCst) {
            return Task::ready(None);
        }
        let original = self
            .answer_gif
            .borrow()
            .clone()
            .map(Arc::<[u8]>::from)
            .unwrap_or_else(|| png_bytes(16, 12).into());
        let mut loaded = loaded_png(16, 12);
        loaded.original = Some(original);
        Task::ready(Some(loaded))
    }

    fn file(&self, address: &str, _: &mut App) -> Task<Option<PathBuf>> {
        self.files.borrow_mut().push(address.to_string());
        if self.fail.load(Ordering::SeqCst) {
            return Task::ready(None);
        }
        Task::ready(self.answer_file.borrow().clone())
    }
}

#[derive(Default)]
struct EngineLog {
    opened: AtomicUsize,
    plays: AtomicUsize,
    pauses: AtomicUsize,
    dropped: AtomicUsize,
    visible_false: AtomicUsize,
    last_muted: AtomicBool,
    last_looping: AtomicBool,
}

struct FakePlayback {
    log: Arc<EngineLog>,
    status: PlaybackStatus,
    fail_open: bool,
}

impl Playback for FakePlayback {
    fn open(
        &mut self,
        _: &Path,
        options: OpenOptions,
        changed: Changed,
    ) -> Result<(), SharedString> {
        self.log.opened.fetch_add(1, Ordering::SeqCst);
        self.log.last_muted.store(options.muted, Ordering::SeqCst);
        self.log
            .last_looping
            .store(options.looping, Ordering::SeqCst);
        if self.fail_open {
            return Err("Video unavailable.".into());
        }
        self.status.ready = true;
        self.status.has_audio = true;
        self.status.duration = Some(Duration::from_secs(10));
        changed();
        Ok(())
    }

    fn play(&mut self) {
        self.log.plays.fetch_add(1, Ordering::SeqCst);
        self.status.playing = true;
    }

    fn pause(&mut self) {
        self.log.pauses.fetch_add(1, Ordering::SeqCst);
        self.status.playing = false;
    }

    fn seek(&mut self, to: Duration) {
        self.status.position = to;
    }

    fn set_looping(&mut self, looping: bool) {
        self.log.last_looping.store(looping, Ordering::SeqCst);
    }

    fn set_volume(&mut self, _: f32) {}

    fn set_muted(&mut self, muted: bool) {
        self.log.last_muted.store(muted, Ordering::SeqCst);
    }

    fn set_visible(&mut self, visible: bool) {
        if !visible {
            self.log.visible_false.fetch_add(1, Ordering::SeqCst);
        }
    }

    fn status(&self) -> PlaybackStatus {
        self.status.clone()
    }

    fn take_picture(&mut self) -> Option<aaacord_types::media::Picture> {
        None
    }
}

impl Drop for FakePlayback {
    fn drop(&mut self) {
        self.log.dropped.fetch_add(1, Ordering::SeqCst);
    }
}

fn fake_engine(log: Arc<EngineLog>, fail_open: bool) -> Engine {
    Rc::new(move || {
        Box::new(FakePlayback {
            log: log.clone(),
            status: PlaybackStatus::default(),
            fail_open,
        })
    })
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

type OpenConversation<'a> = (
    Entity<Store>,
    Entity<Conversation>,
    Entity<ChatList>,
    Rc<RefCell<Vec<ConversationEvent>>>,
    &'a mut VisualTestContext,
);

fn open_conversation(
    posts: Vec<Post>,
    settings: Settings,
    services: MediaServices,
    cx: &mut TestAppContext,
) -> OpenConversation<'_> {
    let store = cx.new(|_| Store::demo(settings, None));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::init(cx);
        crate::theme::install(cx, Default::default(), false);
        crate::chat_list::init(cx);
        services.install(cx);
    });
    store.update(cx, |store, cx| {
        store.edit([], cx, |space, _| {
            let room = space.room_mut(ROOM).expect("art room");
            room.messages.clear();
            for post in posts {
                room.add(post);
            }
        });
    });
    let events = Rc::new(RefCell::new(Vec::new()));
    let shared = store.clone();
    let (view, cx) =
        cx.add_window_view(|window, cx| Conversation::new(shared, ROOM.into(), window, cx));
    let logged = events.clone();
    cx.update(|_, cx| {
        cx.subscribe(&view, move |_, event: &ConversationEvent, _| {
            logged.borrow_mut().push(event.clone());
        })
        .detach();
    });
    let list = cx.read(|cx| view.read(cx).list().clone());
    draw(cx);
    draw(cx);
    (store, view, list, events, cx)
}

fn first_media(row: &ChatMessage) -> &parts::MediaBox {
    row.parts
        .iter()
        .find_map(|part| match part {
            Part::Media(media) => Some(media),
            _ => None,
        })
        .expect("a media box")
}

#[gpui::test]
fn autoplay_gate_matches_csharp_settings(cx: &mut TestAppContext) {
    let mut settings = Settings::default();
    assert!(
        !gif_autoplays(&settings, true),
        "remote_images defaults off"
    );
    settings.remote_images = true;
    assert!(!gif_autoplays(&settings, false), "never in demo/offline");
    assert!(gif_autoplays(&settings, true));
    settings.low_data = true;
    assert!(!gif_autoplays(&settings, true), "blocked by low_data");
    settings.low_data = false;
    settings.images = false;
    assert!(!gif_autoplays(&settings, true), "blocked by images=false");

    // With remote_images=false, a remote GIF and gifv embed must never auto-fetch.
    let loader = Rc::new(FakeLoader::default());
    let log = Arc::new(EngineLog::default());
    let services = MediaServices {
        loader: Some(loader.clone()),
        engine: Some(fake_engine(log.clone(), false)),
    };
    let mut gifv = post("100", "https://media.tenor.com/abc/clip.mp4");
    gifv.embeds = vec![Embed {
        kind: "gifv".into(),
        url: "https://media.tenor.com/abc/clip.mp4".into(),
        video: Some(Media {
            url: "https://media.tenor.com/abc/clip.mp4".into(),
            width: 320,
            height: 180,
            ..Default::default()
        }),
        ..Default::default()
    }];
    let gif_img = post("101", "https://media.tenor.com/abc/wave.gif");
    let (_, _, list, _, cx) =
        open_conversation(vec![gifv, gif_img], Settings::default(), services, cx);
    assert!(loader.picture_requests().is_empty());
    assert!(loader.file_requests().is_empty());
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);
    assert!(cx.read(|cx| list.read(cx).spoken("100").unwrap().contains("GIF")));
}

#[gpui::test]
fn remote_gifv_autoplays_when_enabled_and_drops_when_released(cx: &mut TestAppContext) {
    let dir = temp_dir("gifv-auto");
    let fake_video = dir.join("clip.mp4");
    std::fs::write(&fake_video, b"synthetic").unwrap();

    let loader = Rc::new(FakeLoader::default());
    *loader.answer_file.borrow_mut() = Some(fake_video);
    let log = Arc::new(EngineLog::default());
    let services = MediaServices {
        loader: Some(loader.clone()),
        engine: Some(fake_engine(log.clone(), false)),
    };
    let mut gifv = post("200", "https://media.tenor.com/abc/loop.mp4");
    gifv.embeds = vec![Embed {
        kind: "gifv".into(),
        url: "https://media.tenor.com/abc/loop.mp4".into(),
        video: Some(Media {
            url: "https://media.tenor.com/abc/loop.mp4".into(),
            width: 320,
            height: 180,
            ..Default::default()
        }),
        ..Default::default()
    }];
    let settings = Settings {
        remote_images: true,
        low_data: false,
        ..Default::default()
    };
    let (_, _, list, _, cx) = open_conversation(vec![gifv], settings, services, cx);
    draw(cx);
    assert_eq!(
        loader.file_requests(),
        vec!["https://media.tenor.com/abc/loop.mp4"]
    );
    assert_eq!(log.opened.load(Ordering::SeqCst), 1);
    assert!(log.last_muted.load(Ordering::SeqCst));
    assert!(log.last_looping.load(Ordering::SeqCst));
    assert_eq!(cx.read(|cx| list.read(cx).inline_live()), 1);
    assert!(cx.read(|cx| !list.read(cx).inline_idle()));

    // Switching conversations clears live players immediately with zero idle timers.
    list.update(cx, |list, cx| list.set_messages(Vec::new(), cx));
    draw(cx);
    assert_eq!(log.dropped.load(Ordering::SeqCst), 1);
    assert!(cx.read(|cx| list.read(cx).inline_idle()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn spoiler_gifs_and_embeds_never_autofetch_even_with_remote_images_on(cx: &mut TestAppContext) {
    let dir = temp_dir("spoiler-no-fetch");
    let fake_video = dir.join("secret.mp4");
    std::fs::write(&fake_video, b"synthetic").unwrap();

    let loader = Rc::new(FakeLoader::default());
    *loader.answer_file.borrow_mut() = Some(fake_video);
    *loader.answer_gif.borrow_mut() = Some(animation::test_gif(&[40, 40]));
    let log = Arc::new(EngineLog::default());
    let services = MediaServices {
        loader: Some(loader.clone()),
        engine: Some(fake_engine(log.clone(), false)),
    };
    let standalone_gif = post("300", "||https://media.tenor.com/abc/secret.gif||");
    let standalone_webm = post("301", "||https://media.tenor.com/abc/secret.webm||");
    let mut embed_gifv = post("302", "||https://example.invalid/redirect||");
    embed_gifv.embeds = vec![Embed {
        kind: "gifv".into(),
        url: "https://media.tenor.com/abc/redirected.gif".into(),
        video: Some(Media {
            url: "https://media.tenor.com/abc/redirected.mp4".into(),
            width: 240,
            height: 135,
            ..Default::default()
        }),
        ..Default::default()
    }];
    let mut embed_image = post("303", "||https://example.invalid/pic||");
    embed_image.embeds = vec![Embed {
        kind: "image".into(),
        url: "https://cdn.discordapp.com/attachments/1/2/pic.png".into(),
        image: Some(Media {
            url: "https://cdn.discordapp.com/attachments/1/2/pic.png".into(),
            width: 200,
            height: 100,
            ..Default::default()
        }),
        ..Default::default()
    }];
    let mut spoiler_file = post("304", "careful");
    spoiler_file.attachments = vec![Attachment {
        id: "7".into(),
        name: "SPOILER_hidden.gif".into(),
        url: "https://cdn.discordapp.com/attachments/1/2/SPOILER_hidden.gif".into(),
        content_type: "image/gif".into(),
        width: 100,
        height: 100,
        ..Default::default()
    }];
    let settings = Settings {
        remote_images: true,
        low_data: false,
        ..Default::default()
    };
    let (_, _, list, _, cx) = open_conversation(
        vec![
            standalone_gif,
            standalone_webm,
            embed_gifv,
            embed_image,
            spoiler_file,
        ],
        settings,
        services,
        cx,
    );
    assert!(loader.picture_requests().is_empty());
    assert!(loader.file_requests().is_empty());
    assert_eq!(log.opened.load(Ordering::SeqCst), 0);

    // Every message stays covered and its media sits inside Part::Hidden.
    for id in ["300", "301", "302", "303", "304"] {
        assert!(cx.read(|cx| list.read(cx).is_covered(id, cx)), "{id}");
    }
    // Check that the hidden webm spoiler is classified as a video box (not a still GIF).
    let webm_part = cx.read(|cx| {
        let list = list.read(cx);
        let row = list.message(list.index_of("301").unwrap()).unwrap();
        row.parts[0].clone()
    });
    let Part::Hidden { label, parts, .. } = webm_part else {
        panic!("expected hidden webm");
    };
    assert_eq!(label, "Reveal spoiler GIF");
    assert!(matches!(&parts[0], Part::Media(m) if m.kind == MediaKind::GifVideo));

    // Revealing the standalone GIF triggers its fetch.
    let gif_key = cx.read(|cx| {
        let list = list.read(cx);
        let row = list.message(list.index_of("300").unwrap()).unwrap();
        match &row.parts[0] {
            Part::Hidden { key, .. } => key.clone(),
            _ => panic!("expected hidden gif"),
        }
    });
    list.update(cx, |list, cx| {
        list.open_cover("300".into(), gif_key, cx);
    });
    draw(cx);
    draw(cx);
    assert_eq!(
        loader.picture_requests(),
        vec!["https://media.tenor.com/abc/secret.gif"]
    );
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn gif_view_animates_only_while_active_and_clears_timer_when_inactive(cx: &mut TestAppContext) {
    let dir = temp_dir("gif-lifecycle");
    let path = dir.join("loop.gif");
    std::fs::write(&path, animation::test_gif(&[40, 40, 40])).unwrap();
    let origin = Origin(Location::Local(path.as_path().into()));

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::install(cx, Default::default(), false);
    });
    let (gif, cx) = cx.add_window_view(|window, cx| GifView::new(origin, None, window, cx));
    cx.run_until_parked();
    assert!(cx.read(|cx| gif.read(cx).is_ready()));

    // Deactivating stops any pending frame timer; painting while inactive schedules none.
    cx.deactivate_window();
    draw(cx);
    assert!(!cx.read(|cx| gif.read(cx).is_ticking()));
    assert_eq!(cx.read(|cx| gif.read(cx).frame()), 0);

    // Activating the window lets painting schedule the next frame timer.
    cx.update(|window, _| window.activate_window());
    draw(cx);
    assert!(cx.read(|cx| gif.read(cx).is_ticking()));

    // Deactivating clears the timer immediately (zero idle timers).
    cx.deactivate_window();
    cx.run_until_parked();
    assert!(!cx.read(|cx| gif.read(cx).is_ticking()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn inline_caps_players_and_releases_when_scrolled_or_hidden(cx: &mut TestAppContext) {
    let dir = temp_dir("player-cap");
    let video = dir.join("clip.mp4");
    std::fs::write(&video, b"synthetic").unwrap();

    let log = Arc::new(EngineLog::default());
    let services = MediaServices {
        loader: None,
        engine: Some(fake_engine(log.clone(), false)),
    };
    let make_video = |id: &str| {
        let mut p = post(id, "");
        p.synthetic = true;
        p.attachments = vec![Attachment {
            id: id.into(),
            name: format!("{id}.mp4").into(),
            url: video.to_str().unwrap().into(),
            content_type: "video/mp4".into(),
            width: 320,
            height: 180,
            ..Default::default()
        }];
        p
    };
    let (_, _, list, _, cx) = open_conversation(
        vec![
            make_video("400"),
            make_video("401"),
            make_video("402"),
            make_video("403"),
        ],
        Settings::default(),
        services,
        cx,
    );
    let keys: Vec<(Key, parts::MediaBox)> = cx.read(|cx| {
        let list = list.read(cx);
        ["400", "401", "402", "403"]
            .into_iter()
            .map(|id| {
                let row = list.message(list.index_of(id).unwrap()).unwrap();
                let media = first_media(row).clone();
                (
                    Key {
                        message: id.into(),
                        media: media.key.clone(),
                    },
                    media,
                )
            })
            .collect()
    });
    // Start 4 video players directly; pause the second one first so stopped-first eviction
    // drops it instead of the oldest playing player.
    cx.update(|window, cx| {
        for (index, (key, media)) in keys.iter().enumerate() {
            let created = list.update(cx, |list, cx| {
                list.play_media(key.clone(), media, false, window, cx);
                (index == 1)
                    .then(|| list.inline_player(key).cloned())
                    .flatten()
            });
            if let Some(player) = created {
                player.update(cx, |player, cx| player.pause(cx));
            }
        }
    });
    assert_eq!(cx.read(|cx| list.read(cx).inline_live()), 3);
    assert!(cx.read(|cx| list.read(cx).inline_player(&keys[0].0).is_some()));
    assert!(cx.read(|cx| list.read(cx).inline_player(&keys[1].0).is_none()));
    assert!(cx.read(|cx| list.read(cx).inline_player(&keys[2].0).is_some()));
    assert!(cx.read(|cx| list.read(cx).inline_player(&keys[3].0).is_some()));
    assert!(log.opened.load(Ordering::SeqCst) >= 1);
    assert!(log.dropped.load(Ordering::SeqCst) >= 1);
    // Resetting clears all live players and returns Inline to idle.
    list.update(cx, |list, cx| list.set_messages(Vec::new(), cx));
    assert!(cx.read(|cx| list.read(cx).inline_idle()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn open_media_emits_lightbox_gallery_excluding_covered_spoilers(cx: &mut TestAppContext) {
    let dir = temp_dir("gallery");
    let pic_a = dir.join("a.png");
    let pic_b = dir.join("b.png");
    let pic_c = dir.join("SPOILER_c.png");
    for path in [&pic_a, &pic_b, &pic_c] {
        std::fs::write(path, png_bytes(16, 12)).unwrap();
    }
    let att_post = |id: &str, name: &str, path: &Path| {
        let mut p = post(id, "");
        p.synthetic = true;
        p.attachments = vec![Attachment {
            id: id.into(),
            name: name.into(),
            url: path.to_str().unwrap().into(),
            content_type: "image/png".into(),
            width: 80,
            height: 60,
            ..Default::default()
        }];
        p
    };
    let (_, _, list, events, cx) = open_conversation(
        vec![
            att_post("500", "a.png", &pic_a),
            att_post("501", "b.png", &pic_b),
            att_post("502", "SPOILER_c.png", &pic_c),
        ],
        Settings::default(),
        MediaServices::default(),
        cx,
    );
    let media_key = cx.read(|cx| {
        let list = list.read(cx);
        let row = list.message(list.index_of("501").unwrap()).unwrap();
        first_media(row).key.clone()
    });
    list.update(cx, |_, cx| {
        cx.emit(ChatEvent::OpenMedia {
            id: "501".into(),
            key: media_key.clone(),
        });
    });
    cx.run_until_parked();
    let emitted = events.borrow();
    let Some(ConversationEvent::OpenLightbox {
        items,
        index,
        revealed,
    }) = emitted.last()
    else {
        panic!("expected OpenLightbox, got {:?}", *emitted);
    };
    assert_eq!(items.len(), 2, "covered spoiler must be excluded");
    assert_eq!(*index, 1);
    assert!(revealed.is_empty());
    drop(emitted);

    // Clicking a revealed spoiler opens it alone with its key recorded in `revealed`.
    let (cover_key, spoiler_media_key) = cx.read(|cx| {
        let list = list.read(cx);
        let row = list.message(list.index_of("502").unwrap()).unwrap();
        match &row.parts[0] {
            Part::Hidden { key, parts, .. } => {
                let inner = parts
                    .iter()
                    .find_map(|p| match p {
                        Part::Media(m) => Some(m.key.clone()),
                        _ => None,
                    })
                    .unwrap();
                (key.clone(), inner)
            }
            _ => panic!("expected spoiler cover"),
        }
    });
    list.update(cx, |list, cx| {
        list.open_cover("502".into(), cover_key, cx);
        cx.emit(ChatEvent::OpenMedia {
            id: "502".into(),
            key: spoiler_media_key.clone(),
        });
    });
    cx.run_until_parked();
    let emitted = events.borrow();
    let Some(ConversationEvent::OpenLightbox {
        items,
        index,
        revealed,
    }) = emitted.last()
    else {
        panic!("expected OpenLightbox for revealed spoiler");
    };
    assert_eq!(items.len(), 1);
    assert_eq!(*index, 0);
    assert!(revealed.contains(&SharedString::from(format!("502/{spoiler_media_key}"))));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn context_menu_favorites_visible_gifs_and_omits_covered_spoilers(cx: &mut TestAppContext) {
    let mut mixed = post(
        "600",
        "||https://media.tenor.com/abc/secret.gif|| https://media.tenor.com/abc/dog.gif",
    );
    mixed.embeds = vec![Embed {
        kind: "gifv".into(),
        url: "https://media.tenor.com/abc/secret-embed.gif".into(),
        video: Some(Media {
            url: "https://media.tenor.com/abc/secret-embed.mp4".into(),
            ..Default::default()
        }),
        ..Default::default()
    }];
    let two = post(
        "601",
        "https://media.tenor.com/abc/one.gif https://media.tenor.com/abc/two.gif",
    );
    let only_spoiler = post("602", "||https://media.tenor.com/abc/hidden.gif||");
    let settings = Settings {
        gifs: Some(serde_json::json!({
            "Favorites": [
                { "Url": "https://media.tenor.com/abc/dog.gif" }
            ]
        })),
        ..Default::default()
    };
    let (_, view, _, events, cx) = open_conversation(
        vec![mixed, two, only_spoiler],
        settings,
        MediaServices::default(),
        cx,
    );

    // 600: only dog.gif is visible and already saved -> "Remove favorite GIF" + "Open media library".
    let entries_600 = cx.read(|cx| {
        let p = view.read(cx).post("600", cx).unwrap();
        view.read(cx).menu_entries(&p, cx)
    });
    let labels_600: Vec<String> = entries_600
        .iter()
        .filter_map(|entry| match entry {
            MenuEntry::Item(item) => Some(item.label.to_string()),
            _ => None,
        })
        .collect();
    assert!(
        labels_600.contains(&"Remove favorite GIF".to_string()),
        "{labels_600:?}"
    );
    assert!(
        labels_600.contains(&"Open media library".to_string()),
        "{labels_600:?}"
    );

    // 602: only a spoiled GIF -> no Favorite GIF or Media library action.
    let entries_602 = cx.read(|cx| {
        let p = view.read(cx).post("602", cx).unwrap();
        view.read(cx).menu_entries(&p, cx)
    });
    let labels_602: Vec<String> = entries_602
        .iter()
        .filter_map(|entry| match entry {
            MenuEntry::Item(item) => Some(item.label.to_string()),
            _ => None,
        })
        .collect();
    assert!(
        !labels_602.iter().any(|l| l.contains("GIF")),
        "{labels_602:?}"
    );
    assert!(
        !labels_602.iter().any(|l| l.contains("library")),
        "{labels_602:?}"
    );

    // 601: two visible GIFs -> submenu with two entries.
    let has_submenu = cx.read(|cx| {
        let p = view.read(cx).post("601", cx).unwrap();
        view.read(cx).menu_entries(&p, cx).iter().any(|entry| {
            matches!(entry, MenuEntry::Item(item) if item.label == "Favorite GIF" && item.submenu.len() == 2)
        })
    });
    assert!(has_submenu);

    // Triggering "gif:0" emits FavoriteGif for dog.gif; "library" emits OpenMediaLibrary.
    cx.update(|window, cx| {
        view.update(cx, |view, cx| {
            view.act(&"600".into(), "gif:0", Point::default(), window, cx);
            view.act(&"600".into(), "library", Point::default(), window, cx);
        });
    });
    cx.run_until_parked();
    let emitted = events.borrow();
    assert!(matches!(
        emitted.first(),
        Some(ConversationEvent::FavoriteGif(gif)) if gif.url == "https://media.tenor.com/abc/dog.gif"
    ));
    assert!(matches!(
        emitted.get(1),
        Some(ConversationEvent::OpenMediaLibrary)
    ));
}

#[gpui::test]
fn embeds_and_attachments_convert_to_expected_media_kinds(cx: &mut TestAppContext) {
    let dir = temp_dir("kinds");
    let png = dir.join("shot.png");
    let gif = dir.join("anim.gif");
    let mp4 = dir.join("clip.mp4");
    std::fs::write(&png, png_bytes(16, 12)).unwrap();
    std::fs::write(&gif, animation::test_gif(&[40, 40])).unwrap();
    std::fs::write(&mp4, b"synthetic").unwrap();

    let mut p = post("700", "");
    p.synthetic = true;
    p.attachments = vec![
        Attachment {
            id: "1".into(),
            name: "shot.png".into(),
            url: png.to_str().unwrap().into(),
            content_type: "image/png".into(),
            width: 320,
            height: 180,
            ..Default::default()
        },
        Attachment {
            id: "2".into(),
            name: "anim.gif".into(),
            url: gif.to_str().unwrap().into(),
            content_type: "image/gif".into(),
            width: 160,
            height: 80,
            ..Default::default()
        },
        Attachment {
            id: "3".into(),
            name: "clip.mp4".into(),
            url: mp4.to_str().unwrap().into(),
            content_type: "video/mp4".into(),
            width: 320,
            height: 180,
            ..Default::default()
        },
    ];
    let (_, _, list, _, cx) =
        open_conversation(vec![p], Settings::default(), MediaServices::default(), cx);
    let kinds: Vec<(MediaKind, bool)> = cx.read(|cx| {
        let list = list.read(cx);
        let row = list.message(list.index_of("700").unwrap()).unwrap();
        row.parts
            .iter()
            .filter_map(|part| match part {
                Part::Media(m) => Some((m.kind, m.is_animated())),
                _ => None,
            })
            .collect()
    });
    assert_eq!(
        kinds,
        vec![
            (MediaKind::Picture, false),
            (MediaKind::Picture, true),
            (MediaKind::Video, false),
        ]
    );
    let mp4_source = media::Source::file(mp4.to_str().unwrap()).unwrap();
    assert!(!cx.read(|cx| media::requested(&mp4_source, cx)));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn animated_emoji_play_in_messages_and_reactions_while_seen(cx: &mut TestAppContext) {
    let loader = Rc::new(FakeLoader::default());
    *loader.answer_gif.borrow_mut() = Some(animation::test_gif(&[100, 100]));
    let services = MediaServices {
        loader: Some(loader.clone()),
        engine: None,
    };
    cx.update(|cx| media::allow_icons(true, true, cx));
    let mut reacted = post("901", "plain");
    reacted.reactions = vec![aaacord_types::Reaction {
        name: "party".into(),
        id: Some("456".into()),
        count: 2,
        mine: false,
        animated: true,
    }];
    for (message, address) in [
        (
            post("900", "hi <a:wave:123>"),
            "https://cdn.discordapp.com/emojis/123.gif?size=64",
        ),
        (reacted, "https://cdn.discordapp.com/emojis/456.gif?size=64"),
    ] {
        let (store, _, list, _, cx) =
            open_conversation(vec![message], Settings::default(), services.clone(), cx);
        cx.update(|window, _| window.activate_window());
        draw(cx);
        draw(cx);
        assert!(loader.picture_requests().contains(&address.to_string()));
        let emoji = media::Source::Icon(address.into());
        let image = cx
            .update(|_, cx| media::get(&emoji, cx))
            .expect("the emoji has loaded");
        assert_eq!(image.frame_count(), 2, "every frame is kept");
        let shown = |cx: &mut VisualTestContext| cx.read(|cx| crate::motion::shown(&image, cx));
        assert!(cx.read(crate::motion::is_ticking), "drawn, so it plays");
        let first = shown(cx);
        // It redraws by itself, and books the frame after that.
        let redrawn = Rc::new(std::cell::Cell::new(0));
        let count = redrawn.clone();
        let _watch = cx.update(|_, cx| cx.observe(&list, move |_, _| count.set(count.get() + 1)));
        cx.executor().advance_clock(Duration::from_millis(100));
        assert_ne!(shown(cx), first, "the next frame follows");
        assert!(redrawn.get() > 0);
        draw(cx);
        assert!(cx.read(crate::motion::is_ticking));

        // Behind another window nothing is redrawn.
        cx.deactivate_window();
        cx.executor().advance_clock(Duration::from_millis(500));
        draw(cx);
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(!cx.read(crate::motion::is_ticking));
        cx.update(|window, _| window.activate_window());
        draw(cx);
        assert!(cx.read(crate::motion::is_ticking));

        // Nor once it is no longer in the conversation.
        store.update(cx, |store, cx| {
            store.edit([], cx, |space, _| {
                space.room_mut(ROOM).expect("art room").messages.clear();
            });
        });
        cx.update(|window, _| window.remove_window());
        cx.executor().advance_clock(Duration::from_millis(500));
        cx.run_until_parked();
        assert!(!cx.read(crate::motion::is_ticking));
    }
}
