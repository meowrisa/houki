//! The views against a recording sink, a fake engine and a fake loader. Every source,
//! picture and file here is made up: nothing is captured, listed, played or fetched.

use super::*;
use crate::{calls::CallCenter, messages::parts::MediaKind, store::Store};
use aaacord_session::calls::contract::{
    CallCmd, CallSnapshot, CallState, CallTarget, CallUpdate, Participant, Phase, StreamPhase,
    StreamState,
};
use aaacord_state::Settings;
use aaacord_types::media::{CaptureKind, CaptureSource, Picture};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, IntoElement, Modifiers,
    ParentElement as _, Render, Styled as _, Task, TestAppContext, VisualTestContext, Window,
    WindowVisibility, div, px, size,
};
use std::{
    cell::{Cell, RefCell},
    collections::HashSet,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

// ---- helpers ----

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| crate::init(cx, Default::default(), false));
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| {
        window.refresh();
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
}

/// What a screen reader would get from the window: every node's `aria` block. The rest of
/// the debug tree (element ids, source lines) is never read out.
fn spoken(cx: &mut VisualTestContext) -> String {
    cx.simulate_accessibility_activation();
    draw(cx);
    let tree = cx
        .update(|window, _| window.debug_a11y_tree_json())
        .expect("an accessibility tree");
    let mut out = String::new();
    let mut depth = 0usize;
    for line in tree.lines() {
        if depth == 0 && !line.trim_start().starts_with("\"aria\":") {
            continue;
        }
        out.push_str(line);
        out.push('\n');
        depth += line.matches('{').count();
        depth = depth.saturating_sub(line.matches('}').count());
    }
    assert!(!out.is_empty(), "nothing is spoken at all: {tree}");
    out
}

fn record<V, E>(view: &Entity<V>, cx: &mut VisualTestContext) -> Rc<RefCell<Vec<E>>>
where
    V: EventEmitter<E> + 'static,
    E: Clone + 'static,
{
    let log = Rc::new(RefCell::new(Vec::new()));
    let into = log.clone();
    cx.update(|_, cx| {
        cx.subscribe(view, move |_, event: &E, _| {
            into.borrow_mut().push(event.clone())
        })
        .detach();
    });
    log
}

fn notifications<V: 'static>(view: &Entity<V>, cx: &mut VisualTestContext) -> Rc<Cell<usize>> {
    let count = Rc::new(Cell::new(0));
    let into = count.clone();
    cx.update(|_, cx| {
        cx.observe(view, move |_, _| into.set(into.get() + 1))
            .detach();
    });
    count
}

/// Closes the window and lets the view be released, as a user closing it would.
fn close<V: 'static>(view: Entity<V>, cx: &mut VisualTestContext) {
    cx.update(|window, _| window.remove_window());
    drop(view);
    TestAppContext::update(cx, |_| {});
    cx.run_until_parked();
}

fn tag(command: &CallCmd) -> String {
    match command {
        CallCmd::ListSources => "list".into(),
        CallCmd::Thumbnail { source, max } => {
            format!("thumbnail {} {}x{}", source.handle, max.0, max.1)
        }
        CallCmd::Preview { source, options } => format!(
            "preview {} {}p{} cursor={}",
            source.handle, options.height, options.fps, options.cursor
        ),
        CallCmd::GoLive {
            source,
            options,
            sound,
        } => format!(
            "golive {} {}p{} cursor={} sound={sound}",
            source.handle, options.height, options.fps, options.cursor
        ),
        CallCmd::PauseStream(paused) => format!("pause {paused}"),
        CallCmd::StopStream => "stop".into(),
        CallCmd::Watch { owner } => format!("watch {owner}"),
        CallCmd::StopWatching { owner: None } => "stop watching all".into(),
        CallCmd::StopWatching { owner: Some(owner) } => format!("stop watching {owner}"),
        CallCmd::StreamVolume { owner, percent } => format!("volume {owner} {percent}"),
        other => format!("unexpected {other:?}"),
    }
}

struct Rig {
    center: Entity<CallCenter>,
    sent: Rc<RefCell<Vec<String>>>,
}

impl Rig {
    fn new(cx: &mut TestAppContext) -> Self {
        init(cx);
        let center = cx.new(|_| CallCenter::default());
        let sent = Rc::new(RefCell::new(Vec::new()));
        let log = sent.clone();
        center.update(cx, |center, cx| {
            center.connect(
                "9".into(),
                Some(Box::new(move |command| {
                    log.borrow_mut().push(tag(&command))
                })),
                cx,
            );
        });
        Self { center, sent }
    }

    fn offline(cx: &mut TestAppContext) -> Self {
        init(cx);
        Self {
            center: cx.new(|_| CallCenter::default()),
            sent: Rc::default(),
        }
    }

    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.sent.borrow_mut())
    }

    fn apply(&self, update: CallUpdate, cx: &mut VisualTestContext) {
        self.center
            .update(cx, |center, cx| center.apply(update, cx));
        cx.run_until_parked();
    }
}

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

fn stream(owner: &str, phase: StreamPhase) -> StreamState {
    StreamState {
        owner: owner.into(),
        phase,
        source: None,
        sound: false,
        viewers: Vec::new(),
        size: None,
    }
}

fn snapshot(sharing: Option<StreamState>, watching: Option<StreamState>) -> CallUpdate {
    CallUpdate::Snapshot(Arc::new(CallSnapshot {
        call: Some(joined()),
        sharing,
        watching: watching.into_iter().collect(),
        ..CallSnapshot::default()
    }))
}

fn source(kind: CaptureKind, handle: isize, title: &str) -> CaptureSource {
    CaptureSource {
        kind,
        handle,
        process: handle as u32,
        title: title.into(),
        detail: "made up".into(),
    }
}

fn pixels(width: u32, height: u32, value: u8) -> Picture {
    Picture::new(
        width,
        height,
        vec![value; width as usize * height as usize * 4],
    )
    .expect("a picture")
}

/// A folder of made-up files, removed at the end of the test.
struct Files(PathBuf);

impl Files {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("aaacord-video-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&path).expect("a temporary folder");
        Self(path)
    }

    fn png(&self, name: &str, width: u32, height: u32) -> PathBuf {
        let path = self.0.join(name);
        image::RgbaImage::from_pixel(width, height, image::Rgba([40, 90, 160, 255]))
            .save(&path)
            .expect("a picture file");
        path
    }

    /// The fake engine opens nothing, so any bytes will do.
    fn video(&self, name: &str) -> PathBuf {
        let path = self.0.join(name);
        std::fs::write(&path, b"not really a video").expect("a file");
        path
    }
}

impl Drop for Files {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[derive(Default)]
struct FakeLoader {
    asked: RefCell<Vec<String>>,
    file: Option<PathBuf>,
}

impl MediaLoader for FakeLoader {
    fn picture(&self, address: &str, _: &mut App) -> Task<Option<Loaded>> {
        self.asked.borrow_mut().push(address.into());
        Task::ready(Some(Loaded {
            image: crate::art::from_rgba(image::RgbaImage::new(8, 8)),
            original: None,
        }))
    }

    fn file(&self, address: &str, _: &mut App) -> Task<Option<PathBuf>> {
        self.asked.borrow_mut().push(address.into());
        Task::ready(self.file.clone())
    }
}

#[derive(Clone, Default)]
struct Fake {
    log: Rc<RefCell<Vec<String>>>,
    status: Rc<RefCell<PlaybackStatus>>,
    picture: Rc<RefCell<Option<Picture>>>,
    changed: Rc<RefCell<Option<Changed>>>,
}

impl Fake {
    fn take(&self) -> Vec<String> {
        std::mem::take(&mut self.log.borrow_mut())
    }

