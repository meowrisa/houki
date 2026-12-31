//! The X11 half of [`Platform`]: monitors from RandR, windows from the window manager's
//! list, thumbnails. Titles are private: they are returned to the picker and never logged.
//! X11 has no way for a window to ask not to be captured.

use super::pixmap::{Format, Grabber, Rect, UNREADABLE, blank, subtract};
use super::stream::Stream;
use crate::capture::{Frames, Monitor, Platform, Samples, Still, Window, WindowState, rules};
use crate::fail;
use crate::signal::Signal;
use aaacord_types::media::{CaptureKind, CaptureOptions, CaptureSource, MediaError};
use std::collections::HashMap;
use std::sync::{Arc, Mutex, PoisonError};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::composite::{self, ConnectionExt as _};
use x11rb::protocol::damage::{self, ConnectionExt as _};
use x11rb::protocol::randr::{self, ConnectionExt as _};
use x11rb::protocol::res::{self, ConnectionExt as _};
use x11rb::protocol::xfixes::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{
    AtomEnum, ConnectionExt as _, MapState, Visualid, Window as XWindow, WindowClass,
};
use x11rb::rust_connection::RustConnection;

const NO_SERVER: &str = "Couldn't reach the X server.";
const NO_LIST: &str = "The displays could not be listed.";
const NO_COMPOSITE: &str = "This X server can't capture single windows.";
/// The most windows looked at in one list.
const MAX_WINDOWS: usize = 1024;

x11rb::atom_manager! {
    pub(super) Atoms: AtomsCookie {
        UTF8_STRING,
        WM_STATE,
        _NET_CLIENT_LIST,
        _NET_CLIENT_LIST_STACKING,
        _NET_CURRENT_DESKTOP,
        _NET_WM_DESKTOP,
        _NET_WM_NAME,
        _NET_WM_PID,
        _NET_WM_STATE,
        _NET_WM_STATE_HIDDEN,
        _NET_WM_STATE_SKIP_TASKBAR,
        _NET_WM_WINDOW_TYPE,
        _NET_WM_WINDOW_TYPE_DESKTOP,
        _NET_WM_WINDOW_TYPE_DOCK,
        _NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
        _NET_WM_WINDOW_TYPE_MENU,
        _NET_WM_WINDOW_TYPE_NOTIFICATION,
        _NET_WM_WINDOW_TYPE_POPUP_MENU,
        _NET_WM_WINDOW_TYPE_SPLASH,
        _NET_WM_WINDOW_TYPE_TOOLBAR,
        _NET_WM_WINDOW_TYPE_TOOLTIP,
        _NET_WM_WINDOW_TYPE_UTILITY,
    }
}

/// One connection and what its server can do.
pub(super) struct Server {
    pub conn: RustConnection,
    pub root: XWindow,
    pub atoms: Atoms,
    pub visual: Visualid,
    pub depth: u8,
    /// Held by a compositing manager, which keeps every window's picture apart.
    compositor: u32,
    pub composite: bool,
    pub damage: bool,
    pub xfixes: bool,
    randr: bool,
    res: bool,
}

impl Server {
    pub fn connect(display: Option<&str>) -> Result<Self, MediaError> {
        let failed = || fail(NO_SERVER);
        let (conn, screen) = x11rb::connect(display).map_err(|_| failed())?;
        let setup = conn.setup().roots.get(screen).ok_or_else(failed)?;
        let (root, visual, depth) = (setup.root, setup.root_visual, setup.root_depth);
        let atoms = Atoms::new(&conn)
            .map_err(|_| failed())?
            .reply()
            .map_err(|_| failed())?;
        let compositor = conn
            .intern_atom(false, format!("_NET_WM_CM_S{screen}").as_bytes())
            .map_err(|_| failed())?
            .reply()
            .map_err(|_| failed())?
            .atom;
        let has = |name| conn.extension_information(name).ok().flatten().is_some();
        let composite = has(composite::X11_EXTENSION_NAME)
            && conn.composite_query_version(0, 4).is_ok_and(|c| {
                c.reply()
                    .is_ok_and(|v| (v.major_version, v.minor_version) >= (0, 2))
            });
        let damage = has(damage::X11_EXTENSION_NAME)
            && conn
                .damage_query_version(1, 1)
                .is_ok_and(|c| c.reply().is_ok());
        let xfixes = has(xfixes::X11_EXTENSION_NAME)
            && conn
                .xfixes_query_version(5, 0)
                .is_ok_and(|c| c.reply().is_ok());
        let randr = has(randr::X11_EXTENSION_NAME)
            && conn.randr_query_version(1, 5).is_ok_and(|c| {
                c.reply()
                    .is_ok_and(|v| (v.major_version, v.minor_version) >= (1, 5))
            });
        let res = has(res::X11_EXTENSION_NAME)
            && conn.res_query_version(1, 2).is_ok_and(|c| {
                c.reply()
                    .is_ok_and(|v| (v.server_major, v.server_minor) >= (1, 2))
            });
        Ok(Self {
            conn,
            root,
            atoms,
            visual,
            depth,
            compositor,
            composite,
            damage,
            xfixes,
            randr,
            res,
        })
    }

