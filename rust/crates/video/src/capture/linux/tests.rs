//! What needs a display or a bus. Ignored, and only ever run against private ones: an
//! Xvfb with a window manager, a `dbus-daemon` and a PipeWire of the test's own.
//!
//! ```text
//! AAACORD_ALLOW_REAL_CAPTURE=1 HOUKI_TEST_DISPLAY=:77 cargo test -p aaacord-video x11_ -- --ignored
//! AAACORD_ALLOW_REAL_CAPTURE=1 HOUKI_TEST_PIPEWIRE=1 cargo test -p aaacord-video portal_ -- --ignored
//! ```

use super::{portal, x11};
use crate::capture::engine::Engine;
use crate::capture::rules;
use aaacord_types::media::{
    Capture, CaptureKind, CaptureOptions, CaptureSource, MediaError, Picture, ScreenCapture,
};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

const WAIT: Duration = Duration::from_secs(10);

fn allowed() {
    assert_eq!(
        std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref(),
        Ok("1"),
        "set AAACORD_ALLOW_REAL_CAPTURE=1 in a private environment"
    );
}

fn options(cursor: bool) -> CaptureOptions {
    CaptureOptions {
        max_height: 2160,
        fps: 30,
        cursor,
    }
}

/// A running capture and what comes out of it.
struct Running {
    capture: Box<dyn Capture>,
    pictures: mpsc::Receiver<Picture>,
    ended: mpsc::Receiver<MediaError>,
}

fn start(screen: &dyn ScreenCapture, source: &CaptureSource, cursor: bool) -> Running {
    let (send, pictures) = mpsc::channel();
    let (lost, ended) = mpsc::channel();
    let capture = screen
        .start(
            source,
            options(cursor),
            Box::new(move |picture| {
                let _ = send.send(picture);
            }),
            Box::new(move |error| {
                let _ = lost.send(error);
            }),
        )
        .unwrap();
    Running {
        capture,
        pictures,
        ended,
    }
}

impl Running {
    /// The first picture that satisfies `wanted`; `every` sees all of them on the way.
    fn until(&self, mut every: impl FnMut(&Picture), wanted: impl Fn(&Picture) -> bool) -> Picture {
        let limit = Instant::now() + WAIT;
        let mut last = None;
        while let Some(left) = limit.checked_duration_since(Instant::now()) {
            let Ok(picture) = self.pictures.recv_timeout(left) else {
                break;
            };
            every(&picture);
            if wanted(&picture) {
                return picture;
            }
            last = Some(picture);
        }
        if let Some(picture) = &last {
            save(picture, "unwanted");
        }
        panic!(
            "no such picture; ended: {:?}, last {:?}",
            self.ended.try_recv(),
            last.map(|p| (p.width, p.height, pixel(&p, p.width / 2, p.height / 2)))
        );
    }

    fn drain(&self, quiet: Duration) -> Vec<Picture> {
        std::iter::from_fn(|| self.pictures.recv_timeout(quiet).ok())
            .take(1000)
            .collect()
    }

    /// Pictures that arrive within `time`.
    fn count(&self, time: Duration) -> usize {
        let limit = Instant::now() + time;
        std::iter::from_fn(|| {
            let left = limit.checked_duration_since(Instant::now())?;
            self.pictures.recv_timeout(left).ok()
        })
        .count()
    }
}

/// Red, green and blue of a pixel.
fn pixel(picture: &Picture, x: u32, y: u32) -> [u8; 3] {
    let at = (y * picture.width + x) as usize * 4;
    let bgra = &picture.bgra()[at..at + 4];
    [bgra[2], bgra[1], bgra[0]]
}

fn count(picture: &Picture, colour: [u8; 3]) -> usize {
    picture
        .bgra()
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|p| [p[2], p[1], p[0]] == colour)
        .count()
}

/// With `HOUKI_TEST_SHOTS` set, keeps a picture to look at.
fn save(picture: &Picture, name: &str) {
    let Ok(folder) = std::env::var("HOUKI_TEST_SHOTS") else {
        return;
    };
    let mut out = format!("P6\n{} {}\n255\n", picture.width, picture.height).into_bytes();
    for p in picture.bgra().as_chunks::<4>().0 {
        out.extend_from_slice(&[p[2], p[1], p[0]]);
    }
    std::fs::write(format!("{folder}/{name}.ppm"), out).unwrap();
}

#[test]
fn a_named_wayland_session_is_never_captured_as_x11() {
    assert!(super::wayland(Some("wayland-0".as_ref())));
    assert!(!super::wayland(Some("".as_ref())));
    assert!(!super::wayland(None));
}