    fn engine(&self) -> Engine {
        let fake = self.clone();
        Rc::new(move || Box::new(Running(fake.clone())))
    }

    fn change(&self, cx: &mut VisualTestContext) {
        self.status.borrow_mut().position += Duration::from_millis(33);
        let changed = self.changed.borrow().clone();
        changed.expect("an open engine")();
        cx.run_until_parked();
    }
}

struct Running(Fake);

impl Playback for Running {
    fn open(
        &mut self,
        _: &Path,
        options: OpenOptions,
        changed: Changed,
    ) -> Result<(), gpui::SharedString> {
        self.0.log.borrow_mut().push(format!(
            "open looping={} muted={}",
            options.looping, options.muted
        ));
        *self.0.changed.borrow_mut() = Some(changed);
        *self.0.status.borrow_mut() = PlaybackStatus {
            ready: true,
            duration: Some(Duration::from_secs(60)),
            ..PlaybackStatus::default()
        };
        Ok(())
    }
    fn play(&mut self) {
        self.0.log.borrow_mut().push("play".into());
        self.0.status.borrow_mut().playing = true;
    }
    fn pause(&mut self) {
        self.0.log.borrow_mut().push("pause".into());
        self.0.status.borrow_mut().playing = false;
    }
    fn seek(&mut self, to: Duration) {
        self.0
            .log
            .borrow_mut()
            .push(format!("seek {}", to.as_secs()));
        self.0.status.borrow_mut().position = to;
    }
    fn set_looping(&mut self, looping: bool) {
        self.0.log.borrow_mut().push(format!("looping {looping}"));
    }
    fn set_volume(&mut self, volume: f32) {
        self.0
            .log
            .borrow_mut()
            .push(format!("volume {}", (volume * 100.).round()));
    }
    fn set_muted(&mut self, muted: bool) {
        self.0.log.borrow_mut().push(format!("muted {muted}"));
    }
    fn set_visible(&mut self, visible: bool) {
        self.0.log.borrow_mut().push(format!("visible {visible}"));
    }
    fn status(&self) -> PlaybackStatus {
        self.0.status.borrow().clone()
    }
    fn take_picture(&mut self) -> Option<Picture> {
        self.0.picture.borrow_mut().take()
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.log.borrow_mut().push("drop".into());
    }
}

fn setup(fake: &Fake) -> PlayerSetup {
    PlayerSetup {
        engine: Some(fake.engine()),
        loader: None,
        autoplay_gifs: false,
        shown: true,
        revealed: false,
    }
}

fn player(
    item: MediaItem,
    setup: PlayerSetup,
    cx: &mut TestAppContext,
) -> (Entity<MediaPlayer>, &mut VisualTestContext) {
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(item, setup, window, cx));
    cx.simulate_resize(size(px(520.), px(340.)));
    draw(cx);
    (view, cx)
}

// ---- pictures ----

#[gpui::test]
fn six_hundred_pictures_leave_one_image(cx: &mut TestAppContext) {
    init(cx);
    let (view, cx) = cx.add_window_view(|window, cx| PictureView::new("Test", window, cx));
    let mut made = Vec::new();
    for n in 0..600u32 {
        let picture = pixels(1280, 720, (n % 251) as u8);
        view.update(cx, |view, cx| view.set(Some(picture), cx));
        draw(cx);
        made.push(view.read_with(cx, |view, _| Arc::downgrade(view.image().expect("drawn"))));
    }
    assert_eq!(view.read_with(cx, |view, _| view.uploads()), 600);
    assert_eq!(made.iter().filter(|w| w.upgrade().is_some()).count(), 1);
    view.update(cx, |view, cx| view.set(None, cx));
    draw(cx);
    assert_eq!(made.iter().filter(|w| w.upgrade().is_some()).count(), 0);
}

#[gpui::test]
fn a_hidden_window_is_not_redrawn_and_uploads_nothing(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (viewer, ref mut cx) = viewer(&rig, true, cx);
    rig.apply(snapshot(None, Some(stream("7", StreamPhase::Live))), cx);
    rig.apply(watched_picture("7", 1), cx);
    draw(cx);
    let picture = viewer.read_with(cx, |viewer, _| viewer.picture("7").unwrap().clone());
    let uploads = picture.read_with(cx, |p, _| p.uploads());
    assert_eq!(uploads, 1);
    cx.simulate_visibility_change(WindowVisibility::Hidden);
    cx.run_until_parked();
    let views = notifications(&viewer, cx);
    let pictures = notifications(&picture, cx);
    for n in 2..12 {
        rig.apply(watched_picture("7", n), cx);
    }
    assert_eq!((views.get(), pictures.get()), (0, 0));
    assert_eq!(picture.read_with(cx, |p, _| p.uploads()), 1);
    cx.simulate_visibility_change(WindowVisibility::Visible);
    draw(cx);
    // Only the newest of the ten is ever uploaded.
    assert_eq!(picture.read_with(cx, |p, _| p.uploads()), 2);
}

// ---- capture picker ----

fn listing() -> Vec<CaptureSource> {
    let mut sources = vec![
        source(CaptureKind::Monitor, 1, "Display 1"),
        source(CaptureKind::Monitor, 2, "Display 2"),
    ];
    sources.extend((0..60).map(|n| source(CaptureKind::Window, 100 + n, &format!("App {n}"))));
    sources
}

#[gpui::test]
fn opening_the_picker_lists_once_and_asks_only_for_visible_thumbnails(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let center = rig.center.clone();
    let (picker, cx) = cx.add_window_view(|window, cx| CapturePicker::new(center, window, cx));
    cx.simulate_resize(size(px(780.), px(560.)));
    draw(cx);
    assert_eq!(rig.take(), ["list"]);
    rig.apply(CallUpdate::Sources(listing()), cx);
    draw(cx);
    draw(cx);
    let mut asked = rig.take();
    asked.sort();
    assert_eq!(asked, ["thumbnail 1 184x104", "thumbnail 2 184x104"]);
    picker.update(cx, |picker, cx| picker.set_tab(PickerTab::Applications, cx));
    draw(cx);
    draw(cx);
    let asked = rig.take();
    assert!(
        (3..=20).contains(&asked.len()),
        "only what is on screen: {asked:?}"
    );
    assert_eq!(
        asked.len(),
        asked.iter().collect::<HashSet<_>>().len(),
        "once each"
    );
    draw(cx);
    assert!(rig.take().is_empty());
}

#[gpui::test]
fn the_picker_works_from_the_keyboard_and_drops_closed_sources(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let center = rig.center.clone();
    let (picker, cx) = cx.add_window_view(|window, cx| CapturePicker::new(center, window, cx));
    let events = record::<_, PickerEvent>(&picker, cx);
    cx.simulate_resize(size(px(780.), px(560.)));
    rig.apply(CallUpdate::Sources(listing()), cx);
    draw(cx);
    // From the search box into the grid, one to the right, and choose.
    cx.simulate_keystrokes("down");
    draw(cx);
    cx.simulate_keystrokes("right");
    draw(cx);
    cx.simulate_keystrokes("enter");
    assert_eq!(
        *events.borrow(),
        [PickerEvent::Chosen(listing()[1].clone())]
    );
    let mut fewer = listing();
    fewer.remove(1);
    rig.apply(CallUpdate::Sources(fewer), cx);
    assert_eq!(picker.read_with(cx, |p, cx| p.selected(cx)), None);
    events.borrow_mut().clear();
    picker.update(cx, |picker, cx| picker.confirm(cx));
    assert!(events.borrow().is_empty());
    cx.simulate_keystrokes("escape");
    assert_eq!(*events.borrow(), [PickerEvent::Cancelled]);
    assert!(
        rig.take()
            .iter()
            .all(|c| c == "list" || c.starts_with("thumbnail"))
    );
}