    pub fn compositing(&self) -> bool {
        self.conn
            .get_selection_owner(self.compositor)
            .is_ok_and(|c| c.reply().is_ok_and(|r| r.owner != x11rb::NONE))
    }

    fn property(&self, window: XWindow, property: u32) -> Vec<u32> {
        self.conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 4096)
            .ok()
            .and_then(|c| c.reply().ok())
            .and_then(|r| Some(r.value32()?.collect()))
            .unwrap_or_default()
    }

    fn text(&self, window: XWindow, property: u32) -> Option<(u32, Vec<u8>)> {
        let reply = self
            .conn
            .get_property(false, window, property, AtomEnum::ANY, 0, 512)
            .ok()?
            .reply()
            .ok()?;
        (reply.format == 8 && !reply.value.is_empty()).then_some((reply.type_, reply.value))
    }

    fn title(&self, window: XWindow) -> String {
        if let Some((_, value)) = self.text(window, self.atoms._NET_WM_NAME) {
            return String::from_utf8_lossy(&value).into_owned();
        }
        match self.text(window, AtomEnum::WM_NAME.into()) {
            Some((kind, value)) if kind == u32::from(AtomEnum::STRING) => {
                value.into_iter().map(char::from).collect()
            }
            Some((_, value)) => String::from_utf8_lossy(&value).into_owned(),
            None => String::new(),
        }
    }

    /// The class half of `WM_CLASS`, which is how programs name themselves.
    fn class(&self, window: XWindow) -> String {
        self.text(window, AtomEnum::WM_CLASS.into())
            .and_then(|(_, value)| {
                let class = value.split(|&b| b == 0).nth(1)?;
                Some(String::from_utf8_lossy(class).into_owned())
            })
            .unwrap_or_default()
    }

    /// The program behind a window: what the server knows of the client, else what the
    /// window claims. `own` wins, so our windows are never offered.
    fn process(&self, window: XWindow, own: u32) -> u32 {
        let claimed = self
            .property(window, self.atoms._NET_WM_PID)
            .first()
            .copied()
            .unwrap_or(0);
        if claimed == own {
            return own;
        }
        let spec = res::ClientIdSpec {
            client: window,
            mask: res::ClientIdMask::LOCAL_CLIENT_PID,
        };
        self.res
            .then(|| self.conn.res_query_client_ids(&[spec]).ok()?.reply().ok())
            .flatten()
            .and_then(|r| r.ids.first()?.value.first().copied())
            .filter(|&pid| pid != 0)
            .unwrap_or(claimed)
    }

    pub fn viewable(&self, window: XWindow) -> Option<bool> {
        let attributes = self.conn.get_window_attributes(window).ok()?.reply().ok()?;
        Some(attributes.map_state == MapState::VIEWABLE)
    }

    /// Where the window's inside starts on the screen.
    pub fn origin(&self, window: XWindow) -> Option<(i32, i32)> {
        let at = self
            .conn
            .translate_coordinates(window, self.root, 0, 0)
            .ok()?
            .reply()
            .ok()?;
        Some((i32::from(at.dst_x), i32::from(at.dst_y)))
    }

    pub fn screen(&self) -> Option<Rect> {
        let geometry = self.conn.get_geometry(self.root).ok()?.reply().ok()?;
        Some(Rect::new(
            0,
            0,
            geometry.width.into(),
            geometry.height.into(),
        ))
    }

    pub fn children(&self, window: XWindow) -> Option<Vec<XWindow>> {
        Some(self.conn.query_tree(window).ok()?.reply().ok()?.children)
    }

    /// The window and its ancestors below the root.
    pub fn chain(&self, window: XWindow) -> Option<Vec<XWindow>> {
        let mut chain = vec![window];
        while chain.len() < 32 {
            let tree = self.conn.query_tree(*chain.last()?).ok()?.reply().ok()?;
            if tree.parent == self.root || tree.parent == x11rb::NONE {
                return Some(chain);
            }
            chain.push(tree.parent);
        }
        None
    }

    /// The window's size and the parts of it, in its own coordinates, that are not what
    /// the screen shows there: off screen, cut off by a parent or under something else.
    pub fn hidden(&self, chain: &[XWindow]) -> Option<((u32, u32), Vec<Rect>)> {
        let window = *chain.first()?;
        let geometry = self.conn.get_geometry(window).ok()?.reply().ok()?;
        let bounds = Rect::new(0, 0, geometry.width.into(), geometry.height.into());
        let (x, y) = self.origin(window)?;
        let mut clip = bounds;
        let mut hidden = Vec::new();
        for (level, &node) in chain.iter().enumerate() {
            let parent = chain.get(level + 1).copied().unwrap_or(self.root);
            let parent_area = if parent == self.root {
                self.screen()?.translate(-x, -y)
            } else {
                let size = self.conn.get_geometry(parent).ok()?.reply().ok()?;
                let at = self.origin(parent)?;
                Rect::new(at.0 - x, at.1 - y, size.width.into(), size.height.into())
            };
            clip = clip.intersect(parent_area);
            let siblings = self.children(parent)?;
            let above = siblings.iter().position(|&w| w == node)? + 1;
            for &other in &siblings[above..] {
                let Some(attributes) = self
                    .conn
                    .get_window_attributes(other)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                if attributes.map_state != MapState::VIEWABLE
                    || attributes.class == WindowClass::INPUT_ONLY
                {
                    continue;
                }
                let Some(over) = self
                    .conn
                    .get_geometry(other)
                    .ok()
                    .and_then(|c| c.reply().ok())
                else {
                    continue;
                };
                let border = 2 * i32::from(over.border_width);
                let covered = Rect::new(
                    parent_area.x + i32::from(over.x),
                    parent_area.y + i32::from(over.y),
                    i32::from(over.width) + border,
                    i32::from(over.height) + border,
                )
                .intersect(bounds);
                if !covered.empty() {
                    hidden.push(covered);
                }
            }
        }
        let mut outside = vec![bounds];
        subtract(&mut outside, clip);
        hidden.extend(outside);
        Some(((bounds.width as u32, bounds.height as u32), hidden))
    }

    /// The window's picture without disturbing it. With a compositing manager its frame
    /// already has a picture of its own; without one only what the screen shows of it is
    /// read, and the rest is black.
    fn still(&self, window: XWindow, grabber: &mut Grabber) -> Option<Still> {
        if !self.viewable(window)? {
            return None;
        }
        let chain = self.chain(window)?;
        let ((width, height), hidden) = self.hidden(&chain)?;
        if !rules::surface_ok(width, height) {
            return None;
        }
        let mut data = vec![0; width as usize * height as usize * 4];
        let top = *chain.last()?;
        if self.composite && self.compositing() {
            let pixmap = self.conn.generate_id().ok()?;
            if self
                .conn
                .composite_name_window_pixmap(top, pixmap)
                .ok()?
                .check()
                .is_ok()
            {
                let inside = self
                    .conn
                    .translate_coordinates(window, top, 0, 0)
                    .ok()?
                    .reply()
                    .ok()?;
                let frame = self.conn.get_geometry(pixmap).ok()?.reply().ok()?;
                let attributes = self.conn.get_window_attributes(top).ok()?.reply().ok()?;
                let format = Format::of(&self.conn, attributes.visual, frame.depth).ok()?;
                let border =
                    i32::from(self.conn.get_geometry(top).ok()?.reply().ok()?.border_width);
                let wanted = Rect::new(
                    i32::from(inside.dst_x) + border,
                    i32::from(inside.dst_y) + border,
                    width as i32,
                    height as i32,
                );
                let area =
                    wanted.intersect(Rect::new(0, 0, frame.width.into(), frame.height.into()));
                let copied = (!area.empty())
                    .then(|| grabber.grab(&self.conn, pixmap, area, format).ok())
                    .flatten()
                    .map(|pixels| {
                        place(
                            &mut data,
                            width,
                            pixels,
                            area.translate(-wanted.x, -wanted.y),
                        );
                    });
                let _ = self.conn.free_pixmap(pixmap);
                copied?;
                return Some(Still {
                    data,
                    width,
                    height,
                });
            }
        }
        let (x, y) = self.origin(window)?;
        let on_screen = Rect::new(x, y, width as i32, height as i32).intersect(self.screen()?);
        if on_screen.empty() {
            return None;
        }
        let format = Format::of(&self.conn, self.visual, self.depth).ok()?;
        let pixels = grabber
            .grab(&self.conn, self.root, on_screen, format)
            .ok()?;
        place(&mut data, width, pixels, on_screen.translate(-x, -y));
        blank(&mut data, width as usize * 4, (width, height), &hidden);
        Some(Still {
            data,
            width,
            height,
        })
    }

    pub fn monitors(&self) -> Result<Vec<Monitor>, MediaError> {
        let failed = || fail(NO_LIST);
        let found = self
            .randr
            .then(|| {
                self.conn
                    .randr_get_monitors(self.root, true)
                    .ok()?
                    .reply()
                    .ok()
            })
            .flatten()
            .map(|r| r.monitors)
            .unwrap_or_default();
        if found.is_empty() {
            let screen = self.screen().ok_or_else(failed)?;
            return Ok(vec![Monitor {
                handle: self.root as isize,
                device: "Screen".into(),
                left: 0,
                top: 0,
                width: screen.width as u32,
                height: screen.height as u32,
                primary: true,
            }]);
        }
        Ok(found
            .into_iter()
            .map(|monitor| {
                // The name's atom stays the same however the screens are arranged.
                let device = self
                    .conn
                    .get_atom_name(monitor.name)
                    .ok()
                    .and_then(|c| c.reply().ok())
                    .map(|r| String::from_utf8_lossy(&r.name).into_owned())
                    .unwrap_or_default();
                Monitor {
                    handle: monitor.name as isize,
                    device,
                    left: monitor.x.into(),
                    top: monitor.y.into(),
                    width: monitor.width.into(),
                    height: monitor.height.into(),
                    primary: monitor.primary,
                }
            })
            .collect())
    }

    fn describe(&self, window: XWindow, desktop: Option<u32>, own: u32) -> Option<Window> {
        let attributes = self.conn.get_window_attributes(window).ok()?.reply().ok()?;
        let geometry = self.conn.get_geometry(window).ok()?.reply().ok()?;
        let atoms = &self.atoms;
        let states = self.property(window, atoms._NET_WM_STATE);
        let viewable = attributes.map_state == MapState::VIEWABLE;
        // ICCCM `IconicState`.
        let minimized = !viewable
            && (self.property(window, atoms.WM_STATE).first() == Some(&3)
                || states.contains(&atoms._NET_WM_STATE_HIDDEN));
        // A window on another desktop has no picture to give.
        let elsewhere = !viewable
            && self
                .property(window, atoms._NET_WM_DESKTOP)
                .first()
                .is_some_and(|&on| on != u32::MAX && desktop.is_some_and(|current| current != on));
        let tools = [
            atoms._NET_WM_WINDOW_TYPE_DESKTOP,
            atoms._NET_WM_WINDOW_TYPE_DOCK,
            atoms._NET_WM_WINDOW_TYPE_DROPDOWN_MENU,
            atoms._NET_WM_WINDOW_TYPE_MENU,
            atoms._NET_WM_WINDOW_TYPE_NOTIFICATION,
            atoms._NET_WM_WINDOW_TYPE_POPUP_MENU,
            atoms._NET_WM_WINDOW_TYPE_SPLASH,
            atoms._NET_WM_WINDOW_TYPE_TOOLBAR,
            atoms._NET_WM_WINDOW_TYPE_TOOLTIP,
            atoms._NET_WM_WINDOW_TYPE_UTILITY,
        ];
        let tool = states.contains(&atoms._NET_WM_STATE_SKIP_TASKBAR)
            || self
                .property(window, atoms._NET_WM_WINDOW_TYPE)
                .iter()
                .any(|kind| tools.contains(kind));
        Some(Window {
            handle: window as isize,
            process: self.process(window, own),
            title: self.title(window),
            class: self.class(window),
            visible: viewable || minimized,
            cloaked: elsewhere,
            tool,
            width: geometry.width.into(),
            height: geometry.height.into(),
        })
    }

    /// The window manager's windows, the topmost first.
    pub fn windows(&self, own: u32) -> Vec<Window> {
        let mut list = self.property(self.root, self.atoms._NET_CLIENT_LIST_STACKING);
        if list.is_empty() {
            list = self.property(self.root, self.atoms._NET_CLIENT_LIST);
        }
        let desktop = self
            .property(self.root, self.atoms._NET_CURRENT_DESKTOP)
            .first()
            .copied();
        list.into_iter()
            .rev()
            .take(MAX_WINDOWS)
            .filter_map(|window| self.describe(window, desktop, own))
            .collect()
    }

    fn alive(&self) -> bool {
        loop {
            match self.conn.poll_for_event() {
                Ok(Some(_)) => {}
                Ok(None) => return true,
                Err(_) => return false,
            }
        }
    }
}

