//! Capture on Wayland: the desktop portal's `ScreenCast` hands out a PipeWire stream of
//! whatever the user picked in its dialog, and GStreamer reads it.
//!
//! One portal session lives for as long as one choice does. Restarting a capture, for new
//! options or to go live after a preview, reuses it, so the user is asked once. It closes a
//! moment after its last capture, which takes the desktop's sharing indicator away. The
//! restore token is kept in memory only.

use crate::capture::rules;
use crate::capture::{FrameView, Frames, Monitor, Platform, Samples, Still, Window, WindowState};
use crate::fail;
use crate::gst::{self, Element, Pipeline, State};
use crate::signal::Signal;
use aaacord_types::media::{CaptureKind, CaptureOptions, CaptureSource, MediaError};
use async_io::Timer;
use futures_lite::{StreamExt as _, future};
use std::cell::RefCell;
use std::collections::HashMap;
use std::future::Future;
use std::os::fd::{AsRawFd, OwnedFd};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::time::{Duration, Instant};
use zbus::proxy::CacheProperties;
use zbus::zvariant::{OwnedObjectPath, OwnedValue, Value};
use zbus::{Connection, Proxy};

const DESTINATION: &str = "org.freedesktop.portal.Desktop";
const PATH: &str = "/org/freedesktop/portal/desktop";
const SCREEN_CAST: &str = "org.freedesktop.portal.ScreenCast";

const NO_PORTAL: &str = "Screen sharing needs xdg-desktop-portal with screen cast support.";
const NO_PLUGIN: &str = "Install the GStreamer PipeWire plugin (gst-plugin-pipewire) to share.";
const CANCELLED: &str = "Nothing was chosen to share.";
const REFUSED: &str = "Your desktop couldn't share the screen.";
const STOPPED: &str = "Screen sharing was stopped.";
const UNREADABLE: &str = "Couldn't read the shared screen.";

/// `AvailableSourceTypes` and `AvailableCursorModes` bits.
const MONITOR: u32 = 1;
const WINDOW: u32 = 2;
const HIDDEN: u32 = 1;
const EMBEDDED: u32 = 2;

/// The longest a single bus call may take.
const CALL: Duration = Duration::from_secs(10);
/// The longest the portal may take to answer what needs no user.
const SETUP: Duration = Duration::from_secs(30);
/// The longest listing waits for the portal, which may still be starting.
const PROBE: Duration = Duration::from_secs(6);
/// How long a session outlives its last capture, for the next one to take it over.
const LINGER: Duration = Duration::from_millis(1500);
/// The longest a stream may stay without its first picture.
const FIRST_PICTURE: Duration = Duration::from_secs(15);

/// The stream is read from system memory, so hardware buffers are never negotiated.
const PIPELINE: &str = "pipewiresrc name=src ! video/x-raw \
     ! videoconvert ! video/x-raw,format=BGRx \
     ! appsink name=out sync=false max-buffers=1 drop=true";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What this desktop's portal can do.
#[derive(Clone, Copy, Default)]
struct Offer {
    types: u32,
    cursors: u32,
    version: u32,
}

struct Desktop {
    conn: Connection,
    screen_cast: Proxy<'static>,
    offer: Offer,
    /// The request the user or the portal has yet to answer.
    pending: RefCell<Option<String>>,
}

async fn proxy(conn: &Connection, path: String, interface: &str) -> zbus::Result<Proxy<'static>> {
    zbus::proxy::Builder::new(conn)
        .destination(DESTINATION)?
        .path(path)?
        .interface(interface.to_owned())?
        .cache_properties(CacheProperties::No)
        .build()
        .await
}

fn refused(error: zbus::Error) -> MediaError {
    let missing = matches!(&error, zbus::Error::MethodError(name, ..) if matches!(
        name.as_str(),
        "org.freedesktop.DBus.Error.ServiceUnknown"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.InvalidArgs"
    ));
    fail(if missing { NO_PORTAL } else { REFUSED })
}

