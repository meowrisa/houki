//! How long the user has been away from the keyboard and pointer.
//!
//! - X11: `XScreenSaver` `QueryInfo`, asked when polled.
//! - Wayland: `ext-idle-notify-v1`, or Mutter's idle monitor on GNOME. Both only say when
//!   an idle spell starts and ends, so nothing wakes while the user keeps working.
//!
//! XWayland is never asked: it sees only the input that reaches X programs, and would call
//! someone idle who is typing elsewhere. Whatever cannot tell answers `None`.

use crate::shell::idle::IdleProbe;
use futures_lite::StreamExt as _;
use std::{
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use wayland_client::{
    Connection as Wayland, Dispatch, QueueHandle,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols::ext::idle_notify::v1::client::{
    ext_idle_notification_v1::{self, ExtIdleNotificationV1},
    ext_idle_notifier_v1::ExtIdleNotifierV1,
};
use x11rb::{connection::Connection as _, protocol::screensaver, rust_connection::RustConnection};
use zbus::{MatchRule, MessageStream, message::Type};

/// How long without input counts as the start of an idle spell. Shorter than any
/// "Idle after" choice, long enough that ordinary pauses in typing report nothing.
const SPELL: Duration = Duration::from_secs(30);

static UNSUPPORTED: AtomicBool = AtomicBool::new(false);

/// Whether this desktop was found unable to say when the user is idle.
pub fn unsupported() -> bool {
    UNSUPPORTED.load(Ordering::Relaxed)
}

/// What the watching thread knows.
#[derive(Default)]
struct Watched {
    listening: bool,
    /// When the current idle spell's last input was.
    since: Option<Instant>,
}

#[derive(Clone, Default)]
struct Shared(Arc<Mutex<Watched>>);

impl Shared {
    fn set(&self, change: impl FnOnce(&mut Watched)) {
        change(&mut self.0.lock().unwrap_or_else(|lock| lock.into_inner()));
    }

    fn idled(&self) {
        self.set(|watched| watched.since = Instant::now().checked_sub(SPELL));
    }

    fn resumed(&self) {
        self.set(|watched| watched.since = None);
    }

    fn idle(&self) -> Option<Duration> {
        let watched = self.0.lock().unwrap_or_else(|lock| lock.into_inner());
        watched.listening.then(|| {
            watched
                .since
                .map_or(Duration::ZERO, |since| since.elapsed())
        })
    }
}

enum Source {
    X11(Box<RustConnection>, u32),
    Watched(Shared),
    None,
}

/// The probe for this session, set up on the first question.
#[derive(Default)]
pub struct SystemIdle {
    source: OnceLock<Source>,
}

impl IdleProbe for SystemIdle {
    fn idle_duration(&self) -> Option<Duration> {
        match self.source.get_or_init(source) {
            Source::X11(conn, root) => {
                let info = screensaver::query_info(conn.as_ref(), *root)
                    .ok()?
                    .reply()
                    .ok()?;
                Some(Duration::from_millis(info.ms_since_user_input.into()))
            }
            Source::Watched(shared) => shared.idle(),
            Source::None => None,
        }
    }
}

fn wayland_session() -> bool {
    let set = |name| std::env::var_os(name).is_some_and(|value| !value.is_empty());
    set("WAYLAND_DISPLAY") || std::env::var_os("XDG_SESSION_TYPE").is_some_and(|t| t == "wayland")
}

fn source() -> Source {
    if wayland_session() {
        let shared = Shared::default();
        let watching = shared.clone();
        let started = std::thread::Builder::new()
            .name("houki-idle".into())
            .spawn(move || watch(&watching));
        return match started {
            Ok(_) => Source::Watched(shared),
            Err(_) => Source::None,
        };
    }
    match x11() {
        Some((conn, root)) => Source::X11(Box::new(conn), root),
        None => {
            UNSUPPORTED.store(true, Ordering::Relaxed);
            Source::None
        }
    }
}

fn x11() -> Option<(RustConnection, u32)> {
    let (conn, screen) = x11rb::connect(None).ok()?;
    let root = conn.setup().roots.get(screen)?.root;
    screensaver::query_version(&conn, 1, 1).ok()?.reply().ok()?;
    Some((conn, root))
}

/// Watches until the connection is lost; if there was never one, says so.
fn watch(shared: &Shared) {
    let found = ext_idle_notify(shared) || zbus::block_on(mutter(shared)).unwrap_or(false);
    shared.set(|watched| watched.listening = false);
    if !found {
        UNSUPPORTED.store(true, Ordering::Relaxed);
    }
}

struct Listener(Shared);

impl Dispatch<WlRegistry, GlobalListContents> for Listener {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Wayland,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for Listener {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as wayland_client::Proxy>::Event,
        _: &(),
        _: &Wayland,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotifierV1, ()> for Listener {
    fn event(
        _: &mut Self,
        _: &ExtIdleNotifierV1,
        _: <ExtIdleNotifierV1 as wayland_client::Proxy>::Event,
        _: &(),
        _: &Wayland,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ExtIdleNotificationV1, ()> for Listener {
    fn event(
        listener: &mut Self,
        _: &ExtIdleNotificationV1,
        event: ext_idle_notification_v1::Event,
        _: &(),
        _: &Wayland,
        _: &QueueHandle<Self>,
    ) {
        match event {
            ext_idle_notification_v1::Event::Idled => listener.0.idled(),
            ext_idle_notification_v1::Event::Resumed => listener.0.resumed(),
            _ => {}
        }
    }
}

/// Returns false if the compositor has no `ext-idle-notify-v1`.
fn ext_idle_notify(shared: &Shared) -> bool {
    let Ok(conn) = Wayland::connect_to_env() else {
        return false;
    };
    let Ok((globals, mut queue)) = registry_queue_init::<Listener>(&conn) else {
        return false;
    };
    let handle = queue.handle();
    let Ok(notifier) = globals.bind::<ExtIdleNotifierV1, _, _>(&handle, 1..=2, ()) else {
        return false;
    };
    let Ok(seat) = globals.bind::<WlSeat, _, _>(&handle, 1..=1, ()) else {
        return false;
    };
    let timeout = SPELL.as_millis() as u32;
    // Version 2 can ignore what inhibits idling, such as a video playing.
    if wayland_client::Proxy::version(&notifier) >= 2 {
        notifier.get_input_idle_notification(timeout, &seat, &handle, ());
    } else {
        notifier.get_idle_notification(timeout, &seat, &handle, ());
    }
    shared.set(|watched| watched.listening = true);
    let mut listener = Listener(shared.clone());
    while queue.blocking_dispatch(&mut listener).is_ok() {}
    true
}

const MONITOR: &str = "org.gnome.Mutter.IdleMonitor";
const CORE: &str = "/org/gnome/Mutter/IdleMonitor/Core";

async fn add_watch<B>(conn: &zbus::Connection, method: &str, body: &B) -> zbus::Result<u32>
where
    B: serde::Serialize + zbus::zvariant::DynamicType,
{
    conn.call_method(Some(MONITOR), CORE, Some(MONITOR), method, body)
        .await?
        .body()
        .deserialize()
}

/// `Ok(false)` or an error before the first watch means there is no Mutter.
async fn mutter(shared: &Shared) -> zbus::Result<bool> {
    if !super::has_session_bus() {
        return Ok(false);
    }
    let conn = super::session_bus().await?;
    let rule = MatchRule::builder()
        .msg_type(Type::Signal)
        .interface(MONITOR)?
        .member("WatchFired")?
        .build();
    let mut fired = MessageStream::for_match_rule(rule, &conn, Some(8)).await?;
    let interval = SPELL.as_millis() as u64;
    let idle = add_watch(&conn, "AddIdleWatch", &(interval,)).await?;
    shared.set(|watched| watched.listening = true);
    let mut active = None;
    while let Some(Ok(signal)) = fired.next().await {
        let Ok(id) = signal.body().deserialize::<u32>() else {
            continue;
        };
        if id == idle {
            shared.idled();
            // Fires once, at the next input.
            match add_watch(&conn, "AddUserActiveWatch", &()).await {
                Ok(watch) => active = Some(watch),
                Err(_) => break,
            }
        } else if Some(id) == active {
            shared.resumed();
            active = None;
        }
    }
    Ok(true)
}

/// A Mutter watcher on its own, for the bus tests.
#[cfg(test)]
pub(super) fn watched_mutter() -> impl Fn() -> Option<Duration> {
    let shared = Shared::default();
    let watching = shared.clone();
    std::thread::spawn(move || zbus::block_on(mutter(&watching)));
    move || shared.idle()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spell_counts_from_its_last_input() {
        let shared = Shared::default();
        assert_eq!(shared.idle(), None, "nothing is listening");
        shared.set(|watched| watched.listening = true);
        assert_eq!(shared.idle(), Some(Duration::ZERO));
        shared.idled();
        assert!(shared.idle().is_some_and(|idle| idle >= SPELL));
        shared.resumed();
        assert_eq!(shared.idle(), Some(Duration::ZERO));
    }
}
