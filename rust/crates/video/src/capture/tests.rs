//! Engine behaviour against a platform the test drives by hand, and the public fake.

use super::engine::Engine;
use super::fake::FakeCapture;
use super::rules::{self, BLOCK};
use super::*;
use aaacord_types::media::CaptureKind;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, mpsc};

const WAIT: Duration = Duration::from_secs(10);
const NOTHING: Duration = Duration::from_millis(80);

#[derive(Default)]
struct World {
    window: Option<WindowState>,
    monitor: Option<Monitor>,
    /// Frames waiting to be read: size and a fill byte.
    frames: Vec<(u32, u32, u8)>,
    sound: Vec<Vec<i16>>,
    closed: bool,
    broken: bool,
    wake: Option<Arc<Signal>>,
    open_error: Option<MediaError>,
}

#[derive(Default)]
struct Hand {
    world: Arc<Mutex<World>>,
    /// Streams currently alive.
    open: Arc<AtomicU32>,
}

impl Hand {
    fn edit(&self, change: impl FnOnce(&mut World)) {
        let mut world = self.world.lock().unwrap();
        change(&mut world);
        if let Some(wake) = &world.wake {
            wake.set();
        }
    }
}

struct HandStream {
    world: Arc<Mutex<World>>,
    open: Arc<AtomicU32>,
}

