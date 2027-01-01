//! What the frame's window calls do on Linux. X11 allows all of it. Wayland gives a client
//! no way to unmap, restore or raise its window, so hiding there is minimizing and coming
//! back depends on an activation token.

use super::{toplevels, wayland, x11};
use gpui::{App, Bounds, Global, Pixels, Window, WindowId};
use raw_window_handle::{HasDisplayHandle, HasWindowHandle, RawDisplayHandle, RawWindowHandle};
use std::{
    collections::HashMap,
    ffi::c_void,
    rc::Rc,
    sync::Mutex,
    time::{Duration, Instant},
};
use tokio::sync::mpsc;

enum Native {
    X11(u32),
    Wayland {
        display: *mut c_void,
        surface: *mut c_void,
    },
}

/// `None` for windows without a real one behind them, as in tests.
fn native(window: &Window) -> Option<Native> {
    match HasWindowHandle::window_handle(window).ok()?.as_raw() {
        RawWindowHandle::Xcb(handle) => Some(Native::X11(handle.window.get())),
        RawWindowHandle::Wayland(handle) => {
            let RawDisplayHandle::Wayland(display) =
                HasDisplayHandle::display_handle(window).ok()?.as_raw()
            else {
                return None;
            };
            Some(Native::Wayland {
                display: display.display.as_ptr(),
                surface: handle.surface.as_ptr(),
            })
        }
        _ => None,
    }
}

static TOKEN: Mutex<Option<(String, Instant)>> = Mutex::new(None);

/// Keeps the activation token that came with a click, for the restore it asks for.
pub fn offer_token(token: String) {
    if let Ok(mut held) = TOKEN.lock() {
        *held = Some((token, Instant::now()));
    }
}

fn take_token() -> Option<String> {
    let (token, at) = TOKEN.lock().ok()?.take()?;
    (at.elapsed() < Duration::from_secs(10)).then_some(token)
}

pub fn hide(window: &Window) {
    match native(window) {
        Some(Native::X11(id)) => x11::hide(id),
        Some(Native::Wayland { .. }) => window.minimize_window(),
        None => {}
    }
}

pub fn show(window: &Window) {
    match native(window) {
        Some(Native::X11(id)) => x11::show(id),
        Some(Native::Wayland { display, surface }) => {
            let token = take_token();
            // SAFETY: both come from this live window, on the thread that owns it.
            if token.is_none() || !unsafe { wayland::activate(display, surface, token) } {
                window.activate_window();
            }
            toplevels::restore();
        }
        None => {}
    }
}

/// Whether [`hide`] took the window off the screen. Never true on Wayland, where a hidden
/// window is a minimized one that the taskbar still reaches.
pub fn is_hidden(window: &Window) -> bool {
    matches!(native(window), Some(Native::X11(id)) if x11::is_hidden(id))
}

/// Whether [`hide`] would do anything that can be undone from the tray. On Wayland that
/// takes a compositor that minimizes and offers a way back.
pub fn can_hide(window: &Window) -> bool {
    !matches!(native(window), Some(Native::Wayland { .. }))
        || window.window_controls().minimize && toplevels::restorable()
}

/// Wayland does not say whether a window is minimized.
pub fn is_minimized(window: &Window) -> bool {
    matches!(native(window), Some(Native::X11(id)) if x11::is_minimized(id))
}

pub fn set_topmost(window: &Window, topmost: bool) {
    if let Some(Native::X11(id)) = native(window) {
        x11::set_above(id, topmost);
    }
}

/// Places a window nothing else manages, in screen pixels. Wayland has no such thing.
pub fn move_to(window: &Window, x: i32, y: i32) {
    if let Some(Native::X11(id)) = native(window) {
        x11::move_to(id, x, y);
    }
}

/// The X11 area for a popup beside `main`: see [`x11::usable_area`].
pub fn usable_area(main: &Window) -> Option<Bounds<Pixels>> {
    match native(main)? {
        Native::X11(id) => x11::usable_area(Some(id)),
        Native::Wayland { .. } => None,
    }
}

pub fn on_gnome() -> bool {
    std::env::var("XDG_CURRENT_DESKTOP").is_ok_and(|desktop| desktop.contains("GNOME"))
}

pub fn flash(window: &Window) {
    match native(window) {
        Some(Native::X11(id)) => {
            window.request_attention();
            x11::demand_attention(id);
        }
        // Not on GNOME, which answers with a notification of its own.
        Some(Native::Wayland { display, surface }) if !window.is_window_active() && !on_gnome() => {
            // SAFETY: both come from this live window, on the thread that owns it.
            unsafe { wayland::activate(display, surface, None) };
        }
        _ => {}
    }
}

/// Changes of the window's state, where they can be had (X11).
pub fn state_changes(window: &Window) -> Option<mpsc::UnboundedReceiver<()>> {
    match native(window)? {
        Native::X11(id) => x11::watch(id),
        Native::Wayland { .. } => None,
    }
}

type CloseGuard = Rc<dyn Fn(&mut Window, &mut App) -> bool>;

/// GPUI asks `on_window_should_close` only for closes that come from outside, and our own
/// close button is not one, so it needs the answer kept where it can ask too.
#[derive(Default)]
struct CloseGuards(HashMap<WindowId, CloseGuard>);

impl Global for CloseGuards {}

pub fn guard_close(window: &mut Window, cx: &mut App, guard: CloseGuard) {
    let id = Window::window_handle(window).window_id();
    cx.default_global::<CloseGuards>().0.insert(id, guard);
}

/// Closes the window unless its guard would rather keep it.
pub fn close(window: &mut Window, cx: &mut App) {
    let id = Window::window_handle(window).window_id();
    let guard = cx
        .try_global::<CloseGuards>()
        .and_then(|guards| guards.0.get(&id))
        .cloned();
    if guard.is_none_or(|guard| guard(window, cx)) {
        window.remove_window();
    }
}