/// Copies packed BGRA rows into `area` of a picture `width` wide.
fn place(out: &mut [u8], width: u32, pixels: &[u8], area: Rect) {
    let row = area.width as usize * 4;
    for (y, line) in pixels
        .chunks_exact(row)
        .take(area.height as usize)
        .enumerate()
    {
        let start = ((area.y as usize + y) * width as usize + area.x as usize) * 4;
        out[start..start + row].copy_from_slice(line);
    }
}

pub(crate) struct X11 {
    /// The display to open; `DISPLAY` when unset.
    display: Option<String>,
    own: u32,
    server: Mutex<Option<Arc<Server>>>,
    /// Class names seen while listing, by program.
    names: Mutex<HashMap<u32, String>>,
}

impl X11 {
    pub fn new(display: Option<String>, own: u32) -> Self {
        Self {
            display,
            own,
            server: Mutex::default(),
            names: Mutex::default(),
        }
    }

    fn server(&self) -> Result<Arc<Server>, MediaError> {
        let mut held = self.server.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(server) = held.as_ref().filter(|s| s.alive()) {
            return Ok(server.clone());
        }
        let server = Arc::new(Server::connect(self.display.as_deref())?);
        *held = Some(server.clone());
        Ok(server)
    }
}

fn xid(handle: isize) -> Option<XWindow> {
    u32::try_from(handle).ok().filter(|&id| id != 0)
}