/// The one entry of a desktop that asks by itself.
fn chooser() -> CaptureSource {
    CaptureSource {
        kind: CaptureKind::Monitor,
        handle: 1,
        process: CaptureSource::CHOOSER,
        title: "Choose a screen or window…".into(),
        detail: "Screen or window".into(),
    }
}

#[gpui::test]
fn the_system_chooser_is_one_entry_ready_to_confirm(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let center = rig.center.clone();
    let (picker, cx) = cx.add_window_view(|window, cx| CapturePicker::new(center, window, cx));
    let events = record::<_, PickerEvent>(&picker, cx);
    cx.simulate_resize(size(px(780.), px(560.)));
    rig.apply(CallUpdate::Sources(vec![chooser()]), cx);
    draw(cx);
    draw(cx);
    assert_eq!(rig.take(), ["list"], "there is no thumbnail to ask for");
    let text = spoken(cx);
    assert!(!text.contains("Applications"), "{text}");
    assert!(text.contains("Choose a screen or window"), "{text}");
    cx.simulate_keystrokes("enter");
    assert_eq!(*events.borrow(), [PickerEvent::Chosen(chooser())]);
}

// ---- Go Live ----

#[gpui::test]
fn a_chooser_source_goes_live_only_once_it_has_a_picture(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = go_live(&rig, cx);
    rig.apply(snapshot(None, None), cx);
    view.update_in(cx, |view, window, cx| view.chosen(chooser(), window, cx));
    assert_eq!(rig.take(), ["preview 1 1080p60 cursor=true"]);
    view.update(cx, |view, cx| view.go_live(cx));
    assert!(rig.take().is_empty(), "nothing is chosen yet");

    let previewing = |source: Option<CaptureSource>| {
        CallUpdate::Snapshot(Arc::new(CallSnapshot {
            call: Some(joined()),
            previewing: source,
            ..CallSnapshot::default()
        }))
    };
    rig.apply(previewing(Some(chooser())), cx);
    rig.apply(CallUpdate::SharedPicture(pixels(8, 8, 1)), cx);
    assert_eq!(
        view.read_with(cx, |v, _| v.subject()),
        "the chosen screen or window"
    );
    view.update(cx, |view, cx| view.go_live(cx));
    assert_eq!(rig.take(), ["golive 1 1080p60 cursor=true sound=false"]);
}

#[gpui::test]
fn a_refused_chooser_source_is_forgotten(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = go_live(&rig, cx);
    rig.apply(snapshot(None, None), cx);
    view.update_in(cx, |view, window, cx| view.chosen(chooser(), window, cx));
    let previewing = CallUpdate::Snapshot(Arc::new(CallSnapshot {
        call: Some(joined()),
        previewing: Some(chooser()),
        ..CallSnapshot::default()
    }));
    rig.apply(previewing, cx);
    rig.apply(
        CallUpdate::Failed("Nothing was chosen to share.".into()),
        cx,
    );
    rig.apply(snapshot(None, None), cx);
    assert_eq!(view.read_with(cx, |v, _| v.source().cloned()), None);
    rig.take();
    view.update(cx, |view, cx| view.go_live(cx));
    close(view, cx);
    assert!(rig.take().is_empty(), "there is nothing to stop");
}

fn go_live(rig: &Rig, cx: &mut TestAppContext) -> (Entity<GoLiveView>, VisualTestContext) {
    let center = rig.center.clone();
    let settings = Settings {
        go_live_height: 1080,
        go_live_fps: 60,
        ..Settings::default()
    };
    let (view, cx) =
        cx.add_window_view(|window, cx| GoLiveView::new(center, &settings, window, cx));
    cx.simulate_resize(size(px(784.), px(540.)));
    draw(cx);
    (view, cx.clone())
}

#[gpui::test]
fn sharing_starts_only_from_the_go_live_click(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = go_live(&rig, cx);
    assert!(rig.take().is_empty(), "opening sends nothing");
    view.update(cx, |view, cx| view.go_live(cx));
    assert!(rig.take().is_empty(), "no source");
    let first = source(CaptureKind::Window, 5, "Editor");
    view.update_in(cx, |view, window, cx| view.chosen(first, window, cx));
    assert_eq!(
        rig.take(),
        ["thumbnail 5 640x360", "preview 5 1080p60 cursor=true"]
    );
    view.update(cx, |view, cx| view.go_live(cx));
    assert!(rig.take().is_empty(), "not in a voice channel");
    rig.apply(snapshot(None, None), cx);
    view.update(cx, |view, cx| view.set_sound(true, cx));
    // Another source turns sound off again: it is a new thing to consent to.
    let second = source(CaptureKind::Monitor, 6, "Display 1");
    view.update_in(cx, |view, window, cx| view.chosen(second, window, cx));
    assert!(!view.read_with(cx, |v, _| v.sound()));
    rig.take();
    view.update(cx, |view, cx| {
        view.set_cursor(false, cx);
        view.go_live(cx);
        view.go_live(cx);
    });
    assert_eq!(
        rig.take(),
        [
            "preview 6 1080p60 cursor=false",
            "golive 6 1080p60 cursor=false sound=false",
        ]
    );
}

#[gpui::test]
fn pause_is_sent_once_and_closing_while_live_stops(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = go_live(&rig, cx);
    rig.apply(snapshot(None, None), cx);
    view.update_in(cx, |view, window, cx| {
        view.chosen(source(CaptureKind::Monitor, 6, "Display 1"), window, cx);
        view.go_live(cx);
    });
    rig.apply(snapshot(Some(stream("9", StreamPhase::Live)), None), cx);
    rig.take();
    view.update(cx, |view, cx| {
        view.toggle_pause(cx);
        view.toggle_pause(cx);
    });
    assert_eq!(rig.take(), ["pause true"]);
    rig.apply(snapshot(Some(stream("9", StreamPhase::Paused)), None), cx);
    view.update(cx, |view, cx| view.toggle_pause(cx));
    assert_eq!(rig.take(), ["pause false"]);
    // Closing the window, not pressing a button.
    close(view, cx);
    assert_eq!(rig.take(), ["stop"]);
}

#[gpui::test]
fn stop_is_sent_once_and_an_ended_stream_is_not_stopped_again(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = go_live(&rig, cx);
    let events = record::<_, GoLiveEvent>(&view, cx);
    rig.apply(snapshot(Some(stream("9", StreamPhase::Live)), None), cx);
    view.update(cx, |view, cx| view.close(cx));
    close(view, cx);
    assert_eq!(rig.take(), ["stop"]);
    assert_eq!(*events.borrow(), [GoLiveEvent::Close]);
}

#[gpui::test]
fn a_stream_that_ends_closes_the_window_without_a_command(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = go_live(&rig, cx);
    let events = record::<_, GoLiveEvent>(&view, cx);
    rig.apply(snapshot(Some(stream("9", StreamPhase::Live)), None), cx);
    rig.apply(snapshot(None, None), cx);
    close(view, cx);
    assert!(rig.take().is_empty());
    assert_eq!(*events.borrow(), [GoLiveEvent::Ended]);
}