async fn within<T>(
    limit: Duration,
    work: impl Future<Output = Result<T, MediaError>>,
) -> Result<T, MediaError> {
    future::or(work, async {
        Timer::after(limit).await;
        Err(fail(REFUSED))
    })
    .await
}

impl Desktop {
    async fn open(bus: Option<&str>) -> Result<Self, MediaError> {
        let no_portal = |_| fail(NO_PORTAL);
        let builder = match bus {
            Some(address) => zbus::connection::Builder::address(address),
            None => zbus::connection::Builder::session(),
        };
        let conn = builder
            .map_err(no_portal)?
            .method_timeout(CALL)
            .build()
            .await
            .map_err(no_portal)?;
        let screen_cast = proxy(&conn, PATH.to_owned(), SCREEN_CAST)
            .await
            .map_err(no_portal)?;
        let types = screen_cast
            .get_property("AvailableSourceTypes")
            .await
            .map_err(|_| fail(NO_PORTAL))?;
        // Both arrived in later versions of the interface.
        let cursors = screen_cast.get_property("AvailableCursorModes").await;
        let version = screen_cast.get_property("version").await;
        Ok(Self {
            conn,
            screen_cast,
            offer: Offer {
                types,
                cursors: cursors.unwrap_or(0),
                version: version.unwrap_or(1),
            },
            pending: RefCell::new(None),
        })
    }

    /// A name no other request of this process has had.
    fn token() -> String {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        format!(
            "houki_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        )
    }

    /// Makes a request and waits for the portal's `Response` to it.
    async fn answer(
        &self,
        token: &str,
        call: impl Future<Output = zbus::Result<zbus::Message>>,
    ) -> Result<HashMap<String, OwnedValue>, MediaError> {
        let name = self.conn.unique_name().ok_or_else(|| fail(NO_PORTAL))?;
        let sender = name.trim_start_matches(':').replace('.', "_");
        let path = format!("{PATH}/request/{sender}/{token}");
        // Listened for before it is asked, so a quick answer is not missed.
        let request = proxy(&self.conn, path.clone(), "org.freedesktop.portal.Request")
            .await
            .map_err(refused)?;
        let mut responses = request.receive_signal("Response").await.map_err(refused)?;
        *self.pending.borrow_mut() = Some(path);
        call.await.map_err(refused)?;
        let message = responses.next().await.ok_or_else(|| fail(REFUSED))?;
        self.pending.borrow_mut().take();
        let (code, results): (u32, HashMap<String, OwnedValue>) =
            message.body().deserialize().map_err(|_| fail(REFUSED))?;
        match code {
            0 => Ok(results),
            1 => Err(fail(CANCELLED)),
            _ => Err(fail(REFUSED)),
        }
    }

    async fn create_session(&self) -> Result<OwnedObjectPath, MediaError> {
        let (token, session) = (Self::token(), Self::token());
        let options = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("session_handle_token", Value::from(session.as_str())),
        ]);
        let body = (options,);
        let call = self.screen_cast.call_method("CreateSession", &body);
        let results = within(SETUP, self.answer(&token, call)).await?;
        let handle = match results.get("session_handle").map(|v| &**v) {
            Some(Value::Str(path)) => OwnedObjectPath::try_from(path.as_str()).ok(),
            Some(Value::ObjectPath(path)) => Some(path.clone().into()),
            _ => None,
        };
        handle.ok_or_else(|| fail(REFUSED))
    }

    /// Asks the user. Returns the PipeWire node and a token that restores this choice.
    async fn choose(
        &self,
        session: &OwnedObjectPath,
        cursor: bool,
        restore: Option<String>,
    ) -> Result<(u32, Option<String>), MediaError> {
        let token = Self::token();
        let mut options = HashMap::from([
            ("handle_token", Value::from(token.as_str())),
            ("types", Value::from(self.offer.types & (MONITOR | WINDOW))),
            ("multiple", Value::from(false)),
        ]);
        if self.offer.cursors != 0 {
            let wanted = if cursor { EMBEDDED } else { HIDDEN };
            let other = if cursor { HIDDEN } else { EMBEDDED };
            let mode = if self.offer.cursors & wanted != 0 {
                wanted
            } else {
                other
            };
            options.insert("cursor_mode", Value::from(mode));
        }
        if self.offer.version >= 4 {
            // Restorable while this program runs; nothing for it to keep.
            options.insert("persist_mode", Value::from(1u32));
            if let Some(restore) = &restore {
                options.insert("restore_token", Value::from(restore.as_str()));
            }
        }
        let body = (session, options);
        let call = self.screen_cast.call_method("SelectSources", &body);
        within(SETUP, self.answer(&token, call)).await?;

        let token = Self::token();
        let options = HashMap::from([("handle_token", Value::from(token.as_str()))]);
        let body = (session, "", options);
        let call = self.screen_cast.call_method("Start", &body);
        // No limit: a person is choosing.
        let results = self.answer(&token, call).await?;
        let restore = match results.get("restore_token").map(|v| &**v) {
            Some(Value::Str(token)) => Some(token.as_str().to_owned()),
            _ => None,
        };
        let node = results.get("streams").and_then(|v| {
            let Value::Array(streams) = &**v else {
                return None;
            };
            let Some(Value::Structure(first)) = streams.iter().next() else {
                return None;
            };
            match first.fields().first() {
                Some(&Value::U32(node)) => Some(node),
                _ => None,
            }
        });
        Ok((node.ok_or_else(|| fail(REFUSED))?, restore))
    }

    /// A new connection to the PipeWire server, restricted to the session's streams.
    async fn remote(&self, session: &OwnedObjectPath) -> Result<OwnedFd, MediaError> {
        let options: HashMap<&str, Value<'_>> = HashMap::new();
        let reply = self
            .screen_cast
            .call_method("OpenPipeWireRemote", &(session, options))
            .await
            .map_err(refused)?;
        let fd: zbus::zvariant::OwnedFd = reply.body().deserialize().map_err(|_| fail(REFUSED))?;
        Ok(fd.into())
    }

    /// Takes down an unanswered dialog and the session. Failures leave nothing to do:
    /// dropping the connection ends both too.
    async fn close(&self, session: &OwnedObjectPath) {
        let pending = self.pending.borrow_mut().take();
        if let Some(path) = pending
            && let Ok(request) = proxy(&self.conn, path, "org.freedesktop.portal.Request").await
        {
            let _ = request.call_method("Close", &()).await;
        }
        let interface = "org.freedesktop.portal.Session";
        if let Ok(session) = proxy(&self.conn, session.to_string(), interface).await {
            let _ = session.call_method("Close", &()).await;
        }
    }
}