impl Platform for X11 {
    fn own_process(&self) -> u32 {
        self.own
    }

    fn monitors(&self) -> Result<Vec<Monitor>, MediaError> {
        self.server()?.monitors()
    }

    fn windows(&self) -> Result<Vec<Window>, MediaError> {
        let server = self.server()?;
        if !server.composite {
            return Ok(Vec::new());
        }
        let windows = server.windows(self.own);
        let mut names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        names.clear();
        for window in windows.iter().filter(|w| !w.class.is_empty()) {
            names.entry(window.process).or_insert(window.class.clone());
        }
        Ok(windows)
    }

    fn app_name(&self, process: u32) -> String {
        // Windows of unknown programs share no name.
        if process == 0 {
            return String::new();
        }
        let names = self.names.lock().unwrap_or_else(PoisonError::into_inner);
        names.get(&process).cloned().unwrap_or_else(|| {
            std::fs::read_to_string(format!("/proc/{process}/comm")).unwrap_or_default()
        })
    }

    fn window(&self, handle: isize) -> Option<WindowState> {
        let server = self.server().ok()?;
        let window = xid(handle).filter(|&w| w != server.root)?;
        server.viewable(window)?;
        Some(WindowState {
            process: server.process(window, self.own),
            hidden_from_capture: false,
        })
    }

