//! A running X11 capture. Damage says when there is something new, so a still screen costs
//! nothing; only the pointer, when shown, is asked for at the frame rate.
//!
//! A window is read from the pixmap Composite keeps for it, so what lies on top of it never
//! shows. Without a compositing manager that pixmap starts as a copy of the screen, covers
//! and all: those parts stay black until the window has drawn them itself.

use super::pixmap::{Cursor, Format, Grabber, Rect, blank, subtract};
use super::x11::{Server, unreadable};
use crate::capture::{FrameView, Frames, Monitor, rules};
use crate::fail;
use crate::signal::Signal;
use aaacord_types::media::{CaptureOptions, MediaError};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;
use x11rb::connection::Connection;
use x11rb::protocol::Event;
use x11rb::protocol::composite::{ConnectionExt as _, Redirect};
use x11rb::protocol::damage::{ConnectionExt as _, ReportLevel};
use x11rb::protocol::randr::{ConnectionExt as _, NotifyMask};
use x11rb::protocol::xfixes::{ConnectionExt as _, CursorNotifyMask};
use x11rb::protocol::xproto::{
    ChangeWindowAttributesAux, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask,
    MapState, Window as XWindow, WindowClass,
};

/// The most windows inside a window asked to draw themselves again.
const MAX_INSIDE: usize = 512;

/// Events as they arrive, read on a thread of their own so that they wake the capture.
struct Events {
    server: Arc<Server>,
    queue: Arc<Mutex<VecDeque<Event>>>,
    broken: Arc<AtomicBool>,
    /// A window of ours, told to end the thread.
    control: XWindow,
    thread: Option<JoinHandle<()>>,
}

impl Events {
    fn new(server: Arc<Server>, wake: Arc<Signal>) -> Result<Self, MediaError> {
        let conn = &server.conn;
        let control = conn.generate_id().map_err(|_| unreadable())?;
        conn.create_window(
            0,
            control,
            server.root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .map_err(|_| unreadable())?
        .check()
        .map_err(|_| unreadable())?;
        let queue = Arc::new(Mutex::new(VecDeque::new()));
        let broken = Arc::new(AtomicBool::new(false));
        let (reader, inbox, dead) = (server.clone(), queue.clone(), broken.clone());
        let thread = std::thread::Builder::new()
            .name("aaacord x11 events".into())
            .spawn(move || {
                loop {
                    match reader.conn.wait_for_event() {
                        Ok(Event::ClientMessage(m)) if m.window == control => break,
                        Ok(event) => inbox
                            .lock()
                            .unwrap_or_else(PoisonError::into_inner)
                            .push_back(event),
                        Err(_) => {
                            dead.store(true, Ordering::Release);
                            wake.set();
                            break;
                        }
                    }
                    wake.set();
                }
            })
            .map_err(|_| unreadable())?;
        Ok(Self {
            server,
            queue,
            broken,
            control,
            thread: Some(thread),
        })
    }

    fn take(&self) -> VecDeque<Event> {
        std::mem::take(&mut *self.queue.lock().unwrap_or_else(PoisonError::into_inner))
    }
}

impl Drop for Events {
    fn drop(&mut self) {
        let message = ClientMessageEvent::new(32, self.control, self.server.root, [0; 5]);
        let conn = &self.server.conn;
        // With no event mask, the event goes to the window's maker: us.
        let sent = conn
            .send_event(false, self.control, EventMask::NO_EVENT, message)
            .is_ok()
            && conn.flush().is_ok();
        if let Some(thread) = self.thread.take()
            && (sent || self.broken.load(Ordering::Acquire))
        {
            let _ = thread.join();
        }
    }
}

/// Keeps every other client still while held, so that what covers a window is what its
/// new pixmap was copied from.
struct Held<'a>(&'a Server);

impl<'a> Held<'a> {
    fn new(server: &'a Server) -> Result<Self, MediaError> {
        server.conn.grab_server().map_err(|_| unreadable())?;
        Ok(Self(server))
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        let _ = self.0.conn.ungrab_server();
        let _ = self.0.conn.flush();
    }
}

/// What a redirected window draws into, as of the last time it was looked at.
struct Picture {
    pixmap: u32,
    format: Format,
    size: (u32, u32),
    border: i32,
}

struct Shown {
    window: XWindow,
    /// The window and its ancestors, the outermost last.
    chain: Vec<XWindow>,
    picture: Option<Picture>,
    /// Parts of the pixmap that may hold something else's picture.
    hidden: Vec<Rect>,
    redirected: bool,
    /// The pixmap was replaced, or there is none yet.
    stale: bool,
}