struct Remote {
    fd: OwnedFd,
    node: u32,
}

/// A stream to read, or why there is none any more.
type Answer = Result<Remote, MediaError>;

struct Holder {
    id: u32,
    answers: mpsc::Sender<Answer>,
    wake: Arc<Signal>,
}

enum Command {
    Acquire(Holder),
    Release(u32),
    Close,
}

#[derive(Default)]
struct Use {
    captures: u32,
    over: bool,
}

/// The handle to a session's thread.
struct Session {
    commands: async_channel::Sender<Command>,
    used: Arc<Mutex<Use>>,
    cursor: bool,
}

/// One capture's hold on a session.
struct Lease {
    id: u32,
    commands: async_channel::Sender<Command>,
    used: Arc<Mutex<Use>>,
}

impl Drop for Lease {
    fn drop(&mut self) {
        let mut used = lock(&self.used);
        used.captures -= 1;
        let _ = self.commands.try_send(Command::Release(self.id));
    }
}

fn hold(
    commands: &async_channel::Sender<Command>,
    used: &Arc<Mutex<Use>>,
    wake: Arc<Signal>,
) -> Option<(Lease, mpsc::Receiver<Answer>)> {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let mut state = lock(used);
    if state.over {
        return None;
    }
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let (answers, received) = mpsc::channel();
    commands
        .try_send(Command::Acquire(Holder { id, answers, wake }))
        .ok()?;
    state.captures += 1;
    let lease = Lease {
        id,
        commands: commands.clone(),
        used: used.clone(),
    };
    Some((lease, received))
}

