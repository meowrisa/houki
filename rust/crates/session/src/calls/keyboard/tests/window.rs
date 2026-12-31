//! A bare window to be given the keyboard focus, and the listener on its connection.

use super::super::wayland::Keyboard;
use std::io::Write as _;
use std::os::fd::AsFd as _;
use std::time::{Duration, Instant};
use wayland_client::protocol::{
    wl_buffer, wl_compositor, wl_registry, wl_shm, wl_shm_pool, wl_surface,
};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, delegate_noop};
use wayland_protocols::xdg::shell::client::{xdg_surface, xdg_toplevel, xdg_wm_base};

const F8: u16 = 0x77;
const ALL: [u16; 7] = [F8, 0xA2, 0xA3, 0xA5, 0x60, 0xA0, 0x14];

#[derive(Default)]
struct Window {
    compositor: Option<wl_compositor::WlCompositor>,
    shm: Option<wl_shm::WlShm>,
    base: Option<xdg_wm_base::XdgWmBase>,
    configured: bool,
}

struct Open {
    connection: Connection,
    queue: EventQueue<Window>,
    state: Window,
    surface: wl_surface::WlSurface,
    toplevel: xdg_toplevel::XdgToplevel,
}

fn open() -> Open {
    let connection = Connection::connect_to_env().expect("a private compositor");
    let mut queue = connection.new_event_queue();
    let handle = queue.handle();
    connection.display().get_registry(&handle, ());
    let mut state = Window::default();
    queue.roundtrip(&mut state).unwrap();
    let surface = state
        .compositor
        .as_ref()
        .unwrap()
        .create_surface(&handle, ());
    let shell = state
        .base
        .as_ref()
        .unwrap()
        .get_xdg_surface(&surface, &handle, ());
    let toplevel = shell.get_toplevel(&handle, ());
    surface.commit();
    while !state.configured {
        queue.blocking_dispatch(&mut state).unwrap();
    }
    let (width, height) = (200, 200);
    let path = std::path::Path::new(&std::env::var_os("XDG_RUNTIME_DIR").unwrap())
        .join(format!("houki-key-test-{}", std::process::id()));
    let mut file = std::fs::File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(true)
        .open(&path)
        .unwrap();
    std::fs::remove_file(path).unwrap();
    file.write_all(&vec![0x80; (width * height * 4) as usize])
        .unwrap();
    let pool =
        state
            .shm
            .as_ref()
            .unwrap()
            .create_pool(file.as_fd(), width * height * 4, &handle, ());
    let buffer = pool.create_buffer(
        0,
        width,
        height,
        width * 4,
        wl_shm::Format::Argb8888,
        &handle,
        (),
    );
    surface.attach(Some(&buffer), 0, 0);
    surface.commit();
    queue.roundtrip(&mut state).unwrap();
    Open {
        connection,
        queue,
        state,
        surface,
        toplevel,
    }
}

fn xdotool(args: &[&str]) {
    let status = std::process::Command::new("xdotool").args(args).status();
    assert!(status.unwrap().success(), "xdotool {args:?}");
}