enum Target {
    Monitor { handle: isize, area: Rect },
    Window(Shown),
}

#[derive(Default)]
struct Pointer {
    /// Position on the screen and the top-level window under it.
    at: (i32, i32, XWindow),
    /// It was over what is shared.
    over: bool,
    image: Option<Cursor>,
}

struct Damage {
    id: u32,
    /// Every drawn rectangle is reported, as long as something is still hidden.
    detailed: bool,
}

pub(super) struct Stream {
    server: Arc<Server>,
    events: Events,
    target: Target,
    damage: Option<Damage>,
    pointer: Option<Pointer>,
    grabber: Grabber,
    /// Something has changed since the last picture.
    changed: bool,
    gone: bool,
    interval: Duration,
}

impl Stream {
    fn new(
        server: Server,
        target: Target,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Self, MediaError> {
        let server = Arc::new(server);
        let events = Events::new(server.clone(), wake)?;
        let pointer = (options.cursor && server.xfixes).then(Pointer::default);
        if pointer.is_some() {
            server
                .conn
                .xfixes_select_cursor_input(server.root, CursorNotifyMask::DISPLAY_CURSOR)
                .map_err(|_| unreadable())?;
        }
        Ok(Self {
            server,
            events,
            target,
            damage: None,
            pointer,
            grabber: Grabber::default(),
            changed: true,
            gone: false,
            interval: Duration::from_secs(1) / options.fps.max(1),
        })
    }

    pub fn monitor(
        server: Server,
        monitor: Monitor,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Self, MediaError> {
        let area = monitor_area(&server, &monitor).ok_or_else(|| fail(rules::BAD_SIZE))?;
        // Refused now rather than after the share has started.
        Format::of(&server.conn, server.visual, server.depth)?;
        let target = Target::Monitor {
            handle: monitor.handle,
            area,
        };
        let mut stream = Self::new(server, target, options, wake)?;
        let _ = stream
            .server
            .conn
            .randr_select_input(stream.server.root, NotifyMask::SCREEN_CHANGE);
        stream.watch(stream.server.root, false);
        let _ = stream.server.conn.flush();
        Ok(stream)
    }

    pub fn window(
        server: Server,
        window: XWindow,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Self, MediaError> {
        let target = Target::Window(Shown {
            window,
            chain: vec![window],
            picture: None,
            hidden: Vec::new(),
            redirected: false,
            stale: true,
        });
        let mut stream = Self::new(server, target, options, wake)?;
        // Destruction is heard of even while the window is minimised.
        stream.listen(window);
        match stream.server.viewable(window) {
            None => return Err(fail(rules::WINDOW_GONE)),
            // Minimised: it is redirected once it shows again.
            Some(false) => {}
            Some(true) => stream.arm()?,
        }
        let _ = stream.server.conn.flush();
        Ok(stream)
    }

    fn listen(&self, window: XWindow) {
        let aux = ChangeWindowAttributesAux::new().event_mask(EventMask::STRUCTURE_NOTIFY);
        if let Ok(cookie) = self.server.conn.change_window_attributes(window, &aux) {
            cookie.ignore_error();
        }
    }

    /// Starts hearing of drawing on `drawable`. Without the extension every frame is read.
    fn watch(&mut self, drawable: u32, detailed: bool) {
        if !self.server.damage {
            return;
        }
        let conn = &self.server.conn;
        if let Some(old) = self.damage.take()
            && let Ok(cookie) = conn.damage_destroy(old.id)
        {
            cookie.ignore_error();
        }
        let level = if detailed {
            ReportLevel::RAW_RECTANGLES
        } else {
            ReportLevel::NON_EMPTY
        };
        let Ok(id) = conn.generate_id() else {
            return;
        };
        if conn
            .damage_create(id, drawable, level)
            .is_ok_and(|c| c.check().is_ok())
        {
            self.damage = Some(Damage { id, detailed });
        }
    }

    /// Looks at the window anew: redirects it, takes its current pixmap and notes what of
    /// that cannot be trusted.
    fn arm(&mut self) -> Result<(), MediaError> {
        let Target::Window(shown) = &self.target else {
            return Ok(());
        };
        let (window, redirected) = (shown.window, shown.redirected);
        let old = shown.picture.as_ref().map(|p| p.pixmap);
        let gone = || fail(rules::WINDOW_CLOSED);
        let server = self.server.clone();
        let conn = &server.conn;
        let (chain, picture, hidden) = {
            let held = Held::new(&server)?;
            let attributes = conn
                .get_window_attributes(window)
                .map_err(|_| gone())?
                .reply()
                .map_err(|_| gone())?;
            if attributes.map_state != MapState::VIEWABLE {
                return Ok(());
            }
            let chain = server.chain(window).ok_or_else(gone)?;
            let (size, covered) = server.hidden(&chain).ok_or_else(gone)?;
            if !rules::surface_ok(size.0, size.1) {
                return Err(fail(rules::BAD_SIZE));
            }
            if !redirected {
                conn.composite_redirect_window(window, Redirect::AUTOMATIC)
                    .map_err(|_| gone())?
                    .check()
                    .map_err(|_| gone())?;
            }
            if let Some(old) = old {
                let _ = conn.free_pixmap(old);
            }
            let pixmap = conn.generate_id().map_err(|_| gone())?;
            conn.composite_name_window_pixmap(window, pixmap)
                .map_err(|_| gone())?
                .check()
                .map_err(|_| gone())?;
            let geometry = conn
                .get_geometry(window)
                .map_err(|_| gone())?
                .reply()
                .map_err(|_| gone())?;
            let picture = Picture {
                pixmap,
                format: Format::of(conn, attributes.visual, geometry.depth)?,
                size,
                border: geometry.border_width.into(),
            };
            let hidden = if server.compositing() {
                Vec::new()
            } else if redirected {
                // A replaced pixmap was copied at a moment nobody saw.
                vec![Rect::new(0, 0, size.0 as i32, size.1 as i32)]
            } else {
                covered
            };
            // Listened for before anything can be drawn again.
            self.watch(window, !hidden.is_empty());
            drop(held);
            (chain, picture, hidden)
        };
        for &ancestor in &chain {
            self.listen(ancestor);
        }
        if !hidden.is_empty() {
            self.redraw(window);
        }
        if let Target::Window(shown) = &mut self.target {
            shown.chain = chain;
            shown.picture = Some(picture);
            shown.hidden = hidden;
            shown.redirected = true;
            shown.stale = false;
        }
        self.changed = true;
        Ok(())
    }

    /// Asks the window and everything inside it to draw itself again.
    fn redraw(&self, window: XWindow) {
        let conn = &self.server.conn;
        let mut waiting = vec![window];
        let mut asked = 0;
        while let Some(next) = waiting.pop() {
            asked += 1;
            if asked > MAX_INSIDE {
                break;
            }
            if next != window && self.server.viewable(next) != Some(true) {
                continue;
            }
            if let Ok(cookie) = conn.clear_area(true, next, 0, 0, 0, 0) {
                cookie.ignore_error();
            }
            waiting.extend(self.server.children(next).unwrap_or_default());
        }
        let _ = conn.flush();
    }

    fn hear(&mut self) {
        for event in self.events.take() {
            match (&mut self.target, event) {
                (target, Event::DamageNotify(e))
                    if self.damage.as_ref().is_some_and(|d| d.id == e.damage) =>
                {
                    self.changed = true;
                    if let Target::Window(shown) = target {
                        let drawn = Rect::new(
                            e.area.x.into(),
                            e.area.y.into(),
                            e.area.width.into(),
                            e.area.height.into(),
                        );
                        subtract(&mut shown.hidden, drawn);
                    }
                }
                (Target::Window(shown), Event::ConfigureNotify(e)) if e.window == shown.window => {
                    let size = (u32::from(e.width), u32::from(e.height));
                    shown.stale |= shown.picture.as_ref().is_some_and(|p| p.size != size);
                }
                (Target::Window(shown), Event::MapNotify(e)) => {
                    shown.stale |= shown.chain.contains(&e.window);
                }
                (Target::Window(shown), Event::ReparentNotify(e)) => {
                    shown.stale |= shown.chain.contains(&e.window);
                }
                (Target::Window(shown), Event::DestroyNotify(e)) => {
                    self.gone |= e.window == shown.window;
                }
                (Target::Monitor { handle, area }, Event::RandrScreenChangeNotify(_)) => {
                    let now = self
                        .server
                        .monitors()
                        .ok()
                        .and_then(|all| all.into_iter().find(|m| m.handle == *handle))
                        .and_then(|m| monitor_area(&self.server, &m));
                    match now {
                        Some(now) if (now.width, now.height) == (area.width, area.height) => {
                            *area = now;
                            self.changed = true;
                        }
                        _ => self.gone = true,
                    }
                }
                (_, Event::XfixesCursorNotify(_)) => {
                    if let Some(pointer) = &mut self.pointer {
                        pointer.image = None;
                    }
                }
                _ => {}
            }
        }
    }

    /// Follows the pointer; true when the picture of it would differ.
    fn point(&mut self) -> bool {
        let Some(pointer) = &mut self.pointer else {
            return false;
        };
        let conn = &self.server.conn;
        let Some(now) = conn
            .query_pointer(self.server.root)
            .ok()
            .and_then(|c| c.reply().ok())
        else {
            return false;
        };
        let at = (i32::from(now.root_x), i32::from(now.root_y), now.child);
        let moved = pointer.at != at;
        pointer.at = at;
        let over = match &self.target {
            Target::Monitor { area, .. } => !Rect::new(at.0, at.1, 1, 1).intersect(*area).empty(),
            // Only over this window itself, not what covers it.
            Target::Window(shown) => shown.chain.last() == Some(&at.2),
        };
        let was = std::mem::replace(&mut pointer.over, over);
        let stale = pointer.image.is_none();
        if stale {
            pointer.image = conn
                .xfixes_get_cursor_image()
                .ok()
                .and_then(|c| c.reply().ok())
                .map(|image| Cursor {
                    size: (image.width.into(), image.height.into()),
                    hot: (image.xhot.into(), image.yhot.into()),
                    pixels: image.cursor_image,
                });
        }
        // Elsewhere it changes nothing in the picture.
        (moved || stale) && (over || was)
    }
}

fn monitor_area(server: &Server, monitor: &Monitor) -> Option<Rect> {
    let area = Rect::new(
        monitor.left,
        monitor.top,
        monitor.width as i32,
        monitor.height as i32,
    )
    .intersect(server.screen()?);
    (!area.empty() && rules::surface_ok(area.width as u32, area.height as u32)).then_some(area)
}

impl Frames for Stream {
    fn newest(&mut self, take: &mut dyn FnMut(FrameView<'_>)) -> Result<bool, MediaError> {
        self.hear();
        if self.events.broken.load(Ordering::Acquire) {
            return Err(unreadable());
        }
        if self.gone {
            return Ok(false);
        }
        if let Target::Window(shown) = &self.target {
            match self.server.viewable(shown.window) {
                None => {
                    self.gone = true;
                    return Ok(false);
                }
                // Minimised: the share keeps its last picture.
                Some(false) => return Ok(false),
                Some(true) if shown.stale => self.arm()?,
                Some(true) => {}
            }
        }
        let moved = self.point();
        // Without Damage every frame may differ.
        if !(self.changed || moved || self.damage.is_none()) {
            return Ok(false);
        }
        if self.changed
            && let Some(damage) = &self.damage
            && let Ok(cookie) =
                self.server
                    .conn
                    .damage_subtract(damage.id, x11rb::NONE, x11rb::NONE)
        {
            cookie.ignore_error();
        }
        self.changed = false;
        let server = &self.server;
        let (data, size, origin) = match &self.target {
            Target::Monitor { area, .. } => {
                let format = Format::of(&server.conn, server.visual, server.depth)?;
                let data = self
                    .grabber
                    .grab(&server.conn, server.root, *area, format)?;
                let size = (area.width as u32, area.height as u32);
                (data, size, Some((area.x, area.y)))
            }
            Target::Window(shown) => {
                let Some(picture) = &shown.picture else {
                    return Ok(false);
                };
                let (width, height) = picture.size;
                let area = Rect::new(picture.border, picture.border, width as i32, height as i32);
                let data = self
                    .grabber
                    .grab(&server.conn, picture.pixmap, area, picture.format)?;
                blank(data, width as usize * 4, picture.size, &shown.hidden);
                let origin = self
                    .pointer
                    .as_ref()
                    .filter(|p| p.over)
                    .and_then(|_| server.origin(shown.window));
                (data, picture.size, origin)
            }
        };
        if let (Some(pointer), Some(origin)) = (&self.pointer, origin)
            && let Some(image) = &pointer.image
        {
            let at = (pointer.at.0 - origin.0, pointer.at.1 - origin.1);
            // A hot spot just outside does not draw the rest of the pointer inside.
            if (0..size.0 as i32).contains(&at.0) && (0..size.1 as i32).contains(&at.1) {
                image.draw(data, size.0 as usize * 4, size, at);
            }
        }
        take(FrameView {
            data,
            stride: size.0 as usize * 4,
            width: size.0,
            height: size.1,
            source: size,
        });
        let uncovered = matches!(&self.target, Target::Window(s) if s.hidden.is_empty());
        if uncovered && self.damage.as_ref().is_some_and(|d| d.detailed) {
            let Target::Window(shown) = &self.target else {
                return Ok(true);
            };
            self.watch(shown.window, false);
        }
        Ok(true)
    }

    fn closed(&self) -> bool {
        self.gone
    }

    fn due_in(&self) -> Option<Duration> {
        (self.pointer.is_some() || self.damage.is_none()).then_some(self.interval)
    }
}