#[gpui::test]
fn choosing_a_source_is_what_lists_them(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = go_live(&rig, cx);
    rig.apply(snapshot(None, None), cx);
    view.update_in(cx, |view, window, cx| view.choose_source(window, cx));
    draw(cx);
    assert_eq!(rig.take(), ["list"]);
    view.update(cx, |view, cx| view.go_live(cx));
    assert!(rig.take().is_empty(), "not while choosing");
    // Escape from the search box closes the picker, not the window.
    let events = record::<_, GoLiveEvent>(&view, cx);
    cx.simulate_keystrokes("escape");
    draw(cx);
    assert!(view.read_with(cx, |v, _| v.picker().is_none()));
    assert!(events.borrow().is_empty());
}

#[gpui::test]
fn without_an_engine_everything_is_disabled_and_nothing_is_sent(cx: &mut TestAppContext) {
    let rig = Rig::offline(cx);
    let center = rig.center.clone();
    let (view, cx) =
        cx.add_window_view(|window, cx| GoLiveView::new(center, &Settings::default(), window, cx));
    draw(cx);
    view.update_in(cx, |view, window, cx| {
        assert_eq!(view.blocked(cx), Some(UNAVAILABLE));
        view.chosen(source(CaptureKind::Monitor, 1, "Display"), window, cx);
        view.go_live(cx);
        view.toggle_pause(cx);
    });
    let center = rig.center.clone();
    let (picker, cx) = cx.add_window_view(|window, cx| CapturePicker::new(center, window, cx));
    draw(cx);
    picker.update(cx, |picker, cx| {
        picker.refresh(cx);
        picker.confirm(cx);
    });
    let (viewer, ref mut cx) = viewer(&rig, true, cx);
    viewer.update(cx, |viewer, cx| {
        viewer.set_volume("7", 10, cx);
        assert_eq!(viewer.state("7", cx), ViewerState::Unavailable);
        assert_eq!(viewer.volume_of("7"), Some(100), "nothing is faked");
    });
    assert!(rig.take().is_empty());
}

// ---- stream viewer ----

fn watched_picture(owner: &str, value: u8) -> CallUpdate {
    CallUpdate::WatchedPicture {
        owner: owner.into(),
        picture: pixels(16, 9, value),
    }
}

fn store(cx: &mut TestAppContext) -> Entity<Store> {
    cx.new(|_| Store::demo(Settings::default(), None))
}

/// A viewer in a window of its usual size, with the stream of "7" asked for if `asked`.
fn viewer(
    rig: &Rig,
    asked: bool,
    cx: &mut TestAppContext,
) -> (Entity<StreamViewer>, VisualTestContext) {
    let (store, center) = (store(cx), rig.center.clone());
    let (view, cx) = cx.add_window_view(|window, cx| {
        let mut view = StreamViewer::new(store, center, Look::default(), window, cx);
        if asked {
            view.show("7".into(), window, cx);
        }
        view
    });
    cx.simulate_resize(size(px(784.), px(540.)));
    draw(cx);
    (view, cx.clone())
}

/// Two people share, one more is in the call, and the listed streams are watched.
fn crowd(watching: &[&str]) -> CallUpdate {
    let person = |id: &str, streaming| Participant {
        id: id.into(),
        speaking: false,
        muted: false,
        deafened: false,
        streaming,
        volume: 100,
    };
    CallUpdate::Snapshot(Arc::new(CallSnapshot {
        call: Some(CallState {
            participants: vec![person("5", false), person("7", true), person("8", true)],
            ..joined()
        }),
        watching: watching
            .iter()
            .map(|id| stream(id, StreamPhase::Live))
            .collect(),
        ..CallSnapshot::default()
    }))
}

fn state(view: &Entity<StreamViewer>, owner: &str, cx: &mut VisualTestContext) -> ViewerState {
    view.read_with(cx, |v, cx| v.state(owner, cx))
}

fn owners(view: &Entity<StreamViewer>, cx: &mut VisualTestContext) -> Vec<String> {
    view.read_with(cx, |v, _| v.owners().map(ToString::to_string).collect())
}

/// How wide a tile is drawn, or zero when it is not.
fn wide(tile: &'static str, cx: &mut VisualTestContext) -> f32 {
    draw(cx);
    cx.debug_bounds(tile).map_or(0., |b| b.size.width.as_f32())
}

fn click(tile: &'static str, cx: &mut VisualTestContext) {
    draw(cx);
    let bounds = cx.debug_bounds(tile).expect("a drawn tile");
    cx.simulate_mouse_move(bounds.center(), None, Modifiers::default());
    cx.simulate_click(bounds.center(), Modifiers::default());
    draw(cx);
}

#[gpui::test]
fn the_viewer_sends_exactly_what_the_user_asks(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    assert!(rig.take().is_empty(), "opening sends nothing");
    assert_eq!(state(&view, "7", cx), ViewerState::Waiting);
    rig.apply(snapshot(None, Some(stream("7", StreamPhase::Live))), cx);
    assert_eq!(state(&view, "7", cx), ViewerState::Waiting);
    rig.apply(watched_picture("7", 3), cx);
    assert_eq!(state(&view, "7", cx), ViewerState::Live);
    rig.apply(snapshot(None, Some(stream("7", StreamPhase::Paused))), cx);
    assert_eq!(state(&view, "7", cx), ViewerState::Paused);
    draw(cx);
    cx.simulate_keystrokes("m");
    cx.simulate_keystrokes("m");
    view.update(cx, |view, cx| view.set_volume("7", 500, cx));
    assert_eq!(rig.take(), ["volume 7 0", "volume 7 100", "volume 7 200"]);
    cx.simulate_keystrokes("escape");
    assert_eq!(rig.take(), ["stop watching all"]);
    close(view, cx);
    assert!(rig.take().is_empty(), "not stopped twice");
}

#[gpui::test]
fn closing_the_viewer_stops_every_stream(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, false, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    close(view, cx);
    assert_eq!(rig.take(), ["stop watching all"]);
}