/// Reads the socket as the UI toolkit would, until the listener reports `expected`.
fn until(window: &mut Open, keyboard: &mut Keyboard, expected: &[u16], what: &str) {
    let start = Instant::now();
    loop {
        window.queue.roundtrip(&mut window.state).unwrap();
        let held = keyboard.held(&ALL);
        if held == expected {
            return;
        }
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "{what}: held {held:x?}, wanted {expected:x?}"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
}

pub(super) fn run() {
    let mut window = open();
    let display = window.connection.backend().display_ptr();
    // SAFETY: `window.connection` outlives the listener.
    let mut keyboard = unsafe { Keyboard::new(display.cast()) }.unwrap();
    // The compositor gives the new window focus; a click makes sure of the host's side.
    std::thread::sleep(Duration::from_millis(500));

    // X keycodes, which the nested compositor passes on as evdev codes: F8, the controls,
    // Right Alt, number pad 0, Left Shift. By name, `xdotool` would press extra modifiers.
    for (code, key) in [
        ("74", F8),
        ("37", 0xA2),
        ("105", 0xA3),
        ("108", 0xA5),
        ("90", 0x60),
        ("50", 0xA0),
    ] {
        xdotool(&["keydown", code]);
        until(&mut window, &mut keyboard, &[key], code);
        xdotool(&["keyup", code]);
        until(&mut window, &mut keyboard, &[], code);
    }
    // Both controls: letting go of one keeps the other.
    xdotool(&["keydown", "37"]);
    xdotool(&["keydown", "105"]);
    until(&mut window, &mut keyboard, &[0xA2, 0xA3], "both controls");
    xdotool(&["keyup", "105"]);
    until(&mut window, &mut keyboard, &[0xA2], "left control left");
    xdotool(&["keyup", "37"]);
    until(&mut window, &mut keyboard, &[], "no control");

    // Another window takes the focus while the key is down.
    xdotool(&["keydown", "74"]);
    until(&mut window, &mut keyboard, &[F8], "before focus moves");
    let other = std::process::Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "calls::keyboard::tests::window::thief",
            "--ignored",
            "--nocapture",
        ])
        .spawn()
        .unwrap();
    let start = Instant::now();
    while !keyboard.held(&ALL).is_empty() {
        window.queue.roundtrip(&mut window.state).unwrap();
        assert!(
            start.elapsed() < Duration::from_secs(10),
            "focus loss kept the key"
        );
        std::thread::sleep(Duration::from_millis(10));
    }
    // Released while we have no focus: it must stay released when focus returns.
    xdotool(&["keyup", "74"]);
    let mut other = other;
    assert!(other.wait().unwrap().success());
    until(&mut window, &mut keyboard, &[], "after focus returns");
    xdotool(&["keydown", "74"]);
    until(&mut window, &mut keyboard, &[F8], "pressed again");

    // The window goes away with the key down.
    window.toplevel.destroy();
    window.surface.destroy();
    until(&mut window, &mut keyboard, &[], "window closed");
    xdotool(&["keyup", "74"]);
}

/// The second window of `real_wayland`, in its own process.
#[test]
#[ignore = "run by real_wayland"]
fn thief() {
    if std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref() != Ok("1") {
        return;
    }
    let mut window = open();
    for _ in 0..100 {
        window.queue.roundtrip(&mut window.state).unwrap();
        std::thread::sleep(Duration::from_millis(20));
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for Window {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        handle: &QueueHandle<Self>,
    ) {
        if let wl_registry::Event::Global {
            name, interface, ..
        } = event
        {
            match interface.as_str() {
                "wl_compositor" => state.compositor = Some(registry.bind(name, 4, handle, ())),
                "wl_shm" => state.shm = Some(registry.bind(name, 1, handle, ())),
                "xdg_wm_base" => state.base = Some(registry.bind(name, 1, handle, ())),
                _ => {}
            }
        }
    }
}

impl Dispatch<xdg_wm_base::XdgWmBase, ()> for Window {
    fn event(
        _: &mut Self,
        base: &xdg_wm_base::XdgWmBase,
        event: xdg_wm_base::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_wm_base::Event::Ping { serial } = event {
            base.pong(serial);
        }
    }
}

impl Dispatch<xdg_surface::XdgSurface, ()> for Window {
    fn event(
        state: &mut Self,
        surface: &xdg_surface::XdgSurface,
        event: xdg_surface::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_surface::Event::Configure { serial } = event {
            surface.ack_configure(serial);
            state.configured = true;
        }
    }
}

delegate_noop!(Window: wl_compositor::WlCompositor);
delegate_noop!(Window: ignore wl_shm::WlShm);
delegate_noop!(Window: wl_shm_pool::WlShmPool);
delegate_noop!(Window: ignore wl_buffer::WlBuffer);
delegate_noop!(Window: ignore wl_surface::WlSurface);
delegate_noop!(Window: ignore xdg_toplevel::XdgToplevel);