/// What one choice was restored from, if the portal offers that.
type Restore = Arc<Mutex<Option<String>>>;

enum Next {
    Command(Option<Command>),
    Chosen(Result<(u32, Option<String>), MediaError>),
    Closed,
    Idle,
}

/// Runs one session from the question to its end.
async fn drive(
    bus: Option<String>,
    cursor: bool,
    restore: Restore,
    commands: &async_channel::Receiver<Command>,
    used: &Mutex<Use>,
    holders: &mut Vec<Holder>,
) -> Result<(), MediaError> {
    // Before the dialog, not after the user has chosen. Loads GStreamer.
    if !gst::has_element("pipewiresrc") {
        return Err(fail(if gst::has_element("appsink") {
            NO_PLUGIN
        } else {
            gst::MISSING
        }));
    }
    let desktop = Desktop::open(bus.as_deref()).await?;
    let path = desktop.create_session().await?;
    let session = proxy(
        &desktop.conn,
        path.to_string(),
        "org.freedesktop.portal.Session",
    )
    .await
    .map_err(refused)?;
    let mut closed = session.receive_signal("Closed").await.map_err(refused)?;
    let token = lock(&restore).take();
    let mut choosing = Some(Box::pin(desktop.choose(&path, cursor, token)));
    let mut node = None;
    let mut idle: Option<Instant> = None;
    let outcome = loop {
        let command = async { Next::Command(commands.recv().await.ok()) };
        let chosen = async {
            match choosing.as_mut() {
                Some(choosing) => Next::Chosen(choosing.await),
                None => future::pending().await,
            }
        };
        let gone = async {
            closed.next().await;
            Next::Closed
        };
        let expired = async {
            match idle {
                Some(at) => Timer::at(at).await,
                None => future::pending().await,
            };
            Next::Idle
        };
        match future::or(command, future::or(chosen, future::or(gone, expired))).await {
            Next::Command(Some(Command::Acquire(holder))) => {
                idle = None;
                if let Some(node) = node {
                    deliver(&desktop, &path, node, &holder).await;
                }
                holders.push(holder);
            }
            Next::Command(Some(Command::Release(id))) => {
                holders.retain(|h| h.id != id);
                if lock(used).captures == 0 {
                    idle = Some(Instant::now() + LINGER);
                }
            }
            Next::Command(Some(Command::Close) | None) => break Ok(()),
            Next::Chosen(Ok((chosen, token))) => {
                choosing = None;
                node = Some(chosen);
                *lock(&restore) = token;
                for holder in holders.iter() {
                    deliver(&desktop, &path, chosen, holder).await;
                }
            }
            Next::Chosen(Err(error)) => {
                choosing = None;
                break Err(error);
            }
            Next::Closed => {
                // The user ended it at the desktop: it is not to be restored.
                lock(&restore).take();
                break Err(fail(STOPPED));
            }
            Next::Idle => {
                let mut used = lock(used);
                if used.captures == 0 {
                    used.over = true;
                    break Ok(());
                }
                idle = None;
            }
        }
    };
    drop(choosing);
    desktop.close(&path).await;
    outcome
}

async fn deliver(desktop: &Desktop, session: &OwnedObjectPath, node: u32, holder: &Holder) {
    let answer = desktop.remote(session).await.map(|fd| Remote { fd, node });
    let _ = holder.answers.send(answer);
    holder.wake.set();
}

impl Session {
    fn start(
        bus: Option<String>,
        cursor: bool,
        restore: Restore,
        wake: Arc<Signal>,
    ) -> Result<(Self, Lease, mpsc::Receiver<Answer>), MediaError> {
        let (commands, received) = async_channel::unbounded();
        let used: Arc<Mutex<Use>> = Arc::default();
        // Held before the thread runs, so that it cannot end first.
        let (lease, answers) = hold(&commands, &used, wake).ok_or_else(|| fail(REFUSED))?;
        let state = used.clone();
        std::thread::Builder::new()
            .name("aaacord portal".into())
            .spawn(move || {
                let mut holders = Vec::new();
                let outcome = async_io::block_on(drive(
                    bus,
                    cursor,
                    restore,
                    &received,
                    &state,
                    &mut holders,
                ));
                // Under the lock, so no capture joins after the last has been told.
                lock(&state).over = true;
                while let Ok(command) = received.try_recv() {
                    if let Command::Acquire(holder) = command {
                        holders.push(holder);
                    }
                }
                let error = outcome.err().unwrap_or_else(|| fail(STOPPED));
                for holder in holders {
                    let _ = holder.answers.send(Err(error.clone()));
                    holder.wake.set();
                }
            })
            .map_err(|_| fail(REFUSED))?;
        let session = Self {
            commands,
            used,
            cursor,
        };
        Ok((session, lease, answers))
    }

