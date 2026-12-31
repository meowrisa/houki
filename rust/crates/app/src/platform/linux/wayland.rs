//! The one request GPUI cannot make for us on Wayland: activating a window with a token
//! someone else handed over (a tray host or a notification server), or with none, which
//! compositors answer by marking the window as wanting attention.
//!
//! It runs on a private queue of GPUI's own display connection, because a surface can only
//! be named by the connection that made it.

use std::{cell::RefCell, ffi::c_void};
use wayland_backend::client::{Backend, ObjectId};
use wayland_client::{
    Connection, Dispatch, EventQueue, Proxy as _, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_surface::WlSurface},
};
use wayland_protocols::xdg::activation::v1::client::{
    xdg_activation_token_v1::{self, XdgActivationTokenV1},
    xdg_activation_v1::XdgActivationV1,
};

#[derive(Default)]
struct State {
    token: Option<String>,
}

struct Session {
    conn: Connection,
    queue: EventQueue<State>,
    activation: XdgActivationV1,
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationV1, ()> for State {
    fn event(
        _: &mut Self,
        _: &XdgActivationV1,
        _: <XdgActivationV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<XdgActivationTokenV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &XdgActivationTokenV1,
        event: xdg_activation_token_v1::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let xdg_activation_token_v1::Event::Done { token } = event {
            state.token = Some(token);
        }
    }
}

/// # Safety
/// `display` must be a live `wl_display`.
unsafe fn open(display: *mut c_void) -> Option<Session> {
    // SAFETY: the caller's display outlives the backend, which GPUI's connection owns.
    let backend = unsafe { Backend::from_foreign_display(display.cast()) };
    let conn = Connection::from_backend(backend);
    let (globals, queue) = registry_queue_init::<State>(&conn).ok()?;
    let activation = globals.bind(&queue.handle(), 1..=1, ()).ok()?;
    Some(Session {
        conn,
        queue,
        activation,
    })
}

/// Activates `surface`, returning whether the request could be made.
///
/// # Safety
/// `display` and `surface` must be the live `wl_display` and `wl_surface` of a window, and
/// this must be the thread that dispatches that display.
pub unsafe fn activate(display: *mut c_void, surface: *mut c_void, token: Option<String>) -> bool {
    thread_local! {
        static SESSION: RefCell<Option<Session>> = const { RefCell::new(None) };
    }
    SESSION
        .with_borrow_mut(|session| {
            if session.is_none() {
                // SAFETY: passed on from the caller.
                *session = unsafe { open(display) };
            }
            let session = session.as_mut()?;
            // SAFETY: the caller vouches for the surface; the interface is checked.
            let id = unsafe { ObjectId::from_ptr(WlSurface::interface(), surface.cast()) }.ok()?;
            let surface = WlSurface::from_id(&session.conn, id).ok()?;
            let mut state = State::default();
            session.queue.dispatch_pending(&mut state).ok()?;
            let token = match token {
                Some(token) => token,
                None => {
                    let request = session
                        .activation
                        .get_activation_token(&session.queue.handle(), ());
                    request.commit();
                    session.queue.roundtrip(&mut state).ok()?;
                    request.destroy();
                    state.token.take()?
                }
            };
            session.activation.activate(token, &surface);
            session.conn.flush().ok()
        })
        .is_some()
}