mod on_x11 {
    use super::*;
    use std::collections::HashMap;
    use std::sync::Mutex;
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
    use x11rb::protocol::randr::{ConnectionExt as _, MonitorInfo};
    use x11rb::protocol::xproto::{
        AtomEnum, ClientMessageEvent, ConfigureWindowAux, ConnectionExt as _, CreateGCAux,
        CreateWindowAux, EventMask, PropMode, Rectangle, StackMode, Window, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    const RED: [u8; 3] = [255, 0, 0];
    const GREEN: [u8; 3] = [0, 255, 0];
    const BLUE: [u8; 3] = [0, 0, 255];
    const BLACK: [u8; 3] = [0, 0, 0];

    fn display() -> String {
        allowed();
        let display = std::env::var("HOUKI_TEST_DISPLAY").expect("HOUKI_TEST_DISPLAY");
        assert!(
            !display.starts_with(":0"),
            "never the user's own display: {display}"
        );
        display
    }

    fn screen() -> Engine<x11::X11> {
        Engine {
            platform: Arc::new(x11::X11::new(Some(display()), 1)),
        }
    }

    /// Fill colour of each window that answers Expose.
    type Painted = Arc<Mutex<HashMap<Window, u32>>>;

    /// A client of its own with flat coloured windows. The server paints nothing for
    /// them: only what the client draws is there.
    struct Client {
        conn: Arc<RustConnection>,
        root: Window,
        painted: Painted,
        opened: Mutex<Vec<Window>>,
    }

    /// Also when a test fails, so that the next one starts with an empty screen.
    impl Drop for Client {
        fn drop(&mut self) {
            // Only the test that played compositing manager has anything to undo here.
            if let Ok(cookie) = self
                .conn
                .composite_unredirect_subwindows(self.root, Redirect::AUTOMATIC)
            {
                cookie.ignore_error();
            }
            for window in self.opened.lock().unwrap().drain(..) {
                if let Ok(cookie) = self.conn.destroy_window(window) {
                    cookie.ignore_error();
                }
            }
            let _ = self.conn.get_input_focus().map(|c| c.reply());
        }
    }

    fn paint(conn: &RustConnection, window: Window, colour: u32) {
        let gc = conn.generate_id().unwrap();
        conn.create_gc(gc, window, &CreateGCAux::new().foreground(colour))
            .unwrap();
        let all = Rectangle {
            x: 0,
            y: 0,
            width: 4000,
            height: 4000,
        };
        conn.poly_fill_rectangle(window, gc, &[all]).unwrap();
        conn.free_gc(gc).unwrap();
        conn.flush().unwrap();
    }

    impl Client {
        fn new() -> Self {
            let (conn, screen) = x11rb::connect(Some(&display())).unwrap();
            let root = conn.setup().roots[screen].root;
            let conn = Arc::new(conn);
            let painted: Painted = Arc::default();
            let (reader, colours) = (conn.clone(), painted.clone());
            std::thread::spawn(move || {
                while let Ok(event) = reader.wait_for_event() {
                    if let Event::Expose(e) = event
                        && let Some(&colour) = colours.lock().unwrap().get(&e.window)
                    {
                        paint(&reader, e.window, colour);
                    }
                }
            });
            Self {
                conn,
                root,
                painted,
                opened: Mutex::default(),
            }
        }

        fn atom(&self, name: &str) -> u32 {
            self.conn
                .intern_atom(false, name.as_bytes())
                .unwrap()
                .reply()
                .unwrap()
                .atom
        }

        /// Maps a window and waits until the window manager lists it. `repaints` is
        /// whether it draws itself again when asked.
        fn open(
            &self,
            title: &str,
            colour: u32,
            area: (i16, i16, u16, u16),
            repaints: bool,
        ) -> Window {
            let conn = &self.conn;
            let window = conn.generate_id().unwrap();
            let (x, y, width, height) = area;
            conn.create_window(
                0,
                window,
                self.root,
                x,
                y,
                width,
                height,
                0,
                WindowClass::INPUT_OUTPUT,
                0,
                &CreateWindowAux::new().event_mask(EventMask::EXPOSURE),
            )
            .unwrap();
            conn.change_property8(
                PropMode::REPLACE,
                window,
                self.atom("_NET_WM_NAME"),
                self.atom("UTF8_STRING"),
                title.as_bytes(),
            )
            .unwrap();
            conn.change_property8(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_CLASS,
                AtomEnum::STRING,
                b"test\0HoukiTest\0",
            )
            .unwrap();
            // A position the user asked for, which the window manager keeps.
            let mut hints = [0u32; 18];
            hints[0] = 1 | 2;
            hints[1] = x as u32;
            hints[2] = y as u32;
            conn.change_property32(
                PropMode::REPLACE,
                window,
                AtomEnum::WM_NORMAL_HINTS,
                AtomEnum::WM_SIZE_HINTS,
                &hints,
            )
            .unwrap();
            if repaints {
                self.painted.lock().unwrap().insert(window, colour);
            }
            conn.map_window(window).unwrap();
            conn.flush().unwrap();
            self.opened.lock().unwrap().push(window);
            let listed = self.atom("_NET_CLIENT_LIST");
            let limit = Instant::now() + WAIT;
            loop {
                let list: Vec<u32> = conn
                    .get_property(false, self.root, listed, AtomEnum::WINDOW, 0, 4096)
                    .unwrap()
                    .reply()
                    .unwrap()
                    .value32()
                    .map(|v| v.collect())
                    .unwrap_or_default();
                if list.contains(&window) {
                    break;
                }
                assert!(Instant::now() < limit, "no window manager lists {title}");
                std::thread::sleep(Duration::from_millis(20));
            }
            std::thread::sleep(Duration::from_millis(300));
            paint(conn, window, colour);
            self.settle();
            window
        }

        fn settle(&self) {
            self.conn.get_input_focus().unwrap().reply().unwrap();
            std::thread::sleep(Duration::from_millis(300));
        }

        fn configure(&self, window: Window, aux: ConfigureWindowAux) {
            self.conn.configure_window(window, &aux).unwrap();
            self.conn.flush().unwrap();
            self.settle();
        }

        fn raise(&self, window: Window) {
            let message = ClientMessageEvent::new(
                32,
                window,
                self.atom("_NET_ACTIVE_WINDOW"),
                [2, 0, 0, 0, 0],
            );
            self.to_manager(message);
            self.configure(
                window,
                ConfigureWindowAux::new().stack_mode(StackMode::ABOVE),
            );
        }

        fn to_manager(&self, message: ClientMessageEvent) {
            self.conn
                .send_event(
                    false,
                    self.root,
                    EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
                    message,
                )
                .unwrap();
            self.conn.flush().unwrap();
        }

        fn minimise(&self, window: Window) {
            // ICCCM: ask for IconicState.
            let change = self.atom("WM_CHANGE_STATE");
            self.to_manager(ClientMessageEvent::new(32, window, change, [3, 0, 0, 0, 0]));
            self.settle();
        }

        fn point(&self, x: i16, y: i16) {
            self.conn
                .warp_pointer(x11rb::NONE, self.root, 0, 0, 0, 0, x, y)
                .unwrap();
            self.conn.flush().unwrap();
            self.settle();
        }

        fn close(&self, window: Window) {
            self.painted.lock().unwrap().remove(&window);
            self.conn.destroy_window(window).unwrap();
            self.conn.flush().unwrap();
            self.settle();
        }
    }

    fn source(screen: &Engine<x11::X11>, title: &str) -> CaptureSource {
        screen
            .sources()
            .unwrap()
            .into_iter()
            .find(|s| &*s.title == title)
            .unwrap_or_else(|| panic!("{title} is not listed"))
    }

    fn monitor(screen: &Engine<x11::X11>) -> CaptureSource {
        screen.sources().unwrap().remove(0)
    }

    fn pure(picture: &Picture, colour: [u8; 3]) -> bool {
        count(picture, colour) == (picture.width * picture.height) as usize
    }

    /// Run alone (`--test-threads=1`): the screen is shared.
    #[test]
    #[ignore = "needs a private Xvfb with a window manager"]
    fn x11_windows_are_listed_topmost_first_and_never_our_own() {
        let client = Client::new();
        let screen = screen();
        let red = client.open("Red window", 0xFF0000, (40, 40, 300, 200), true);
        let green = client.open("Grün ✓", 0x00FF00, (200, 120, 300, 200), true);
        client.raise(green);
        let found = screen.sources().unwrap();
        assert_eq!(found[0].kind, CaptureKind::Monitor);
        assert!(found[0].detail.contains("800 × 600"), "{}", found[0].detail);
        let windows: Vec<_> = found
            .iter()
            .filter(|s| s.kind == CaptureKind::Window)
            .map(|s| (&*s.title, &*s.detail, s.process))
            .collect();
        let me = std::process::id();
        assert_eq!(
            windows,
            [("Grün ✓", "HoukiTest", me), ("Red window", "HoukiTest", me)]
        );
        let ours = Engine {
            platform: Arc::new(x11::X11::new(Some(display()), me)),
        };
        assert!(
            ours.sources()
                .unwrap()
                .iter()
                .all(|s| s.kind == CaptureKind::Monitor)
        );
        // Minimised windows stay on the list, with no picture to show.
        client.minimise(red);
        let minimised = source(&screen, "Red window");
        assert!(screen.thumbnail(&minimised, (184, 104)).is_none());
        client.close(red);
        client.close(green);
        assert_eq!(screen.sources().unwrap().len(), 1);
        assert!(
            screen.thumbnail(&minimised, (184, 104)).is_none(),
            "it is gone"
        );
    }

    #[test]
    #[ignore = "needs a private Xvfb with a window manager"]
    fn x11_a_covered_window_shows_itself_and_never_what_is_on_top() {
        let client = Client::new();
        let screen = screen();
        let red = client.open("Red window", 0xFF0000, (40, 60, 300, 200), true);
        let green = client.open("Green window", 0x00FF00, (200, 160, 300, 200), true);
        client.raise(green);
        let chosen = source(&screen, "Red window");

        let whole = start(&screen, &monitor(&screen), false);
        let picture = whole.until(|_| {}, |p| count(p, GREEN) == 300 * 200);
        assert!(count(&picture, RED) > 30_000 && count(&picture, RED) < 300 * 200);
        save(&picture, "monitor");
        drop(whole);

        let thumbnail = screen.thumbnail(&chosen, (300, 200)).unwrap();
        assert_eq!((thumbnail.width, thumbnail.height), (300, 200));
        assert_eq!(
            count(&thumbnail, GREEN),
            0,
            "nothing of the covering window"
        );
        assert!(count(&thumbnail, BLACK) > 5_000 && count(&thumbnail, RED) > 30_000);
        save(&thumbnail, "thumbnail-covered");

        let running = start(&screen, &chosen, false);
        let never_green = |p: &Picture| assert_eq!(count(p, GREEN), 0);
        let picture = running.until(never_green, |p| pure(p, RED));
        assert_eq!((picture.width, picture.height), (300, 200));
        save(&picture, "window-covered");

        // Moving the cover about changes nothing.
        client.configure(green, ConfigureWindowAux::new().x(60).y(70));
        for picture in running.drain(Duration::from_millis(300)) {
            assert!(pure(&picture, RED));
        }

        // Resized while covered.
        client.configure(red, ConfigureWindowAux::new().width(360).height(240));
        let picture = running.until(never_green, |p| {
            (p.width, p.height) == (360, 240) && pure(p, RED)
        });
        save(&picture, "window-resized");
        client.configure(red, ConfigureWindowAux::new().width(200).height(120));
        running.until(never_green, |p| {
            (p.width, p.height) == (200, 120) && pure(p, RED)
        });

        // Partly off the screen.
        client.configure(red, ConfigureWindowAux::new().x(700).y(500));
        running.drain(Duration::from_millis(300));
        client.configure(red, ConfigureWindowAux::new().width(320).height(200));
        running.until(never_green, |p| {
            (p.width, p.height) == (320, 200) && pure(p, RED)
        });
        client.configure(red, ConfigureWindowAux::new().x(40).y(60));
        running.drain(Duration::from_millis(300));

        // New drawing comes through while covered.
        client.painted.lock().unwrap().insert(red, 0x0000FF);
        paint(&client.conn, red, 0x0000FF);
        running.until(never_green, |p| pure(p, BLUE));

        // A still window sends nothing.
        running.drain(Duration::from_millis(300));
        assert_eq!(running.count(Duration::from_secs(1)), 0);

        // Minimised: quiet, not over. Restored: pictures again.
        client.minimise(red);
        running.drain(Duration::from_millis(300));
        assert_eq!(running.count(Duration::from_secs(1)), 0);
        assert!(running.ended.try_recv().is_err());
        client.conn.map_window(red).unwrap();
        client.raise(red);
        running.until(never_green, |p| pure(p, BLUE));

        client.close(red);
        assert_eq!(
            running.ended.recv_timeout(WAIT).unwrap().to_string(),
            rules::WINDOW_CLOSED
        );
        client.close(green);
    }

    #[test]
    #[ignore = "needs a private Xvfb with a window manager"]
    fn x11_what_a_window_never_redraws_stays_black() {
        let client = Client::new();
        let screen = screen();
        let mute = client.open("Mute window", 0xFF0000, (40, 60, 300, 200), false);
        let green = client.open("Green window", 0x00FF00, (200, 160, 300, 200), true);
        client.raise(green);
        let running = start(&screen, &source(&screen, "Mute window"), false);
        let first = running.until(|p| assert_eq!(count(p, GREEN), 0), |_| true);
        let mut pictures = running.drain(Duration::from_secs(1));
        for picture in &pictures {
            assert_eq!(count(picture, GREEN), 0);
        }
        let picture = pictures.pop().unwrap_or(first);
        save(&picture, "window-never-redrawn");
        let (black, red) = (count(&picture, BLACK), count(&picture, RED));
        assert!(black > 5_000 && red > 30_000, "{black} black, {red} red");
        // Uncovering it on screen does not bring other pictures in either.
        client.close(green);
        for picture in running.drain(Duration::from_millis(500)) {
            assert_eq!(count(&picture, GREEN), 0);
        }
        drop(running);
        client.close(mute);
    }

    #[test]
    #[ignore = "needs a private Xvfb with a window manager"]
    fn x11_the_pointer_shows_only_when_asked_and_only_over_what_is_shared() {
        let client = Client::new();
        let screen = screen();
        let red = client.open("Red window", 0xFF0000, (40, 60, 300, 200), true);
        let green = client.open("Green window", 0x00FF00, (400, 300, 200, 150), true);
        client.point(700, 100);
        let chosen = source(&screen, "Red window");
        let hidden = start(&screen, &chosen, false);
        hidden.until(|_| {}, |p| pure(p, RED));
        let shown = start(&screen, &chosen, true);
        shown.until(|_| {}, |p| pure(p, RED));

        client.point(150, 150);
        let picture = shown.until(|_| {}, |p| !pure(p, RED));
        save(&picture, "window-cursor");
        assert!(count(&picture, RED) > 300 * 200 - 2000);
        for picture in hidden.drain(Duration::from_millis(300)) {
            assert!(pure(&picture, RED));
        }
        // Over another window: gone again.
        client.point(450, 350);
        shown.until(|_| {}, |p| pure(p, RED));
        drop((hidden, shown));

        let whole = start(&screen, &monitor(&screen), true);
        client.point(700, 100);
        let first = whole.until(|_| {}, |p| count(p, RED) == 300 * 200);
        client.point(700, 200);
        let second = whole.until(|_| {}, |p| p.bgra() != first.bgra());
        save(&second, "monitor-cursor");
        // A pointer that rests costs no pictures.
        whole.drain(Duration::from_millis(300));
        assert_eq!(whole.count(Duration::from_secs(1)), 0);
        client.close(red);
        client.close(green);
    }

    /// The root's windows redirected and the selection held, as a compositing manager
    /// does; the server still draws the screen itself.
    #[test]
    #[ignore = "needs a private Xvfb with a window manager"]
    fn x11_under_a_compositing_manager_nothing_needs_redrawing() {
        let manager = Client::new();
        let conn = &manager.conn;
        conn.composite_query_version(0, 4).unwrap().reply().unwrap();
        let owner = conn.generate_id().unwrap();
        conn.create_window(
            0,
            owner,
            manager.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .unwrap();
        manager.opened.lock().unwrap().push(owner);
        conn.composite_redirect_subwindows(manager.root, Redirect::AUTOMATIC)
            .unwrap()
            .check()
            .unwrap();
        conn.set_selection_owner(owner, manager.atom("_NET_WM_CM_S0"), x11rb::CURRENT_TIME)
            .unwrap();
        conn.flush().unwrap();

        let client = Client::new();
        let screen = screen();
        let mute = client.open("Mute window", 0xFF0000, (40, 60, 300, 200), false);
        let green = client.open("Green window", 0x00FF00, (200, 160, 300, 200), true);
        client.raise(green);
        let chosen = source(&screen, "Mute window");
        let thumbnail = screen.thumbnail(&chosen, (300, 200)).unwrap();
        assert!(pure(&thumbnail, RED), "its frame has its own picture");
        let running = start(&screen, &chosen, false);
        running.until(|p| assert_eq!(count(p, GREEN), 0), |p| pure(p, RED));
        drop(running);
        client.close(mute);
        client.close(green);
    }

    /// A toolkit of its own: its text is in a window inside its window.
    #[test]
    #[ignore = "needs a private Xvfb with a window manager, and xterm"]
    fn x11_a_real_program_draws_its_covered_parts_again() {
        let client = Client::new();
        let screen = screen();
        let mut terminal = std::process::Command::new("xterm")
            .env("DISPLAY", display())
            .args(["-title", "Terminal", "-geometry", "40x12+40+60"])
            .args(["-bg", "#ff0000", "-fg", "#ffffff", "-e", "sh", "-c"])
            .arg("for i in 1 2 3 4 5 6 7 8 9 10 11; do echo \"houki line $i abcdefghijklmnopqrstuvwxyz\"; done; sleep 60")
            .spawn()
            .unwrap();
        let limit = Instant::now() + WAIT;
        while !screen
            .sources()
            .unwrap()
            .iter()
            .any(|s| &*s.title == "Terminal")
        {
            assert!(Instant::now() < limit, "xterm never showed");
            std::thread::sleep(Duration::from_millis(100));
        }
        std::thread::sleep(Duration::from_secs(1));
        let chosen = source(&screen, "Terminal");
        assert_eq!(&*chosen.detail, "XTerm");
        let green = client.open("Green window", 0x00FF00, (120, 100, 300, 200), true);
        client.raise(green);
        let running = start(&screen, &chosen, false);
        let first = running.until(|p| assert_eq!(count(p, GREEN), 0), |_| true);
        let mut pictures = running.drain(Duration::from_secs(1));
        terminal.kill().unwrap();
        terminal.wait().unwrap();
        for picture in &pictures {
            assert_eq!(count(picture, GREEN), 0);
        }
        let last = &pictures.pop().unwrap_or(first);
        save(last, "xterm-covered");
        let all = (last.width * last.height) as usize;
        let (black, red) = (count(last, BLACK), count(last, RED));
        assert!(
            black < all / 50 && red > all / 2,
            "{black} black, {red} red of {all}"
        );
        client.close(green);
    }

    /// Any screen depth: run again under `Xvfb -screen 0 800x600x16` (and x30).
    #[test]
    #[ignore = "needs a private Xvfb with a window manager"]
    fn x11_pixels_of_this_depth_arrive_as_colours_with_or_without_shared_memory() {
        use crate::capture::linux::pixmap::{Format, Grabber, Rect};
        let client = Client::new();
        let server = x11::Server::connect(Some(&display())).unwrap();
        let depth = server.depth;
        let white = match depth {
            16 => 0xF800,
            30 => 0x3FF0_0000,
            _ => 0xFF0000,
        };
        let red = client.open("Red window", white, (0, 0, 800, 600), true);
        let format = Format::of(&server.conn, server.visual, depth).unwrap();
        let area = Rect::new(100, 100, 33, 7);
        let mut shared = Grabber::default();
        let mut plain = Grabber::without_shared_memory();
        for grabber in [&mut shared, &mut plain] {
            let data = grabber
                .grab(&server.conn, server.root, area, format)
                .unwrap();
            assert_eq!(data.len(), 33 * 7 * 4);
            assert!(
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .all(|p| p[..3] == [0, 0, 255]),
                "depth {depth}"
            );
        }
        let screen = screen();
        let running = start(&screen, &source(&screen, "Red window"), false);
        running.until(|_| {}, |p| pure(p, RED));
        drop(running);
        client.close(red);
    }

    #[test]
    #[ignore = "needs a private Xvfb with a window manager"]
    fn x11_one_monitor_of_two_is_captured_until_it_goes() {
        let client = Client::new();
        let conn = &client.conn;
        conn.randr_query_version(1, 5).unwrap().reply().unwrap();
        let name = client.atom("HOUKI-TEST-RIGHT");
        let right = MonitorInfo {
            name,
            primary: false,
            automatic: false,
            x: 400,
            y: 0,
            width: 400,
            height: 300,
            width_in_millimeters: 100,
            height_in_millimeters: 75,
            outputs: Vec::new(),
        };
        conn.randr_set_monitor(client.root, right)
            .unwrap()
            .check()
            .unwrap();
        let red = client.open("Red window", 0xFF0000, (420, 40, 100, 80), true);
        let screen = screen();
        let chosen = screen
            .sources()
            .unwrap()
            .into_iter()
            .find(|s| s.kind == CaptureKind::Monitor && s.detail.starts_with("400 × 300"))
            .expect("the added monitor");
        let running = start(&screen, &chosen, false);
        let picture = running.until(|_| {}, |p| count(p, RED) == 100 * 80);
        assert_eq!((picture.width, picture.height), (400, 300));
        // The window's frame puts its inside a little right of and below where it was asked.
        assert_eq!(pixel(&picture, 60, 80), RED);
        conn.randr_delete_monitor(client.root, name)
            .unwrap()
            .check()
            .unwrap();
        assert_eq!(
            running.ended.recv_timeout(WAIT).unwrap().to_string(),
            rules::DISPLAY_CHANGED
        );
        client.close(red);
    }
}

mod on_wayland {
    use super::*;
    use crate::gst::{Pipeline, State};
    use std::collections::HashMap;
    use std::os::unix::net::UnixStream;
    use std::process::{Child, Command, Stdio};
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
    use zbus::object_server::SignalEmitter;
    use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};

    const ROOT: &str = "/org/freedesktop/portal/desktop";

    fn private() {
        allowed();
        assert_eq!(
            std::env::var("HOUKI_TEST_PIPEWIRE").as_deref(),
            Ok("1"),
            "HOUKI_TEST_PIPEWIRE=1 says XDG_RUNTIME_DIR holds a private PipeWire"
        );
        let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap();
        assert!(
            !runtime.starts_with("/run/user"),
            "never the user's own: {runtime}"
        );
    }

    /// A bus of this test's own.
    struct Bus {
        daemon: Child,
        address: String,
    }

    impl Bus {
        fn new() -> Self {
            use std::io::BufRead;
            let mut daemon = Command::new("dbus-daemon")
                .args(["--session", "--nofork", "--print-address=1"])
                .stdout(Stdio::piped())
                .spawn()
                .unwrap();
            let mut address = String::new();
            std::io::BufReader::new(daemon.stdout.take().unwrap())
                .read_line(&mut address)
                .unwrap();
            Self {
                daemon,
                address: address.trim().to_owned(),
            }
        }
    }

    impl Drop for Bus {
        fn drop(&mut self) {
            let _ = self.daemon.kill();
            let _ = self.daemon.wait();
        }
    }

    /// What the next `Start` does.
    #[derive(Clone, Copy)]
    enum Answer {
        Accept(Duration),
        Cancel(Duration),
        Never,
    }

    #[derive(Default)]
    struct Script {
        answer: Mutex<Option<Answer>>,
        node: AtomicU32,
        /// Times a person would have been asked: a `Start` that nothing restored.
        asked: AtomicU32,
        sessions: AtomicU32,
        sessions_closed: AtomicU32,
        requests_closed: AtomicU32,
        remotes: AtomicU32,
        restored: AtomicBool,
        /// `cursor_mode`, `restore_token` and `persist_mode` of each `SelectSources`.
        selected: Mutex<Vec<(u32, Option<String>, u32)>>,
        session: Mutex<String>,
    }

    fn text(options: &HashMap<String, OwnedValue>, name: &str) -> Option<String> {
        match options.get(name).map(|v| &**v) {
            Some(Value::Str(text)) => Some(text.to_string()),
            _ => None,
        }
    }

    fn number(options: &HashMap<String, OwnedValue>, name: &str) -> u32 {
        match options.get(name).map(|v| &**v) {
            Some(&Value::U32(value)) => value,
            _ => 0,
        }
    }

    struct Request(Arc<Script>);

    #[zbus::interface(name = "org.freedesktop.portal.Request")]
    impl Request {
        fn close(&self) {
            self.0.requests_closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct Session(Arc<Script>);

    #[zbus::interface(name = "org.freedesktop.portal.Session")]
    impl Session {
        fn close(&self) {
            self.0.sessions_closed.fetch_add(1, Ordering::SeqCst);
        }
    }

    struct ScreenCast {
        script: Arc<Script>,
        types: u32,
    }

    type Results = HashMap<&'static str, Value<'static>>;

    /// The request's path, and a `Response` sent after `delay`.
    async fn respond(
        conn: &zbus::Connection,
        script: &Arc<Script>,
        header: &zbus::message::Header<'_>,
        options: &HashMap<String, OwnedValue>,
        answer: Option<(u32, Results)>,
        delay: Duration,
    ) -> zbus::fdo::Result<OwnedObjectPath> {
        let sender = header.sender().unwrap().to_owned();
        let name = sender.trim_start_matches(':').replace('.', "_");
        let path = format!(
            "{ROOT}/request/{name}/{}",
            text(options, "handle_token").unwrap()
        );
        conn.object_server()
            .at(path.clone(), Request(script.clone()))
            .await?;
        if let Some(answer) = answer {
            let (conn, to, at) = (conn.clone(), sender.to_string(), path.clone());
            std::thread::spawn(move || {
                std::thread::sleep(delay);
                let _ = async_io::block_on(conn.emit_signal(
                    Some(to.as_str()),
                    at.as_str(),
                    "org.freedesktop.portal.Request",
                    "Response",
                    &answer,
                ));
            });
        }
        Ok(OwnedObjectPath::try_from(path).unwrap())
    }

    #[zbus::interface(name = "org.freedesktop.portal.ScreenCast")]
    impl ScreenCast {
        #[zbus(property)]
        fn available_source_types(&self) -> u32 {
            self.types
        }
        #[zbus(property)]
        fn available_cursor_modes(&self) -> u32 {
            7
        }
        #[zbus(property, name = "version")]
        fn version(&self) -> u32 {
            5
        }

        async fn create_session(
            &self,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            self.script.sessions.fetch_add(1, Ordering::SeqCst);
            let session = format!(
                "{ROOT}/session/t/{}",
                text(&options, "session_handle_token").unwrap()
            );
            conn.object_server()
                .at(session.clone(), Session(self.script.clone()))
                .await?;
            *self.script.session.lock().unwrap() = session.clone();
            let results = HashMap::from([("session_handle", Value::from(session))]);
            let answer = Some((0, results));
            respond(
                conn,
                &self.script,
                &header,
                &options,
                answer,
                Duration::ZERO,
            )
            .await
        }

        async fn select_sources(
            &self,
            _session: OwnedObjectPath,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            let restore = text(&options, "restore_token");
            self.script
                .restored
                .store(restore.is_some(), Ordering::SeqCst);
            self.script.selected.lock().unwrap().push((
                number(&options, "cursor_mode"),
                restore,
                number(&options, "persist_mode"),
            ));
            let answer = Some((0, HashMap::new()));
            respond(
                conn,
                &self.script,
                &header,
                &options,
                answer,
                Duration::ZERO,
            )
            .await
        }

        async fn start(
            &self,
            _session: OwnedObjectPath,
            _parent: String,
            options: HashMap<String, OwnedValue>,
            #[zbus(header)] header: zbus::message::Header<'_>,
            #[zbus(connection)] conn: &zbus::Connection,
        ) -> zbus::fdo::Result<OwnedObjectPath> {
            let script = &self.script;
            let restored = script.restored.load(Ordering::SeqCst);
            let answer = if restored {
                Answer::Accept(Duration::ZERO)
            } else {
                script.asked.fetch_add(1, Ordering::SeqCst);
                script
                    .answer
                    .lock()
                    .unwrap()
                    .unwrap_or(Answer::Accept(Duration::ZERO))
            };
            let node = script.node.load(Ordering::SeqCst);
            let streams = vec![(node, HashMap::<String, Value<'static>>::new())];
            let token = format!("token-{}", script.sessions.load(Ordering::SeqCst));
            let results = HashMap::from([
                ("streams", Value::from(streams)),
                ("restore_token", Value::from(token)),
            ]);
            let (answer, delay) = match answer {
                Answer::Accept(delay) => (Some((0, results)), delay),
                Answer::Cancel(delay) => (Some((1, HashMap::new())), delay),
                Answer::Never => (None, Duration::ZERO),
            };
            respond(conn, script, &header, &options, answer, delay).await
        }

        fn open_pipe_wire_remote(
            &self,
            _session: OwnedObjectPath,
            _options: HashMap<String, OwnedValue>,
        ) -> zbus::fdo::Result<zbus::zvariant::OwnedFd> {
            self.script.remotes.fetch_add(1, Ordering::SeqCst);
            let runtime = std::env::var("XDG_RUNTIME_DIR").unwrap();
            let socket = UnixStream::connect(format!("{runtime}/pipewire-0"))
                .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
            Ok(std::os::fd::OwnedFd::from(socket).into())
        }
    }

    struct Fake {
        script: Arc<Script>,
        service: zbus::Connection,
        bus: Bus,
    }

    impl Fake {
        fn new(types: u32) -> Self {
            let bus = Bus::new();
            let script: Arc<Script> = Arc::default();
            let service = async_io::block_on(async {
                zbus::connection::Builder::address(bus.address.as_str())?
                    .name("org.freedesktop.portal.Desktop")?
                    .serve_at(
                        ROOT,
                        ScreenCast {
                            script: script.clone(),
                            types,
                        },
                    )?
                    .build()
                    .await
            })
            .unwrap();
            Self {
                script,
                service,
                bus,
            }
        }

        fn screen(&self) -> Engine<portal::Portal> {
            Engine {
                platform: Arc::new(portal::Portal::new(Some(self.bus.address.clone()))),
            }
        }

        fn answer(&self, answer: Answer) {
            *self.script.answer.lock().unwrap() = Some(answer);
        }

        /// The compositor's own "stop sharing".
        fn stop_sharing(&self) {
            let path = self.script.session.lock().unwrap().clone();
            async_io::block_on(async {
                let emitter = SignalEmitter::new(&self.service, path)?;
                emitter
                    .connection()
                    .emit_signal(
                        None::<&str>,
                        emitter.path(),
                        "org.freedesktop.portal.Session",
                        "Closed",
                        &(HashMap::<&str, Value<'_>>::new(),),
                    )
                    .await
            })
            .unwrap();
        }

        fn closed_sessions(&self) -> u32 {
            self.script.sessions_closed.load(Ordering::SeqCst)
        }
    }

    fn sources(screen: &Engine<portal::Portal>) -> Vec<CaptureSource> {
        screen.platform.sources().unwrap()
    }

    fn wait_for(what: &str, limit: Duration, done: impl Fn() -> bool) {
        let end = Instant::now() + limit;
        while !done() {
            assert!(Instant::now() < end, "{what}");
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A video source in the private PipeWire, fed by this test.
    struct Producer {
        pipeline: Pipeline,
        node: u32,
        stop: Arc<AtomicBool>,
        /// Pause between frames.
        every: Arc<Mutex<Duration>>,
        thread: Option<std::thread::JoinHandle<()>>,
    }

    /// Orange, so that a swapped channel order would show.
    const ORANGE: [u8; 3] = [255, 128, 0];

    fn node_named(name: &str) -> Option<u32> {
        let out = Command::new("pw-cli").args(["ls", "Node"]).output().ok()?;
        let text = String::from_utf8_lossy(&out.stdout);
        let mut id = None;
        for line in text.lines() {
            let line = line.trim();
            if let Some(rest) = line.strip_prefix("id ") {
                id = rest.split(',').next().and_then(|n| n.parse().ok());
            } else if line == format!("node.name = \"{name}\"") {
                return id;
            }
        }
        None
    }

    impl Producer {
        fn new(width: u32, height: u32) -> Self {
            static NEXT: AtomicU32 = AtomicU32::new(0);
            let name = format!(
                "houki-test-{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::SeqCst)
            );
            let pipeline = Pipeline::parse(&format!(
                "appsrc name=in is-live=true format=time do-timestamp=true \
                 caps=video/x-raw,format=BGRx,width={width},height={height},framerate=0/1 \
                 ! pipewiresink name=out mode=provide \
                 stream-properties=props,media.class=Video/Source,node.name={name}"
            ))
            .unwrap();
            let source = pipeline.element("in").unwrap();
            assert!(pipeline.set_state(State::Playing));
            let stop = Arc::new(AtomicBool::new(false));
            let every = Arc::new(Mutex::new(Duration::from_millis(40)));
            let (done, pace) = (stop.clone(), every.clone());
            let thread = std::thread::spawn(move || {
                let frame = [ORANGE[2], ORANGE[1], ORANGE[0], 0].repeat((width * height) as usize);
                let mut sent = Instant::now() - Duration::from_secs(3600);
                while !done.load(Ordering::SeqCst) {
                    if sent.elapsed() >= *pace.lock().unwrap() {
                        sent = Instant::now();
                        if !source.push(&frame, None, None) {
                            break;
                        }
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            });
            let limit = Instant::now() + Duration::from_secs(30);
            let node = loop {
                if let Some(node) = node_named(&name) {
                    break node;
                }
                assert!(Instant::now() < limit, "the test source never appeared");
                std::thread::sleep(Duration::from_millis(50));
            };
            Self {
                pipeline,
                node,
                stop,
                every,
                thread: Some(thread),
            }
        }
    }

    impl Drop for Producer {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::SeqCst);
            self.pipeline.set_state(State::Null);
            if let Some(thread) = self.thread.take() {
                let _ = thread.join();
            }
        }
    }

    fn orange(width: u32, height: u32) -> impl Fn(&Picture) -> bool {
        move |p| {
            (p.width, p.height) == (width, height) && count(p, ORANGE) == (width * height) as usize
        }
    }

    fn ready(running: &mut Running) -> Option<mpsc::Receiver<()>> {
        let (send, ready) = mpsc::channel();
        running
            .capture
            .when_ready(Box::new(move || {
                let _ = send.send(());
            }))
            .then_some(ready)
    }

    #[test]
    #[ignore = "needs a private D-Bus and PipeWire"]
    fn portal_offers_one_entry_without_touching_pipewire() {
        private();
        for (types, title, detail, kind) in [
            (
                3,
                "Choose a screen or window…",
                "Screen or window",
                CaptureKind::Monitor,
            ),
            (1, "Choose a screen…", "Screen", CaptureKind::Monitor),
            (2, "Choose a window…", "Window", CaptureKind::Window),
        ] {
            let fake = Fake::new(types);
            let screen = fake.screen();
            let found = sources(&screen);
            assert_eq!(found.len(), 1);
            assert_eq!(
                (&*found[0].title, &*found[0].detail, found[0].kind),
                (title, detail, kind)
            );
            assert!(found[0].is_chooser() && found[0].handle != 0);
            assert!(screen.thumbnail(&found[0], (184, 104)).is_none());
            assert_eq!(sources(&screen), found, "the same until it is used");
            assert_eq!(fake.script.sessions.load(Ordering::SeqCst), 0);
            assert_eq!(fake.script.remotes.load(Ordering::SeqCst), 0);
        }
        let bus = Bus::new();
        let nobody = portal::Portal::new(Some(bus.address.clone()));
        let started = Instant::now();
        let error = nobody.sources().unwrap_err().to_string();
        assert!(error.contains("xdg-desktop-portal"), "{error}");
        assert!(started.elapsed() < Duration::from_secs(8));
        let no_bus = portal::Portal::new(Some("unix:path=/nonexistent/bus".into()));
        assert!(no_bus.sources().is_err());
    }

    #[test]
    #[ignore = "needs a private D-Bus and PipeWire"]
    fn portal_one_choice_is_asked_for_once_and_closes_after_its_last_capture() {
        private();
        let producer = Producer::new(320, 240);
        let fake = Fake::new(3);
        fake.script.node.store(producer.node, Ordering::SeqCst);
        let screen = fake.screen();
        let chosen = sources(&screen).remove(0);

        let mut first = start(&screen, &chosen, true);
        let became = ready(&mut first);
        let picture = first.until(|_| {}, orange(320, 240));
        save(&picture, "portal");
        if let Some(became) = became {
            became.recv_timeout(WAIT).unwrap();
        }

        // New options: the old capture goes, a new one comes, nobody is asked again.
        drop(first);
        let second = start(&screen, &chosen, true);
        second.until(|_| {}, orange(320, 240));
        assert_eq!(fake.script.sessions.load(Ordering::SeqCst), 1);
        assert_eq!(fake.script.asked.load(Ordering::SeqCst), 1);
        assert_eq!(fake.script.remotes.load(Ordering::SeqCst), 2);

        // A screen that stays still sends nothing for a while, and the share lives.
        *producer.every.lock().unwrap() = Duration::from_secs(4);
        second.drain(Duration::from_millis(500));
        assert_eq!(second.count(Duration::from_secs(2)), 0);
        second.until(|_| {}, orange(320, 240));
        assert!(second.ended.try_recv().is_err());
        *producer.every.lock().unwrap() = Duration::from_millis(40);

        // The cursor is fixed per session: another one, restored without asking.
        drop(second);
        let third = start(&screen, &chosen, false);
        third.until(|_| {}, orange(320, 240));
        assert_eq!(fake.script.asked.load(Ordering::SeqCst), 1);
        {
            let selected = fake.script.selected.lock().unwrap();
            assert_eq!(selected[0], (2, None, 1), "embedded cursor");
            assert_eq!(
                selected[1],
                (1, Some("token-1".into()), 1),
                "hidden, restored"
            );
        }

        // The last capture goes: a moment later so does the session.
        wait_for("the replaced session", WAIT, || fake.closed_sessions() == 1);
        std::thread::sleep(Duration::from_millis(500));
        assert_eq!(fake.closed_sessions(), 1, "not while in use");
        drop(third);
        wait_for("the idle session", WAIT, || fake.closed_sessions() == 2);

        // The same choice again: restored from memory.
        let again = start(&screen, &chosen, false);
        again.until(|_| {}, orange(320, 240));
        assert_eq!(fake.script.asked.load(Ordering::SeqCst), 1);
        drop(again);

        // Choosing again asks again, with no token.
        let fresh = sources(&screen).remove(0);
        assert_ne!(fresh.handle, chosen.handle);
        let other = start(&screen, &fresh, false);
        other.until(|_| {}, orange(320, 240));
        assert_eq!(fake.script.asked.load(Ordering::SeqCst), 2);
        assert_eq!(fake.script.selected.lock().unwrap().last().unwrap().1, None);
        assert!(screen.platform.sources().is_ok());
        let replaced = screen.start(&chosen, options(false), Box::new(|_| {}), Box::new(|_| {}));
        assert_eq!(replaced.err().unwrap().to_string(), rules::CHOICE_GONE);
    }

    #[test]
    #[ignore = "needs a private D-Bus and PipeWire"]
    fn portal_a_slow_choice_neither_blocks_nor_times_out() {
        private();
        let producer = Producer::new(320, 240);
        let fake = Fake::new(3);
        fake.script.node.store(producer.node, Ordering::SeqCst);
        // Longer than the engine's own limit for a capture to start.
        fake.answer(Answer::Accept(Duration::from_secs(13)));
        let screen = fake.screen();
        let chosen = sources(&screen).remove(0);
        let asked = Instant::now();
        let mut running = start(&screen, &chosen, true);
        assert!(
            asked.elapsed() < Duration::from_secs(2),
            "start returned at once"
        );
        let became = ready(&mut running).expect("still waiting on the user");
        assert!(became.recv_timeout(Duration::from_secs(11)).is_err());
        assert!(running.pictures.try_recv().is_err() && running.ended.try_recv().is_err());
        became.recv_timeout(WAIT).unwrap();
        running.until(|_| {}, orange(320, 240));
    }

    #[test]
    #[ignore = "needs a private D-Bus and PipeWire"]
    fn portal_cancelling_is_quiet_from_either_side() {
        private();
        let fake = Fake::new(3);
        let screen = fake.screen();
        // In the dialog.
        fake.answer(Answer::Cancel(Duration::from_millis(300)));
        let mut running = start(&screen, &sources(&screen)[0], true);
        let became = ready(&mut running).unwrap();
        assert_eq!(
            running.ended.recv_timeout(WAIT).unwrap().to_string(),
            "Nothing was chosen to share."
        );
        drop(running);
        assert!(became.recv_timeout(WAIT).is_err(), "never ready");
        wait_for("its session", WAIT, || fake.closed_sessions() == 1);
        assert_eq!(fake.script.remotes.load(Ordering::SeqCst), 0);

        // In Houki, while the dialog is up: the dialog goes too.
        fake.answer(Answer::Never);
        let chosen = sources(&screen).remove(0);
        let running = start(&screen, &chosen, true);
        wait_for("the dialog", WAIT, || {
            fake.script.asked.load(Ordering::SeqCst) == 2
        });
        let stopped = Instant::now();
        drop(running);
        assert!(stopped.elapsed() < Duration::from_secs(1));
        wait_for("the dialog to be taken down", WAIT, || {
            fake.script.requests_closed.load(Ordering::SeqCst) == 1 && fake.closed_sessions() == 2
        });
    }

    #[test]
    #[ignore = "needs a private D-Bus and PipeWire"]
    fn portal_stop_sharing_at_the_desktop_ends_the_capture() {
        private();
        let producer = Producer::new(320, 240);
        let fake = Fake::new(3);
        fake.script.node.store(producer.node, Ordering::SeqCst);
        let screen = fake.screen();
        let chosen = sources(&screen).remove(0);
        let running = start(&screen, &chosen, true);
        running.until(|_| {}, orange(320, 240));
        fake.stop_sharing();
        assert_eq!(
            running.ended.recv_timeout(WAIT).unwrap().to_string(),
            "Screen sharing was stopped."
        );
        drop(running);
        // What the user ended is not restored behind their back.
        let again = start(&screen, &chosen, true);
        again.until(|_| {}, orange(320, 240));
        assert_eq!(fake.script.asked.load(Ordering::SeqCst), 2);
        assert_eq!(fake.script.selected.lock().unwrap()[1].1, None);

        // The stream itself disappears.
        drop(producer);
        let error = again.ended.recv_timeout(Duration::from_secs(20)).unwrap();
        assert_eq!(error.to_string(), "Screen sharing was stopped.");
    }

    /// Run alone, with `GST_PLUGIN_SYSTEM_PATH_1_0` naming a folder without the PipeWire
    /// plugin and `HOUKI_TEST_NO_PLUGIN=1`.
    #[test]
    #[ignore = "needs a private D-Bus and a GStreamer without pipewiresrc"]
    fn portal_a_missing_plugin_is_named_before_anyone_is_asked() {
        allowed();
        assert_eq!(std::env::var("HOUKI_TEST_NO_PLUGIN").as_deref(), Ok("1"));
        let fake = Fake::new(3);
        let screen = fake.screen();
        let running = start(&screen, &sources(&screen)[0], true);
        let error = running.ended.recv_timeout(Duration::from_secs(60)).unwrap();
        assert!(error.to_string().contains("gst-plugin-pipewire"), "{error}");
        assert_eq!(fake.script.asked.load(Ordering::SeqCst), 0);
    }
}