    fn close(self) {
        let _ = self.commands.try_send(Command::Close);
    }
}

#[derive(Default)]
struct Choice {
    /// The number of the newest choice a capture has been started for.
    taken: isize,
    /// Whether the desktop offers screens, windows, or both.
    types: u32,
    session: Option<Session>,
    restore: Restore,
}

pub(crate) struct Portal {
    /// The bus to use; the session bus when unset.
    bus: Option<String>,
    choice: Mutex<Choice>,
}

impl Portal {
    pub fn new(bus: Option<String>) -> Self {
        Self {
            bus,
            choice: Mutex::default(),
        }
    }

    /// The one source there is: the desktop's own dialog. PipeWire is not contacted.
    pub fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        let bus = self.bus.clone();
        let (answer, answered) = mpsc::sync_channel(1);
        // On a thread of its own, so that a stuck bus cannot hold the caller.
        std::thread::Builder::new()
            .name("aaacord portal".into())
            .spawn(move || {
                let offer = async_io::block_on(within(PROBE, async {
                    Desktop::open(bus.as_deref()).await.map(|d| d.offer)
                }));
                let _ = answer.send(offer);
            })
            .map_err(|_| fail(REFUSED))?;
        let offer = answered
            .recv_timeout(PROBE + Duration::from_secs(1))
            .unwrap_or_else(|_| Err(fail(NO_PORTAL)))?;
        let (kind, title, detail) = match (offer.types & MONITOR, offer.types & WINDOW) {
            (0, 0) => return Err(fail(NO_PORTAL)),
            (0, _) => (CaptureKind::Window, "Choose a window…", "Window"),
            (_, 0) => (CaptureKind::Monitor, "Choose a screen…", "Screen"),
            _ => (
                CaptureKind::Monitor,
                "Choose a screen or window…",
                "Screen or window",
            ),
        };
        let mut choice = lock(&self.choice);
        choice.types = offer.types;
        Ok(vec![CaptureSource {
            kind,
            // A new number once the last one was used, so choosing again asks again.
            handle: choice.taken + 1,
            process: CaptureSource::CHOOSER,
            title: title.into(),
            detail: detail.into(),
        }])
    }
}

impl Platform for Portal {
    fn own_process(&self) -> u32 {
        std::process::id()
    }
    fn monitors(&self) -> Result<Vec<Monitor>, MediaError> {
        Ok(Vec::new())
    }
    fn windows(&self) -> Result<Vec<Window>, MediaError> {
        Ok(Vec::new())
    }
    fn app_name(&self, _: u32) -> String {
        String::new()
    }
    fn window(&self, _: isize) -> Option<WindowState> {
        None
    }
    fn monitor(&self, _: isize) -> Option<Monitor> {
        None
    }
    fn chosen(&self, source: &CaptureSource) -> bool {
        let taken = lock(&self.choice).taken;
        // The newest choice, or the one on offer. An older one has been replaced.
        source.handle >= taken.max(1) && source.handle <= taken + 1
    }
    /// There is nothing to show before the user has chosen.
    fn still(&self, _: &CaptureSource) -> Option<Still> {
        None
    }