impl Drop for HandStream {
    fn drop(&mut self) {
        self.open.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Frames for HandStream {
    fn newest(&mut self, take: &mut dyn FnMut(FrameView<'_>)) -> Result<bool, MediaError> {
        let frame = {
            let mut world = self.world.lock().unwrap();
            if world.broken {
                return Err(crate::fail("The graphics device was lost."));
            }
            let newest = world.frames.pop();
            world.frames.clear();
            newest
        };
        let Some((width, height, fill)) = frame else {
            return Ok(false);
        };
        let data = vec![fill; width as usize * height as usize * 4];
        take(FrameView {
            data: &data,
            stride: width as usize * 4,
            width,
            height,
            source: (width, height),
        });
        Ok(true)
    }
    fn closed(&self) -> bool {
        self.world.lock().unwrap().closed
    }
}

impl Samples for HandStream {
    fn read(&mut self, take: &mut dyn FnMut(&[i16])) -> Result<(), MediaError> {
        let (packets, broken) = {
            let mut world = self.world.lock().unwrap();
            (std::mem::take(&mut world.sound), world.broken)
        };
        for packet in packets {
            take(&packet);
        }
        if broken {
            return Err(crate::fail("The sound device changed."));
        }
        Ok(())
    }
}

impl Hand {
    fn stream(&self, wake: Arc<Signal>) -> Result<HandStream, MediaError> {
        let mut world = self.world.lock().unwrap();
        if let Some(error) = world.open_error.clone() {
            return Err(error);
        }
        world.wake = Some(wake);
        self.open.fetch_add(1, Ordering::SeqCst);
        Ok(HandStream {
            world: self.world.clone(),
            open: self.open.clone(),
        })
    }
}

impl Platform for Hand {
    fn own_process(&self) -> u32 {
        1
    }
    fn monitors(&self) -> Result<Vec<Monitor>, MediaError> {
        Ok(self
            .world
            .lock()
            .unwrap()
            .monitor
            .clone()
            .into_iter()
            .collect())
    }
    fn windows(&self) -> Result<Vec<Window>, MediaError> {
        Ok(vec![])
    }
    fn app_name(&self, _: u32) -> String {
        String::new()
    }
    fn window(&self, _: isize) -> Option<WindowState> {
        self.world.lock().unwrap().window
    }
    fn monitor(&self, handle: isize) -> Option<Monitor> {
        self.world
            .lock()
            .unwrap()
            .monitor
            .clone()
            .filter(|m| m.handle == handle)
    }
    fn still(&self, _: &CaptureSource) -> Option<Still> {
        Some(Still {
            data: vec![9; 640 * 480 * 4],
            width: 640,
            height: 480,
        })
    }
    fn video(
        &self,
        _: &CaptureSource,
        _: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Box<dyn Frames>, MediaError> {
        Ok(Box::new(self.stream(wake)?))
    }
    fn sound(&self, wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError> {
        Ok(Box::new(self.stream(wake)?))
    }
}

fn window_source() -> CaptureSource {
    CaptureSource {
        kind: CaptureKind::Window,
        handle: 77,
        process: 500,
        title: "A window".into(),
        detail: "An app".into(),
    }
}

fn present() -> WindowState {
    WindowState {
        process: 500,
        hidden_from_capture: false,
    }
}

fn engine() -> (Engine<Hand>, Arc<Hand>) {
    let hand = Arc::new(Hand::default());
    hand.edit(|w| w.window = Some(present()));
    (
        Engine {
            platform: hand.clone(),
        },
        hand,
    )
}

const OPTIONS: CaptureOptions = CaptureOptions {
    max_height: 360,
    fps: 60,
    cursor: false,
};

struct Run {
    capture: Option<Box<dyn Capture>>,
    pictures: mpsc::Receiver<Picture>,
    ended: mpsc::Receiver<MediaError>,
}

fn start(capture: &dyn ScreenCapture, source: &CaptureSource) -> Result<Run, MediaError> {
    let (picture_send, pictures) = mpsc::channel();
    let (end_send, ended) = mpsc::channel();
    let capture = capture.start(
        source,
        OPTIONS,
        Box::new(move |p| {
            let _ = picture_send.send(p);
        }),
        Box::new(move |e| {
            let _ = end_send.send(e);
        }),
    )?;
    Ok(Run {
        capture: Some(capture),
        pictures,
        ended,
    })
}

fn reason(run: &Run) -> String {
    run.ended.recv_timeout(WAIT).unwrap().0.to_string()
}

#[test]
fn frames_are_scaled_newest_first_and_stop_with_the_handle() {
    let (engine, hand) = engine();
    let mut run = start(&engine, &window_source()).unwrap();
    assert!(run.pictures.recv_timeout(NOTHING).is_err());
    hand.edit(|w| w.frames = vec![(1280, 720, 10), (1280, 720, 200)]);
    let picture = run.pictures.recv_timeout(WAIT).unwrap();
    assert_eq!((picture.width, picture.height), (640, 360));
    assert_eq!(&picture.bgra()[..4], [200, 200, 200, 255]);
    // The window was resized: the next picture follows it.
    hand.edit(|w| w.frames = vec![(301, 201, 7)]);
    let picture = run.pictures.recv_timeout(WAIT).unwrap();
    assert_eq!((picture.width, picture.height), (300, 200));
    assert_eq!(hand.open.load(Ordering::SeqCst), 1);
    run.capture = None;
    assert_eq!(
        hand.open.load(Ordering::SeqCst),
        0,
        "stream released on drop"
    );
    assert!(run.ended.try_recv().is_err(), "no end report when dropped");
    assert!(run.pictures.try_recv().is_err());
}

#[test]
fn a_window_is_never_replaced_by_something_else() {
    for (change, expected) in [
        (None, rules::WINDOW_CLOSED),
        (
            Some(WindowState {
                process: 501,
                hidden_from_capture: false,
            }),
            rules::WINDOW_CLOSED,
        ),
        (
            Some(WindowState {
                process: 500,
                hidden_from_capture: true,
            }),
            rules::HIDDEN_WINDOW,
        ),
    ] {
        let (engine, hand) = engine();
        let run = start(&engine, &window_source()).unwrap();
        // The frame that arrives with the change must not get out.
        hand.edit(|w| {
            w.window = change;
            w.frames = vec![(640, 360, 1)];
        });
        assert_eq!(reason(&run), expected);
        assert!(run.pictures.try_recv().is_err(), "{expected}");
        assert_eq!(hand.open.load(Ordering::SeqCst), 0);
    }
}

#[test]
fn starting_checks_identity_and_visibility() {
    for (state, source, expected) in [
        (None, window_source(), rules::WINDOW_GONE),
        (
            Some(WindowState {
                process: 9,
                hidden_from_capture: false,
            }),
            window_source(),
            rules::WINDOW_GONE,
        ),
        (
            Some(WindowState {
                process: 1,
                hidden_from_capture: false,
            }),
            CaptureSource {
                process: 1,
                ..window_source()
            },
            rules::WINDOW_GONE,
        ),
        (
            Some(WindowState {
                process: 500,
                hidden_from_capture: true,
            }),
            window_source(),
            rules::HIDDEN_WINDOW,
        ),
        (
            Some(present()),
            CaptureSource {
                handle: 0,
                ..window_source()
            },
            "The capture source has no window or display handle.",
        ),
    ] {
        let (engine, hand) = engine();
        hand.edit(|w| w.window = state);
        let error = start(&engine, &source).err().unwrap();
        assert_eq!(&*error.0, expected);
        assert!(engine.thumbnail(&source, (320, 180)).is_none());
        assert_eq!(hand.open.load(Ordering::SeqCst), 0, "nothing was opened");
    }
}

#[test]
fn a_display_must_still_be_the_one_chosen() {
    let (engine, hand) = engine();
    let monitor = Monitor {
        handle: 5,
        device: "D".into(),
        left: 0,
        top: 0,
        width: 2560,
        height: 1440,
        primary: true,
    };
    hand.edit(|w| w.monitor = Some(monitor.clone()));
    let source = engine.sources().unwrap().remove(0);
    let still = engine.thumbnail(&source, (320, 180)).unwrap();
    assert_eq!((still.width, still.height), (240, 180));
    let run = start(&engine, &source).unwrap();
    hand.edit(|w| w.monitor.as_mut().unwrap().width = 1920);
    assert_eq!(reason(&run), rules::DISPLAY_CHANGED);
    assert_eq!(
        &*start(&engine, &source).err().unwrap().0,
        rules::DISPLAY_CHANGED
    );
    let other = CaptureSource {
        handle: 6,
        ..source
    };
    assert!(start(&engine, &other).is_err());
}

#[test]
fn closing_errors_and_bad_sizes_end_once() {
    type Change = fn(&mut World);
    let cases: [(Change, &str); 3] = [
        (|w| w.closed = true, rules::WINDOW_CLOSED),
        (|w| w.broken = true, "The graphics device was lost."),
        (|w| w.frames = vec![(17_000, 1, 0)], rules::BAD_SIZE),
    ];
    for (change, expected) in cases {
        let (engine, hand) = engine();
        let run = start(&engine, &window_source()).unwrap();
        hand.edit(change);
        assert_eq!(reason(&run), expected);
        assert!(
            run.ended.recv_timeout(NOTHING).is_err(),
            "reported once, then the callback is gone"
        );
    }
}

#[test]
fn a_quiet_source_is_still_checked() {
    let (engine, hand) = engine();
    let run = start(&engine, &window_source()).unwrap();
    // No signal at all: the periodic check has to notice.
    hand.world.lock().unwrap().window = None;
    assert_eq!(reason(&run), rules::WINDOW_CLOSED);
}

#[test]
fn a_failed_open_is_returned_and_never_reported() {
    let (engine, hand) = engine();
    hand.edit(|w| w.open_error = Some(crate::fail("Windows couldn't capture this window.")));
    let error = start(&engine, &window_source()).err().unwrap();
    assert_eq!(&*error.0, "Windows couldn't capture this window.");
    assert!(
        engine
            .sound(Box::new(|_| {}), Box::new(|_| panic!("not started")))
            .is_err()
    );
}

#[test]
fn a_panicking_sink_ends_the_capture_instead_of_hanging() {
    let (engine, hand) = engine();
    let (send, ended) = mpsc::channel();
    let capture = engine
        .start(
            &window_source(),
            OPTIONS,
            Box::new(|_| panic!("sink failed (expected in this test)")),
            Box::new(move |e| {
                let _ = send.send(e);
            }),
        )
        .unwrap();
    hand.edit(|w| w.frames = vec![(64, 64, 0)]);
    assert!(ended.recv_timeout(WAIT).is_ok());
    drop(capture);
}

#[test]
fn a_stuck_sink_does_not_hold_up_the_owner_forever() {
    let (engine, hand) = engine();
    let (release, held) = mpsc::channel::<()>();
    let (entered_send, entered) = mpsc::channel();
    let capture = engine
        .start(
            &window_source(),
            OPTIONS,
            Box::new(move |_| {
                let _ = entered_send.send(());
                let _ = held.recv();
            }),
            Box::new(|_| {}),
        )
        .unwrap();
    hand.edit(|w| w.frames = vec![(64, 64, 0)]);
    entered.recv_timeout(WAIT).unwrap();
    let started = std::time::Instant::now();
    drop(capture);
    assert!(started.elapsed() < Duration::from_secs(5));
    // Once the sink returns, the worker finishes and releases its stream.
    drop(release);
    for _ in 0..500 {
        if hand.open.load(Ordering::SeqCst) == 0 {
            break;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(hand.open.load(Ordering::SeqCst), 0);
}

#[test]
fn the_handle_may_be_dropped_inside_a_callback() {
    let (engine, hand) = engine();
    let slot: Arc<Mutex<Option<Box<dyn Capture>>>> = Arc::default();
    let inside = slot.clone();
    let (send, ran) = mpsc::channel();
    let capture = engine
        .start(
            &window_source(),
            OPTIONS,
            Box::new(|_| {}),
            Box::new(move |_| {
                drop(inside.lock().unwrap().take());
                let _ = send.send(());
            }),
        )
        .unwrap();
    *slot.lock().unwrap() = Some(capture);
    hand.edit(|w| w.closed = true);
    ran.recv_timeout(WAIT).unwrap();
}

#[test]
fn sound_is_framed_and_ends_once() {
    let (engine, hand) = engine();
    let (send, blocks) = mpsc::channel();
    let (end_send, ended) = mpsc::channel();
    let capture = engine
        .sound(
            Box::new(move |b| {
                let _ = send.send(b.to_vec());
            }),
            Box::new(move |e| {
                let _ = end_send.send(e);
            }),
        )
        .unwrap();
    hand.edit(|w| w.sound = vec![vec![3; 1000], vec![3; BLOCK]]);
    let block = blocks.recv_timeout(WAIT).unwrap();
    assert_eq!(block, vec![3; BLOCK]);
    assert!(blocks.recv_timeout(NOTHING).is_err(), "a part block waits");
    hand.edit(|w| w.broken = true);
    assert_eq!(
        &*ended.recv_timeout(WAIT).unwrap().0,
        "The sound device changed."
    );
    drop(capture);
    assert_eq!(hand.open.load(Ordering::SeqCst), 0);
}

#[test]
fn the_fake_offers_a_display_and_a_window_with_moving_pictures() {
    let fake = FakeCapture::new(640, 360);
    let sources = fake.sources().unwrap();
    assert_eq!(sources.len(), 2);
    for source in &sources {
        let still = fake.thumbnail(source, (160, 90)).unwrap();
        assert_eq!((still.width, still.height), (160, 90));
        let run = start(&fake, source).unwrap();
        let first = run.pictures.recv_timeout(WAIT).unwrap();
        let second = run.pictures.recv_timeout(WAIT).unwrap();
        assert_eq!((first.width, first.height), (640, 360));
        assert_ne!(first.bgra(), second.bgra(), "it moves");
    }
}

#[test]
fn the_fake_ends_when_told_to() {
    let fake = FakeCapture::default();
    let source = fake.sources().unwrap().remove(1);

    fake.end_pictures_after(3, "The shared window closed.");
    let run = start(&fake, &source).unwrap();
    assert_eq!(reason(&run), "The shared window closed.");
    assert_eq!(run.pictures.try_iter().count(), 3);

    let fake = FakeCapture::default();
    let run = start(&fake, &source).unwrap();
    run.pictures.recv_timeout(WAIT).unwrap();
    fake.end_now("Gone.");
    assert_eq!(reason(&run), "Gone.");
    // Captures started afterwards are unaffected.
    let again = start(&fake, &source).unwrap();
    again.pictures.recv_timeout(WAIT).unwrap();

    fake.refuse_to_start("No.");
    assert_eq!(&*start(&fake, &source).err().unwrap().0, "No.");
}

#[test]
fn the_fake_hums_in_blocks() {
    let fake = FakeCapture::default();
    fake.end_sound_after(5, "Done.");
    let (send, blocks) = mpsc::channel();
    let (end_send, ended) = mpsc::channel();
    let _capture = fake
        .sound(
            Box::new(move |b| {
                let _ = send.send(b.to_vec());
            }),
            Box::new(move |e| {
                let _ = end_send.send(e);
            }),
        )
        .unwrap();
    assert_eq!(&*ended.recv_timeout(WAIT).unwrap().0, "Done.");
    let got: Vec<Vec<i16>> = blocks.try_iter().collect();
    assert_eq!(got.len(), 5);
    assert!(got.iter().all(|b| b.len() == BLOCK));
    assert!(got[0].iter().any(|&s| s > 5000) && got[0].iter().any(|&s| s < -5000));
}

#[test]
fn building_the_real_capture_does_nothing() {
    // Its methods look at the desktop and are deliberately not called.
    drop(crate::SystemCapture::new());
    drop(crate::SystemCapture::default());
}