    fn monitor(&self, handle: isize) -> Option<Monitor> {
        self.monitors()
            .ok()?
            .into_iter()
            .find(|m| m.handle == handle)
    }

    fn still(&self, source: &CaptureSource) -> Option<Still> {
        let server = self.server().ok()?;
        let mut grabber = Grabber::default();
        match source.kind {
            CaptureKind::Window => server.still(xid(source.handle)?, &mut grabber),
            CaptureKind::Monitor => {
                let monitor = self.monitor(source.handle)?;
                let area = Rect::new(
                    monitor.left,
                    monitor.top,
                    monitor.width as i32,
                    monitor.height as i32,
                )
                .intersect(server.screen()?);
                if area.empty() || !rules::surface_ok(area.width as u32, area.height as u32) {
                    return None;
                }
                let format = Format::of(&server.conn, server.visual, server.depth).ok()?;
                let data = grabber
                    .grab(&server.conn, server.root, area, format)
                    .ok()?
                    .to_vec();
                Some(Still {
                    data,
                    width: area.width as u32,
                    height: area.height as u32,
                })
            }
        }
    }

    fn video(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Box<dyn Frames>, MediaError> {
        // Its own connection, so that its events wake only it.
        let server = Server::connect(self.display.as_deref())?;
        let stream = match source.kind {
            CaptureKind::Window => {
                if !server.composite {
                    return Err(fail(NO_COMPOSITE));
                }
                let window = xid(source.handle).ok_or_else(|| fail(rules::WINDOW_GONE))?;
                Stream::window(server, window, options, wake)?
            }
            CaptureKind::Monitor => {
                let monitor = self
                    .monitor(source.handle)
                    .ok_or_else(|| fail(rules::DISPLAY_CHANGED))?;
                Stream::monitor(server, monitor, options, wake)?
            }
        };
        Ok(Box::new(stream))
    }

    fn sound(&self, wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError> {
        super::linux_sound::open(wake)
    }
}

pub(super) fn unreadable() -> MediaError {
    fail(UNREADABLE)
}