    fn video(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Box<dyn Frames>, MediaError> {
        let mut choice = lock(&self.choice);
        if source.handle > choice.taken {
            choice.taken = source.handle;
            choice.restore = Restore::default();
            if let Some(old) = choice.session.take() {
                old.close();
            }
        }
        // The cursor mode is fixed when the session is made.
        let reused = choice
            .session
            .as_ref()
            .filter(|s| s.cursor == options.cursor)
            .and_then(|s| hold(&s.commands, &s.used, wake.clone()));
        let (lease, answers) = match reused {
            Some(held) => held,
            None => {
                if let Some(old) = choice.session.take() {
                    old.close();
                }
                let (session, lease, answers) = Session::start(
                    self.bus.clone(),
                    options.cursor,
                    choice.restore.clone(),
                    wake.clone(),
                )?;
                choice.session = Some(session);
                (lease, answers)
            }
        };
        Ok(Box::new(Stream {
            playing: None,
            answers,
            _lease: lease,
            wake,
            delivered: false,
        }))
    }

    fn sound(&self, wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError> {
        super::linux_sound::open(wake)
    }
}

/// The pipeline reading one PipeWire stream.
struct Playing {
    sink: Element,
    pipeline: Pipeline,
    /// The source uses a copy; kept so the number is not reused while it does.
    _fd: OwnedFd,
    since: Instant,
}

impl Playing {
    fn open(remote: Remote, wake: Arc<Signal>) -> Result<Self, MediaError> {
        let pipeline = Pipeline::parse(PIPELINE)?;
        let source = pipeline.element("src")?;
        source.set("fd", &remote.fd.as_raw_fd().to_string())?;
        source.set("path", &remote.node.to_string())?;
        // Set apart, as versions without one of these would refuse the whole pipeline.
        source.set("always-copy", "true")?;
        // A stream that disappears ends here too, not only through the session.
        source.set("on-disconnect", "eos")?;
        let sink = pipeline.element("out")?;
        sink.on_sample(move || wake.set());
        if !pipeline.set_state(State::Playing) {
            return Err(fail(UNREADABLE));
        }
        Ok(Self {
            sink,
            pipeline,
            _fd: remote.fd,
            since: Instant::now(),
        })
    }
}

struct Stream {
    // Declared first: the pipeline stops before the session is let go.
    playing: Option<Playing>,
    answers: mpsc::Receiver<Answer>,
    _lease: Lease,
    wake: Arc<Signal>,
    delivered: bool,
}

/// The visible rows of a buffer: where they start, their spacing and their size.
fn layout(
    length: usize,
    size: (u32, u32),
    rows: Option<(usize, usize)>,
    crop: Option<[u32; 4]>,
) -> Option<(usize, usize, (u32, u32))> {
    let (mut start, stride) = rows.unwrap_or((0, size.0 as usize * 4));
    let mut shown = size;
    if let Some([x, y, width, height]) = crop
        && width > 0
        && height > 0
        && x.checked_add(width)? <= size.0
        && y.checked_add(height)? <= size.1
    {
        start = start.checked_add(y as usize * stride + x as usize * 4)?;
        shown = (width, height);
    }
    if !rules::surface_ok(shown.0, shown.1) || stride < shown.0 as usize * 4 {
        return None;
    }
    let end = stride
        .checked_mul(shown.1 as usize - 1)?
        .checked_add(start)?
        .checked_add(shown.0 as usize * 4)?;
    (end <= length).then_some((start, stride, shown))
}

impl Frames for Stream {
    fn newest(&mut self, take: &mut dyn FnMut(FrameView<'_>)) -> Result<bool, MediaError> {
        loop {
            match self.answers.try_recv() {
                Ok(answer) => self.playing = Some(Playing::open(answer?, self.wake.clone())?),
                Err(mpsc::TryRecvError::Empty) => break,
                Err(mpsc::TryRecvError::Disconnected) => return Err(fail(STOPPED)),
            }
        }
        let Some(playing) = &self.playing else {
            return Ok(false);
        };
        // A still screen sends nothing, which is not an end.
        if let Some(sample) = playing.sink.pull(Duration::ZERO) {
            let side = |name| u32::try_from(sample.int(name)?).ok();
            let size = side("width").zip(side("height"));
            let (rows, crop) = (sample.rows(), sample.crop());
            let taken = size.and_then(|size| {
                sample.read(|data| {
                    let (start, stride, (width, height)) = layout(data.len(), size, rows, crop)?;
                    take(FrameView {
                        data: &data[start..],
                        stride,
                        width,
                        height,
                        source: (width, height),
                    });
                    Some(())
                })?
            });
            taken.ok_or_else(|| fail(rules::BAD_SIZE))?;
            self.delivered = true;
            return Ok(true);
        }
        if playing.pipeline.failed() || playing.sink.ended() {
            return Err(fail(if self.delivered { STOPPED } else { UNREADABLE }));
        }
        if !self.delivered && playing.since.elapsed() > FIRST_PICTURE {
            return Err(fail(UNREADABLE));
        }
        Ok(false)
    }

    fn closed(&self) -> bool {
        false
    }

    fn pending(&self) -> bool {
        !self.delivered
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The reading half of a stream, fed by this test instead of PipeWire.
    #[test]
    fn every_picture_is_read_at_its_own_size() {
        let pipeline = Pipeline::parse(
            "appsrc name=in format=time caps=video/x-raw,format=BGRx,width=4,height=2,framerate=0/1 \
             ! videoconvert ! video/x-raw,format=BGRx \
             ! appsink name=out sync=false max-buffers=1 drop=true",
        )
        .unwrap();
        let source = pipeline.element("in").unwrap();
        let sink = pipeline.element("out").unwrap();
        let wake = Arc::new(Signal::new().unwrap());
        let woken = wake.clone();
        sink.on_sample(move || woken.set());
        assert!(pipeline.set_state(State::Playing));
        let (commands, _received) = async_channel::unbounded();
        let used = Arc::new(Mutex::new(Use::default()));
        let (lease, _) = hold(&commands, &used, wake.clone()).unwrap();
        let (_answers, answers) = mpsc::channel();
        let mut stream = Stream {
            playing: Some(Playing {
                sink,
                pipeline,
                _fd: std::fs::File::open("/dev/null").unwrap().into(),
                since: Instant::now(),
            }),
            answers,
            _lease: lease,
            wake: wake.clone(),
            delivered: false,
        };
        assert!(stream.pending());
        for (width, height) in [(4, 2), (6, 4), (3, 3)] {
            source
                .set(
                    "caps",
                    &format!("video/x-raw,format=BGRx,width={width},height={height},framerate=0/1"),
                )
                .unwrap();
            assert!(source.push(&vec![7; (width * height * 4) as usize], None, None));
            let limit = Instant::now() + Duration::from_secs(20);
            let mut got = None;
            while got.is_none() && Instant::now() < limit {
                wake.wait(Some(Duration::from_millis(100)));
                stream
                    .newest(&mut |view| {
                        assert!(view.data[..view.width as usize * 4].iter().all(|&b| b == 7));
                        got = Some((view.width, view.height, view.stride));
                    })
                    .unwrap();
            }
            assert_eq!(got, Some((width, height, width as usize * 4)));
        }
        assert!(!stream.pending());
    }

    #[test]
    fn a_buffer_is_read_by_its_stride_and_crop_and_never_past_its_end() {
        assert_eq!(layout(32, (4, 2), None, None), Some((0, 16, (4, 2))));
        // Padded rows, the last one short.
        assert_eq!(
            layout(80, (4, 2), Some((8, 64)), None),
            None,
            "8 + 64 + 16 > 80"
        );
        assert_eq!(
            layout(88, (4, 2), Some((8, 64)), None),
            Some((8, 64, (4, 2)))
        );
        assert_eq!(
            layout(64, (4, 4), None, Some([1, 2, 2, 2])),
            Some((36, 16, (2, 2)))
        );
        // A crop outside the picture is ignored.
        assert_eq!(
            layout(64, (4, 4), None, Some([3, 0, 2, 2])),
            Some((0, 16, (4, 4)))
        );
        assert_eq!(layout(31, (4, 2), None, None), None);
        assert_eq!(layout(64, (4, 2), Some((0, 8)), None), None);
        assert_eq!(layout(64, (0, 2), None, None), None);
    }
}