#[gpui::test]
fn the_view_closes_with_its_last_stream(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    let events = record::<_, ViewerEvent>(&view, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    rig.apply(watched_picture("7", 3), cx);
    rig.apply(crowd(&["8"]), cx);
    assert_eq!(owners(&view, cx), ["8"]);
    assert!(events.borrow().is_empty(), "the other carries on");
    // The large stream went, so the one that is left takes its place.
    assert!(wide("stream-8", cx) > 700.);
    rig.apply(crowd(&[]), cx);
    assert_eq!(state(&view, "8", cx), ViewerState::Ended);
    assert_eq!(*events.borrow(), [ViewerEvent::Ended]);
    close(view, cx);
    assert!(rig.take().is_empty());
}

#[gpui::test]
fn one_stream_is_large_and_the_others_are_small_until_switched(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    let large = wide("stream-7", cx);
    let small = wide("stream-8", cx);
    assert!(large > 700., "{large}");
    assert!(small > 50. && small < 200., "{small}");
    assert!(wide("person-5", cx) < 200.);

    // A click changes places.
    click("stream-8", cx);
    assert_eq!((wide("stream-8", cx), wide("stream-7", cx)), (large, small));
    // Another on the large one shows everything the same size, and so does G.
    click("stream-8", cx);
    let same = wide("stream-8", cx);
    assert_eq!(same, wide("stream-7", cx));
    assert_eq!(same, wide("person-5", cx));
    assert!(same > small && same < large);
    cx.simulate_keystrokes("g");
    assert_eq!(wide("stream-7", cx), large);

    // Two large ones side by side, and back.
    view.update(cx, |v, cx| v.toggle_beside(Tile::Stream("8".into()), cx));
    let beside = wide("stream-7", cx);
    assert_eq!(beside, wide("stream-8", cx));
    assert!(beside > 300. && beside < large, "{beside}");
    assert!(wide("person-5", cx) < 200.);
    view.update(cx, |v, cx| v.toggle_beside(Tile::Stream("7".into()), cx));
    assert_eq!(wide("stream-8", cx), large);

    // Whoever shares is there as their stream only.
    assert_eq!(wide("person-8", cx), 0.);
    // A person can be the large one as well.
    click("person-5", cx);
    assert_eq!(wide("person-5", cx), large);
    // Hiding the people leaves a stream in its place.
    view.update(cx, |v, cx| v.toggle_people(cx));
    assert_eq!(wide("person-5", cx), 0.);
    assert_eq!(wide("stream-7", cx), large);
    assert!(rig.take().is_empty(), "arranging sends nothing");
}

#[gpui::test]
fn a_double_click_takes_the_clicked_stream_to_full_screen(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    draw(cx);
    let at = cx.debug_bounds("stream-7").expect("drawn").center();
    let press = |count, cx: &mut VisualTestContext| {
        cx.simulate_event(gpui::MouseDownEvent {
            position: at,
            click_count: count,
            ..Default::default()
        });
        cx.simulate_event(gpui::MouseUpEvent {
            position: at,
            click_count: count,
            ..Default::default()
        });
        draw(cx);
    };
    press(1, cx);
    press(2, cx);
    assert!(cx.update(|window, _| window.is_fullscreen()));
    let focus = view.read_with(cx, |v, _| v.look().focus.clone());
    assert_eq!(focus, [Tile::Stream("7".into())], "not all of them");
}

#[gpui::test]
fn tiles_change_places_from_the_keyboard(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    init(cx);
    let (store, center) = (store(cx), rig.center.clone());
    let slot = Rc::new(RefCell::new(None));
    let made = slot.clone();
    // Tab belongs to the root view.
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| StreamViewer::new(store, center, Look::default(), window, cx));
        *made.borrow_mut() = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let view: Entity<StreamViewer> = slot.take().expect("a view");
    cx.simulate_resize(size(px(784.), px(540.)));
    rig.apply(crowd(&["7", "8"]), cx);
    view.update(cx, |v, cx| v.toggle_grid(cx));
    let large = wide("stream-7", cx);
    view.update(cx, |v, cx| v.toggle_grid(cx));
    assert!(wide("stream-8", cx) < large);
    // Past the bar's three buttons and the first tile. Nothing unseen is in between.
    for _ in 0..5 {
        cx.simulate_keystrokes("tab");
        draw(cx);
    }
    let press = |cx: &mut VisualTestContext| {
        cx.simulate_keystrokes("enter");
        // Clicks come on release, which `simulate_keystrokes` does not send.
        let keystroke = gpui::Keystroke::parse("enter").expect("a key");
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
    };
    press(cx);
    assert_eq!(wide("stream-8", cx), large);
    // The tile kept the keyboard, and so did the view.
    press(cx);
    assert!(wide("stream-8", cx) < large);
    cx.simulate_keystrokes("g");
    view.update(cx, |v, cx| v.toggle_focus(Tile::Stream("8".into()), cx));
    assert!(wide("stream-7", cx) < 200.);
}

#[gpui::test]
fn a_stream_that_is_not_watched_is_offered_and_asked_for_once(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    let events = record::<_, ViewerEvent>(&view, cx);
    rig.apply(crowd(&["7"]), cx);
    let tile = {
        draw(cx);
        cx.debug_bounds("stream-8").expect("an offered stream")
    };
    // Nothing happens by pointing at it.
    cx.simulate_mouse_move(tile.center(), None, Modifiers::default());
    assert!(events.borrow().is_empty());
    // The button is over the name.
    let button = gpui::point(tile.center().x, tile.top() + px(14.));
    cx.simulate_click(button, Modifiers::default());
    assert_eq!(*events.borrow(), [ViewerEvent::Watch("8".into())]);
    assert!(rig.take().is_empty(), "the host sends it");
    view.update_in(cx, |v, window, cx| v.show("8".into(), window, cx));
    assert_eq!(owners(&view, cx), ["7", "8"]);
    assert!(wide("stream-8", cx) > 700.);
    // Refused: it goes, and the first one is back.
    rig.apply(CallUpdate::Failed("This stream is full.".into()), cx);
    assert_eq!(owners(&view, cx), ["7"]);
    assert!(wide("stream-7", cx) > 700.);
    assert!(!events.borrow().contains(&ViewerEvent::Ended));
}

