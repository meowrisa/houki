//! X11 window operations GPUI has no call for, made on a second connection: window ids
//! belong to the server, so any client may act on them.

use std::{
    collections::HashMap,
    sync::{Mutex, OnceLock},
};
use tokio::sync::mpsc;
use x11rb::{
    CURRENT_TIME,
    connection::Connection as _,
    properties::{WmSizeHints, WmSizeHintsSpecification},
    protocol::{
        Event,
        xproto::{
            Atom, AtomEnum, ChangeWindowAttributesAux, ClientMessageEvent, ConfigureWindowAux,
            ConnectionExt as _, EventMask, PropMode, UNMAP_NOTIFY_EVENT, UnmapNotifyEvent, Window,
        },
    },
    rust_connection::RustConnection,
    wrapper::ConnectionExt as _,
};

x11rb::atom_manager! {
    Atoms: AtomsCookie {
        WM_STATE,
        _NET_ACTIVE_WINDOW,
        _NET_FRAME_EXTENTS,
        _NET_WM_STATE,
        _NET_WM_STATE_ABOVE,
        _NET_WM_STATE_DEMANDS_ATTENTION,
        _NET_WM_STATE_FOCUSED,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_MAXIMIZED_VERT,
    }
}

/// `WM_STATE` values (ICCCM 4.1.3.1).
const WITHDRAWN: u32 = 0;
const ICONIC: u32 = 3;

struct X {
    conn: RustConnection,
    root: Window,
    atoms: Atoms,
}

/// What a withdrawn window has to get back: the window manager forgets both.
struct Hidden {
    states: Vec<Atom>,
    position: Option<(i32, i32)>,
}

static HIDDEN: Mutex<Option<HashMap<Window, Hidden>>> = Mutex::new(None);

fn hidden<R>(with: impl FnOnce(&mut HashMap<Window, Hidden>) -> R) -> R {
    let mut map = HIDDEN.lock().unwrap_or_else(|lock| lock.into_inner());
    with(map.get_or_insert_default())
}

fn connect() -> Option<X> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    let atoms = Atoms::new(&conn).ok()?.reply().ok()?;
    Some(X { conn, root, atoms })
}

fn x() -> Option<&'static X> {
    static X11: OnceLock<Option<X>> = OnceLock::new();
    X11.get_or_init(connect).as_ref()
}

impl X {
    fn values(&self, window: Window, property: Atom, kind: impl Into<Atom>) -> Vec<u32> {
        self.conn
            .get_property(false, window, property, kind, 0, 1024)
            .ok()
            .and_then(|cookie| cookie.reply().ok())
            .and_then(|reply| Some(reply.value32()?.collect()))
            .unwrap_or_default()
    }

    /// `None` until the window manager has taken the window over.
    fn wm_state(&self, window: Window) -> Option<u32> {
        let state = self.atoms.WM_STATE;
        self.values(window, state, state).first().copied()
    }

    fn states(&self, window: Window) -> Vec<Atom> {
        self.values(window, self.atoms._NET_WM_STATE, AtomEnum::ATOM)
    }

    /// Asks the window manager, which owns the state of a window it manages.
    fn ask(&self, window: Window, message: Atom, data: [u32; 5]) {
        let event = ClientMessageEvent::new(32, window, message, data);
        let _ = self.conn.send_event(
            false,
            self.root,
            EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
            event,
        );
    }

    /// Where the frame's top-left corner is, which is what a position hint places.
    fn position(&self, window: Window) -> Option<(i32, i32)> {
        let (left, top) = self.origin(window)?;
        let extents = self.values(window, self.atoms._NET_FRAME_EXTENTS, AtomEnum::CARDINAL);
        let edge = |index: usize| extents.get(index).map_or(0, |&edge| edge as i32);
        Some((left - edge(0), top - edge(2)))
    }

    /// The window's own top-left corner on the screen.
    fn origin(&self, window: Window) -> Option<(i32, i32)> {
        let at = self.conn.translate_coordinates(window, self.root, 0, 0);
        let at = at.ok()?.reply().ok()?;
        Some((i32::from(at.dst_x), i32::from(at.dst_y)))
    }
}

pub fn is_hidden(window: Window) -> bool {
    hidden(|map| map.contains_key(&window))
}

/// Takes the window off the screen and out of the taskbar.
pub fn hide(window: Window) {
    let Some(x) = x() else { return };
    if is_hidden(window) || x.wm_state(window) == Some(WITHDRAWN) {
        return;
    }
    let dropped = [
        x.atoms._NET_WM_STATE_HIDDEN,
        x.atoms._NET_WM_STATE_FOCUSED,
        x.atoms._NET_WM_STATE_DEMANDS_ATTENTION,
    ];
    let states: Vec<Atom> = x
        .states(window)
        .into_iter()
        .filter(|state| !dropped.contains(state))
        .collect();
    // A maximized window is left to the manager, which puts it back to its unmaximized
    // place when it lets go; where it is now is not where it should return to.
    let maximized = states.contains(&x.atoms._NET_WM_STATE_MAXIMIZED_VERT);
    let was = Hidden {
        position: (!maximized).then(|| x.position(window)).flatten(),
        states,
    };
    // Withdrawing is an unmap plus a synthetic event, so that an iconic window, which is
    // already unmapped, leaves the window manager too (ICCCM 4.1.4).
    let _ = x.conn.unmap_window(window);
    let gone = UnmapNotifyEvent {
        response_type: UNMAP_NOTIFY_EVENT,
        sequence: 0,
        event: x.root,
        window,
        from_configure: false,
    };
    let _ = x.conn.send_event(
        false,
        x.root,
        EventMask::SUBSTRUCTURE_REDIRECT | EventMask::SUBSTRUCTURE_NOTIFY,
        gone,
    );
    let _ = x.conn.flush();
    hidden(|map| map.insert(window, was));
}