#[gpui::test]
fn streams_are_stopped_and_muted_one_by_one(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    let events = record::<_, ViewerEvent>(&view, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    draw(cx);
    // The bar is about the large one.
    cx.simulate_keystrokes("m");
    assert_eq!(rig.take(), ["volume 7 0"]);
    // Without one, it is about all of them: first silence, then sound.
    cx.simulate_keystrokes("escape");
    assert!(rig.take().is_empty(), "one key press never stops several");
    cx.simulate_keystrokes("m");
    assert_eq!(rig.take(), ["volume 8 0"]);
    cx.simulate_keystrokes("m");
    assert_eq!(rig.take(), ["volume 7 100", "volume 8 100"]);
    cx.simulate_keystrokes("escape");
    assert!(rig.take().is_empty());

    view.update(cx, |v, cx| v.stop("7", cx));
    assert_eq!(rig.take(), ["stop watching 7"]);
    // A snapshot from before the engine heard does not bring it back.
    rig.apply(crowd(&["7", "8"]), cx);
    assert_eq!(owners(&view, cx), ["8"]);
    rig.apply(crowd(&["8"]), cx);
    assert!(events.borrow().is_empty());
    // Asked for again, it is shown again.
    view.update_in(cx, |v, window, cx| v.show("7".into(), window, cx));
    rig.apply(crowd(&["8", "7"]), cx);
    assert_eq!(owners(&view, cx), ["8", "7"]);
    view.update(cx, |v, cx| {
        v.stop("7", cx);
        v.stop("8", cx);
    });
    assert_eq!(rig.take(), ["stop watching 7", "stop watching all"]);
    assert_eq!(*events.borrow(), [ViewerEvent::Close]);
}

#[gpui::test]
fn a_moved_view_keeps_its_arrangement_and_volumes(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    view.update(cx, |v, cx| {
        v.set_volume("8", 40, cx);
        v.toggle_mute("8", cx);
        v.toggle_people(cx);
        v.toggle_focus(Tile::Stream("8".into()), cx);
    });
    rig.take();
    let look = view.read_with(cx, |v, _| v.look().clone());
    view.update(cx, |v, _| v.detach());
    close(view, cx);
    assert!(rig.take().is_empty(), "the streams carry on");
    let (store, center) = (store(cx), rig.center.clone());
    let (view, cx) =
        cx.add_window_view(|window, cx| StreamViewer::new(store, center, look, window, cx));
    cx.simulate_resize(size(px(784.), px(540.)));
    assert!(wide("stream-8", cx) > 700.);
    assert_eq!(wide("person-5", cx), 0.);
    assert_eq!(view.read_with(cx, |v, _| v.volume_of("8")), Some(0));
    view.update(cx, |v, cx| v.toggle_mute("8", cx));
    assert_eq!(rig.take(), ["volume 8 40"]);
}

#[gpui::test]
fn full_screen_controls_come_with_the_pointer_and_go_when_it_rests(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    cx.update(|window, _| window.toggle_fullscreen());
    draw(cx);
    assert!(cx.update(|window, _| window.is_fullscreen()));
    let awake = |cx: &mut VisualTestContext| view.read_with(cx, |v, _| v.awake());
    assert!(!awake(cx));
    assert_eq!(wide("stream-8", cx), 0., "only the large stream");
    let at = |x: f32| gpui::point(px(x), px(200.));
    cx.simulate_mouse_move(at(100.), None, Modifiers::default());
    assert!(awake(cx));
    assert!(wide("stream-8", cx) > 0.);
    cx.executor().advance_clock(AWAKE / 2);
    cx.simulate_mouse_move(at(120.), None, Modifiers::default());
    cx.executor().advance_clock(AWAKE / 2);
    cx.run_until_parked();
    assert!(awake(cx), "the pointer moved meanwhile");
    cx.executor().advance_clock(AWAKE);
    cx.run_until_parked();
    assert!(!awake(cx));
    assert_eq!(wide("stream-8", cx), 0.);
    cx.simulate_keystrokes("escape");
    assert!(!cx.update(|window, _| window.is_fullscreen()));
    assert!(rig.take().is_empty());
}

#[gpui::test]
fn a_small_stream_uploads_fewer_pixels(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    rig.apply(crowd(&["7", "8"]), cx);
    for owner in ["7", "8"] {
        rig.apply(
            CallUpdate::WatchedPicture {
                owner: owner.into(),
                picture: pixels(1280, 720, 5),
            },
            cx,
        );
    }
    let height = |owner: &str, cx: &mut VisualTestContext| {
        draw(cx);
        let picture = view.read_with(cx, |v, _| v.picture(owner).expect("watched").clone());
        picture.read_with(cx, |p, _| p.image().expect("drawn").size(0).height.0)
    };
    assert_eq!(height("7", cx), 720);
    assert!(height("8", cx) < 400);
    // Made large, the same picture is sharp at once.
    view.update(cx, |v, cx| v.toggle_focus(Tile::Stream("8".into()), cx));
    assert_eq!(height("8", cx), 720);
    assert!(height("7", cx) < 400);
}

#[gpui::test]
fn placement_choices_are_reported_to_the_host(cx: &mut TestAppContext) {
    let rig = Rig::new(cx);
    let (view, ref mut cx) = viewer(&rig, true, cx);
    let events = record::<_, ViewerEvent>(&view, cx);
    view.update(cx, |view, cx| view.toggle_placements(cx));
    draw(cx);
    cx.simulate_keystrokes("escape");
    assert!(
        !view.read_with(cx, |v, _| v.placing()),
        "escape closes the menu"
    );
    view.update(cx, |view, cx| view.place("Right", cx));
    assert_eq!(*events.borrow(), [ViewerEvent::Move("Right")]);
    assert!(rig.take().is_empty());
}

// ---- media player ----

#[gpui::test]
fn nothing_opens_until_play_and_the_controls_drive_the_engine(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("controls");
    let fake = Fake::default();
    let item = MediaItem::local("a", "clip.mp4", MediaKind::Video, files.video("clip.mp4"));
    let (view, cx) = player(item, setup(&fake), cx);
    assert!(fake.take().is_empty());
    view.update(cx, |view, cx| view.toggle(cx));
    assert_eq!(
        fake.take(),
        ["open looping=false muted=false", "visible true", "play"]
    );
    draw(cx);
    view.update_in(cx, |view, window, cx| {
        window.focus(&view.focus_handle_for_tests(), cx);
    });
    draw(cx);
    cx.simulate_keystrokes("space");
    cx.simulate_keystrokes("k");
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("left");
    cx.simulate_keystrokes("end");
    cx.simulate_keystrokes("home");
    cx.simulate_keystrokes("m");
    cx.simulate_keystrokes("l");
    cx.simulate_keystrokes("down");
    assert_eq!(
        fake.take(),
        [
            "pause",
            "play",
            "seek 5",
            "seek 10",
            "seek 5",
            "seek 60",
            "seek 0",
            "muted true",
            "looping true",
            "volume 90",
            "muted false",
        ]
    );
    cx.simulate_keystrokes("f");
    assert!(view.read_with(cx, |v, _| v.fullscreen()));
    assert!(cx.update(|window, _| window.is_fullscreen()));
    draw(cx);
    cx.simulate_keystrokes("escape");
    assert!(!cx.update(|window, _| window.is_fullscreen()));
}

#[gpui::test]
fn gif_videos_autoplay_muted_only_when_the_settings_allow(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("gif");
    let fake = Fake::default();
    let gif = MediaItem::local(
        "g",
        "loop.mp4",
        MediaKind::GifVideo,
        files.video("loop.mp4"),
    );
    let allowed = PlayerSetup {
        autoplay_gifs: true,
        ..setup(&fake)
    };
    let (_view, cx) = player(gif.clone(), allowed.clone(), cx);
    draw(cx);
    assert_eq!(
        fake.take(),
        ["open looping=true muted=true", "visible true", "play"]
    );
    // A video with sound never starts by itself.
    let video = MediaItem::local("v", "talk.mp4", MediaKind::Video, files.video("talk.mp4"));
    let (_video, cx) =
        cx.add_window_view(|window, cx| MediaPlayer::new(video, allowed, window, cx));
    draw(cx);
    assert!(fake.take().is_empty());
    let off = setup(&fake);
    let (_still, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(gif, off, window, cx));
    draw(cx);
    draw(cx);
    assert!(fake.take().is_empty());
}

#[test]
fn gif_autoplay_follows_the_c_sharp_gate() {
    let on = Settings {
        remote_images: true,
        ..Settings::default()
    };
    assert!(gif_autoplays(&on, true));
    assert!(!gif_autoplays(&on, false), "offline");
    assert!(
        !gif_autoplays(&Settings::default(), true),
        "remote images off"
    );
    for off in [
        Settings {
            low_data: true,
            ..on.clone()
        },
        Settings {
            images: false,
            ..on.clone()
        },
    ] {
        assert!(!gif_autoplays(&off, true));
    }
}

#[gpui::test]
fn a_covered_video_is_not_opened_fetched_shown_or_named(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("covered");
    let fake = Fake::default();
    let loader = Rc::new(FakeLoader {
        file: Some(files.video("fetched.mp4")),
        ..FakeLoader::default()
    });
    let mut item = MediaItem::new(
        "s",
        "SPOILER_zebra.mp4",
        MediaKind::GifVideo,
        Location::Remote("https://cdn.invalid/SPOILER_zebra.mp4".into()),
    );
    item.poster = Location::Remote("https://cdn.invalid/zebra-poster.png".into());
    let setup = PlayerSetup {
        loader: Some(loader.clone()),
        autoplay_gifs: true,
        ..setup(&fake)
    };
    let (view, cx) = player(item, setup, cx);
    let events = record::<_, PlayerEvent>(&view, cx);
    let tree = spoken(cx);
    assert!(tree.contains("Reveal spoiler GIF"), "{tree}");
    assert!(!tree.to_lowercase().contains("zebra"), "{tree}");
    view.update_in(cx, |view, window, cx| {
        view.play(cx);
        view.pause(cx);
        view.toggle_fullscreen(window, cx);
        assert!(!view.fullscreen());
    });
    draw(cx);
    assert!(fake.take().is_empty());
    assert!(loader.asked.borrow().is_empty());
    view.update(cx, |view, cx| view.reveal(cx));
    draw(cx);
    assert_eq!(*events.borrow(), [PlayerEvent::Revealed("s".into())]);
    assert!(fake.take().contains(&"play".to_string()));
    assert_eq!(loader.asked.borrow().len(), 2);
}

#[gpui::test]
fn hidden_and_scrolled_away_players_stop_decoding(cx: &mut TestAppContext) {
    struct Host {
        player: Entity<MediaPlayer>,
        on_screen: bool,
    }
    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let mut body = div().size_full();
            if self.on_screen {
                body = body.child(self.player.clone());
            }
            body
        }
    }
    init(cx);
    let files = Files::new("hidden");
    let fake = Fake::default();
    let item = MediaItem::local("a", "clip.mp4", MediaKind::Video, files.video("clip.mp4"));
    let setup = setup(&fake);
    let (host, cx) = cx.add_window_view(|window, cx| Host {
        player: cx.new(|cx| MediaPlayer::new(item, setup, window, cx)),
        on_screen: true,
    });
    let view = host.read_with(cx, |host, _| host.player.clone());
    view.update(cx, |view, cx| view.play(cx));
    draw(cx);
    fake.take();

    cx.simulate_visibility_change(WindowVisibility::Hidden);
    cx.run_until_parked();
    assert_eq!(fake.take(), ["visible false"]);
    cx.simulate_visibility_change(WindowVisibility::Visible);
    draw(cx);
    assert_eq!(fake.take(), ["visible true"]);

    view.update(cx, |view, cx| view.set_visible(false, cx));
    assert_eq!(fake.take(), ["visible false"]);
    view.update(cx, |view, cx| view.set_visible(true, cx));
    assert_eq!(fake.take(), ["visible true"]);

    // Drawn frames keep it going however long it plays.
    for _ in 0..80 {
        fake.change(cx);
        draw(cx);
    }
    assert!(fake.take().is_empty());

    host.update(cx, |host, cx| {
        host.on_screen = false;
        cx.notify();
    });
    draw(cx);
    for _ in 0..40 {
        fake.change(cx);
    }
    assert_eq!(fake.take(), ["visible false"]);
    host.update(cx, |host, cx| {
        host.on_screen = true;
        cx.notify();
    });
    draw(cx);
    assert_eq!(fake.take(), ["visible true"]);
}

#[gpui::test]
fn remote_video_needs_a_loader_and_errors_release_the_engine(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("remote");
    let fake = Fake::default();
    let item = MediaItem::new(
        "r",
        "clip.mp4",
        MediaKind::Video,
        Location::Remote("https://cdn.invalid/clip.mp4".into()),
    );
    let (view, cx) = player(item.clone(), setup(&fake), cx);
    view.update(cx, |view, cx| {
        assert_eq!(view.unplayable().as_deref(), Some("Not downloaded."));
        view.play(cx);
    });

    assert!(fake.take().is_empty());
    let tree = spoken(cx);
    assert!(tree.contains("Not downloaded."), "{tree}");
    assert!(
        !tree.contains("Play") && !tree.contains("Seek"),
        "no dead controls: {tree}"
    );

    let loader = Rc::new(FakeLoader {
        file: Some(files.video("clip.mp4")),
        ..FakeLoader::default()
    });
    let with = PlayerSetup {
        loader: Some(loader.clone()),
        ..setup(&fake)
    };
    let (view, cx) = cx.add_window_view(|window, cx| MediaPlayer::new(item, with, window, cx));
    draw(cx);
    assert!(loader.asked.borrow().is_empty(), "only on the click");
    // Pausing while it downloads keeps it from starting.
    view.update(cx, |view, cx| {
        view.play(cx);
        view.pause(cx);
    });
    draw(cx);
    assert!(fake.take().is_empty());
    loader.asked.borrow_mut().clear();
    view.update(cx, |view, cx| view.play(cx));
    draw(cx);
    assert_eq!(loader.asked.borrow().len(), 1);
    fake.take();
    fake.status.borrow_mut().error = Some("Video unavailable.".into());
    fake.change(cx);
    assert_eq!(fake.take(), ["drop"]);
    assert_eq!(
        view.read_with(cx, |v, _| v.unplayable()).as_deref(),
        Some("Video unavailable.")
    );
}

#[gpui::test]
fn a_released_player_drops_its_engine(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("released");
    let fake = Fake::default();
    let item = MediaItem::local("a", "clip.mp4", MediaKind::Video, files.video("clip.mp4"));
    let (view, cx) = player(item, setup(&fake), cx);
    view.update(cx, |view, cx| view.play(cx));
    fake.take();
    close(view, cx);
    assert_eq!(fake.take(), ["drop"]);
}

// ---- lightbox ----

fn lightbox(
    items: Vec<MediaItem>,
    index: usize,
    options: LightboxOptions,
    cx: &mut TestAppContext,
) -> (Entity<Lightbox>, &mut VisualTestContext) {
    let (view, cx) =
        cx.add_window_view(|window, cx| Lightbox::new(items, index, options, window, cx));
    cx.simulate_resize(size(px(700.), px(500.)));
    draw(cx);
    draw(cx);
    (view, cx)
}

#[gpui::test]
fn browsing_skips_spoilers_videos_and_unloaded_pictures(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("browse");
    let loader = Rc::new(FakeLoader::default());
    let items = vec![
        MediaItem::local(
            "a",
            "one.png",
            MediaKind::Picture,
            files.png("one.png", 40, 30),
        ),
        MediaItem::local(
            "s",
            "SPOILER_zebra.png",
            MediaKind::Picture,
            files.png("SPOILER_zebra.png", 40, 30),
        ),
        MediaItem::new(
            "r",
            "far.png",
            MediaKind::Picture,
            Location::Remote("https://cdn.invalid/far.png".into()),
        ),
        MediaItem::local("v", "clip.mp4", MediaKind::Video, files.video("clip.mp4")),
        MediaItem::local(
            "d",
            "two.png",
            MediaKind::Picture,
            files.png("two.png", 40, 30),
        ),
    ];
    let options = LightboxOptions {
        loader: Some(loader.clone()),
        ..LightboxOptions::default()
    };
    let (view, cx) = lightbox(items, 0, options, cx);
    assert_eq!(view.read_with(cx, |v, _| v.state()), LightboxState::Shown);
    assert_eq!(
        view.read_with(cx, |v, _| v.title()),
        "one.png   ·   1 / 2 - Houki"
    );
    cx.simulate_keystrokes("right");
    draw(cx);
    assert_eq!(view.read_with(cx, |v, _| v.index()), 4);
    cx.simulate_keystrokes("right");
    draw(cx);
    assert_eq!(view.read_with(cx, |v, _| v.index()), 0);
    assert!(loader.asked.borrow().is_empty(), "stepping fetches nothing");
}

#[gpui::test]
fn a_covered_picture_is_not_read_named_copied_or_spoken(cx: &mut TestAppContext) {
    init(cx);
    let loader = Rc::new(FakeLoader::default());
    let items = vec![
        MediaItem::new(
            "s",
            "zebra.png",
            MediaKind::Picture,
            Location::Remote("https://cdn.invalid/zebra.png".into()),
        )
        .spoiler(true),
    ];
    let options = LightboxOptions {
        loader: Some(loader.clone()),
        ..LightboxOptions::default()
    };
    let (view, cx) = lightbox(items, 0, options, cx);
    let events = record::<_, LightboxEvent>(&view, cx);
    assert_eq!(view.read_with(cx, |v, _| v.state()), LightboxState::Covered);
    assert_eq!(view.read_with(cx, |v, _| v.title()), "Image - Houki");
    let tree = spoken(cx);
    assert!(tree.contains("Reveal spoiler image"), "{tree}");
    assert!(!tree.to_lowercase().contains("zebra"), "{tree}");
    view.update(cx, |view, cx| {
        assert!(!view.has_bytes());
        view.copy(cx);
        view.save(cx);
    });
    assert!(loader.asked.borrow().is_empty());
    view.update(cx, |view, cx| view.reveal(cx));
    draw(cx);
    assert_eq!(*events.borrow(), [LightboxEvent::Revealed("s".into())]);
    assert_eq!(view.read_with(cx, |v, _| v.state()), LightboxState::Shown);
    assert_eq!(loader.asked.borrow().len(), 1);
    // The loader gave no original, so there is still nothing to copy or save.
    assert!(!view.read_with(cx, |v, _| v.has_bytes()));
}