/// Maps a hidden or minimized window again and asks for it to be brought forward.
pub fn show(window: Window) {
    let Some(x) = x() else { return };
    if let Some(was) = hidden(|map| map.remove(&window)) {
        let _ = x.conn.change_property32(
            PropMode::REPLACE,
            window,
            x.atoms._NET_WM_STATE,
            AtomEnum::ATOM,
            &was.states,
        );
        if let Some((left, top)) = was.position.or_else(|| x.origin(window)) {
            let hints = WmSizeHints::get_normal_hints(&x.conn, window)
                .ok()
                .and_then(|cookie| cookie.reply().ok().flatten());
            let mut hints = hints.unwrap_or_default();
            hints.position = Some((WmSizeHintsSpecification::UserSpecified, left, top));
            let _ = hints.set_normal_hints(&x.conn, window);
            let _ = x
                .conn
                .configure_window(window, &ConfigureWindowAux::new().x(left).y(top));
        }
    }
    let _ = x.conn.map_window(window);
    // Source 2, a pager: focus stealing prevention lets those through.
    x.ask(
        window,
        x.atoms._NET_ACTIVE_WINDOW,
        [2, CURRENT_TIME, 0, 0, 0],
    );
    let _ = x.conn.flush();
}

pub fn is_minimized(window: Window) -> bool {
    let Some(x) = x() else { return false };
    !is_hidden(window)
        && (x.wm_state(window) == Some(ICONIC)
            || x.states(window).contains(&x.atoms._NET_WM_STATE_HIDDEN))
}

pub fn set_above(window: Window, above: bool) {
    let Some(x) = x() else { return };
    let atom = x.atoms._NET_WM_STATE_ABOVE;
    let edit = |states: &mut Vec<Atom>| {
        states.retain(|&state| state != atom);
        if above {
            states.push(atom);
        }
    };
    if hidden(|map| map.get_mut(&window).map(|was| edit(&mut was.states))).is_some() {
        return;
    }
    // A window the manager has not taken over yet is read when it is; a message to the
    // manager would be ignored until then.
    if x.wm_state(window).is_none_or(|state| state == WITHDRAWN) {
        let mut states = x.states(window);
        edit(&mut states);
        let _ = x.conn.change_property32(
            PropMode::REPLACE,
            window,
            x.atoms._NET_WM_STATE,
            AtomEnum::ATOM,
            &states,
        );
    }
    x.ask(
        window,
        x.atoms._NET_WM_STATE,
        [u32::from(above), atom, 0, 1, 0],
    );
    let _ = x.conn.flush();
}

/// Marks the taskbar entry until the window is focused.
pub fn demand_attention(window: Window) {
    let Some(x) = x() else { return };
    let active = x.values(x.root, x.atoms._NET_ACTIVE_WINDOW, AtomEnum::WINDOW);
    if active.first() == Some(&window) || is_hidden(window) {
        return;
    }
    let attention = x.atoms._NET_WM_STATE_DEMANDS_ATTENTION;
    x.ask(window, x.atoms._NET_WM_STATE, [1, attention, 0, 1, 0]);
    let _ = x.conn.flush();
}

/// Reports each change of the window's state, which is how a minimize is heard of: it
/// changes neither the bounds nor anything else GPUI observes. The thread sleeps in the
/// server's socket, so an idle window costs nothing.
pub fn watch(window: Window) -> Option<mpsc::UnboundedReceiver<()>> {
    let x = connect()?;
    let events = EventMask::PROPERTY_CHANGE | EventMask::STRUCTURE_NOTIFY;
    x.conn
        .change_window_attributes(window, &ChangeWindowAttributesAux::new().event_mask(events))
        .ok()?
        .check()
        .ok()?;
    let (changed, changes) = mpsc::unbounded_channel();
    std::thread::Builder::new()
        .name("houki-window".into())
        .spawn(move || {
            while let Ok(event) = x.conn.wait_for_event() {
                match event {
                    Event::PropertyNotify(event)
                        if (event.atom == x.atoms.WM_STATE
                            || event.atom == x.atoms._NET_WM_STATE)
                            && changed.send(()).is_err() =>
                    {
                        break;
                    }
                    Event::DestroyNotify(_) => break,
                    _ => {}
                }
            }
        })
        .ok()?;
    Some(changes)
}