#[gpui::test]
fn copy_and_save_use_the_original_bytes(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("save");
    let path = files.png("one.png", 40, 30);
    let original = std::fs::read(&path).expect("the file");
    let items = vec![MediaItem::local("a", "one.png", MediaKind::Picture, &path)];
    let (view, cx) = lightbox(items, 0, LightboxOptions::default(), cx);
    assert!(view.read_with(cx, |v, _| v.has_bytes()));
    view.update(cx, |view, cx| view.copy(cx));
    cx.run_until_parked();
    let copied = cx.read_from_clipboard().expect("a clipboard item");
    let gpui::ClipboardEntry::Image(image) = &copied.entries()[0] else {
        panic!("not an image");
    };
    assert_eq!(image.bytes, original);
    let target = files.0.join("saved.png");
    view.update(cx, |view, cx| view.save(cx));
    let chosen = target.clone();
    cx.simulate_new_path_selection(move |_| Some(chosen));
    cx.run_until_parked();
    assert_eq!(std::fs::read(&target).expect("saved"), original);
}

#[gpui::test]
fn zoom_fits_without_enlarging_and_pan_stays_inside(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("zoom");
    let items = vec![MediaItem::local(
        "a",
        "wide.png",
        MediaKind::Picture,
        files.png("wide.png", 1000, 200),
    )];
    let (view, cx) = lightbox(items, 0, LightboxOptions::default(), cx);
    assert!((view.read_with(cx, |v, _| v.scale()) - 0.7).abs() < 0.001);
    cx.simulate_keystrokes("1");
    assert_eq!(view.read_with(cx, |v, _| v.scale()), 1.);
    view.update(cx, |view, cx| {
        view.drag_by(gpui::point(px(900.), px(50.)), cx)
    });
    assert_eq!(
        view.read_with(cx, |v, _| v.pan()),
        gpui::point(px(150.), px(0.))
    );
    for _ in 0..20 {
        cx.simulate_keystrokes("+");
    }
    assert_eq!(view.read_with(cx, |v, _| v.scale()), 8.);
    cx.simulate_keystrokes("0");
    assert!(view.read_with(cx, |v, _| v.fitted()));
}

#[gpui::test]
fn a_hidden_title_and_a_missing_loader_say_nothing_more(cx: &mut TestAppContext) {
    init(cx);
    let items = vec![MediaItem::new(
        "r",
        "private.png",
        MediaKind::Picture,
        Location::Remote("https://cdn.invalid/private.png".into()),
    )];
    let options = LightboxOptions {
        hide_title: true,
        ..LightboxOptions::default()
    };
    let (view, cx) = lightbox(items, 0, options, cx);
    assert_eq!(view.read_with(cx, |v, _| v.title()), "Image - Houki");
    assert_eq!(
        view.read_with(cx, |v, _| v.state()),
        LightboxState::Unavailable
    );
    assert!(!view.read_with(cx, |v, _| v.has_bytes()));
}

// ---- library ----

fn entries(files: &Files) -> Vec<LibraryEntry> {
    let cat = LibraryEntry::new(MediaItem::local(
        "cat",
        "cat wave",
        MediaKind::Gif,
        files.png("cat.png", 20, 20),
    ));
    let zebra = LibraryEntry::new(
        MediaItem::new(
            "zebra",
            "zebra secret",
            MediaKind::Gif,
            Location::Remote("https://cdn.invalid/zebra.gif".into()),
        )
        .spoiler(true),
    );
    let mut dog = LibraryEntry::new(MediaItem::new(
        "dog",
        "good boy",
        MediaKind::Gif,
        Location::Remote("https://cdn.invalid/dog.gif".into()),
    ));
    dog.tags = vec!["puppy".into()];
    dog.source = "tenor".into();
    vec![cat, zebra, dog.clone(), dog]
}

#[gpui::test]
fn the_library_searches_opens_and_never_tells_on_a_spoiler(cx: &mut TestAppContext) {
    init(cx);
    let files = Files::new("library");
    let loader = Rc::new(FakeLoader::default());
    let sections = vec![LibrarySection {
        id: "favorites".into(),
        name: "Favorites".into(),
        entries: entries(&files),
    }];
    let options = LibraryOptions {
        loader: Some(loader.clone()),
        ..LibraryOptions::default()
    };
    let (view, cx) =
        cx.add_window_view(|window, cx| MediaLibrary::new(sections, options, window, cx));
    cx.simulate_resize(size(px(720.), px(480.)));
    let events = record::<_, LibraryEvent>(&view, cx);
    draw(cx);
    draw(cx);
    assert_eq!(*loader.asked.borrow(), ["https://cdn.invalid/dog.gif"]);
    let tree = spoken(cx);
    assert!(tree.contains("Hidden spoiler"), "{tree}");
    assert!(!tree.contains("zebra"), "{tree}");

    let search = view.read_with(cx, |v, _| v.search().clone());
    let found = |text: &str, cx: &mut VisualTestContext| -> Vec<String> {
        search.update_in(cx, |input, window, cx| {
            input.set_value(text.to_string(), window, cx)
        });
        view.read_with(cx, |v, cx| {
            v.visible(cx)
                .iter()
                .map(|e| e.item.key.to_string())
                .collect()
        })
    };
    assert_eq!(found("", cx), ["cat", "zebra", "dog"], "once each");
    assert_eq!(found("PUPPY tenor", cx), ["dog"]);
    assert_eq!(found("puppy cat", cx), Vec::<String>::new());
    assert_eq!(found("zebra", cx), Vec::<String>::new());
    found("", cx);

    // Keyboard: into the grid, to the spoiler, reveal it, then open it.
    draw(cx);
    cx.simulate_keystrokes("down");
    cx.simulate_keystrokes("right");
    cx.simulate_keystrokes("f");
    assert!(
        events.borrow().is_empty(),
        "a covered entry is not kept unseen"
    );
    cx.simulate_keystrokes("enter");
    assert_eq!(*events.borrow(), [LibraryEvent::Revealed("zebra".into())]);
    cx.simulate_keystrokes("enter");
    cx.simulate_keystrokes("f");
    assert_eq!(
        events.borrow()[1..],
        [
            LibraryEvent::Open("zebra".into()),
            LibraryEvent::Favorite {
                key: "zebra".into(),
                on: true
            }
        ]
    );
    events.borrow_mut().clear();
    cx.simulate_keystrokes("escape");
    assert_eq!(*events.borrow(), [LibraryEvent::Close]);
    // From the search box, Escape first clears what was typed.
    events.borrow_mut().clear();
    search.update_in(cx, |input, window, cx| {
        input.set_value("cat", window, cx);
        input.focus(window, cx);
    });
    draw(cx);
    cx.simulate_keystrokes("escape");
    assert!(events.borrow().is_empty());
    assert_eq!(
        search.read_with(cx, |input, _| input.value().to_string()),
        ""
    );
    cx.simulate_keystrokes("escape");
    assert_eq!(*events.borrow(), [LibraryEvent::Close]);
}
