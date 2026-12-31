//! The D-Bus clients against stand-in services. They own well-known names, so they only
//! run on a bus and display made for them:
//!
//! ```text
//! AAACORD_ALLOW_REAL_CAPTURE=1 dbus-run-session -- cargo test -p aaacord --lib bus_tests -- --ignored
//! ```

use super::{idle, notify, tray};
use crate::shell::tray::TrayCommand;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use tokio::sync::mpsc::{UnboundedReceiver, unbounded_channel};
use zbus::{Connection, block_on, connection::Builder, zvariant::OwnedValue};

const WATCHER: &str = "org.kde.StatusNotifierWatcher";

fn allowed() {
    assert_eq!(
        std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref(),
        Ok("1"),
        "set AAACORD_ALLOW_REAL_CAPTURE=1 and use a private bus"
    );
}

fn next<T>(events: &mut UnboundedReceiver<T>, within: Duration) -> Option<T> {
    let end = Instant::now() + within;
    loop {
        if let Ok(event) = events.try_recv() {
            return Some(event);
        }
        if Instant::now() > end {
            return None;
        }
        std::thread::sleep(Duration::from_millis(10));
    }
}

const SOON: Duration = Duration::from_secs(10);

struct Watcher(Arc<Mutex<Vec<String>>>);

#[zbus::interface(name = "org.kde.StatusNotifierWatcher")]
impl Watcher {
    fn register_status_notifier_item(&self, service: String) {
        self.0.lock().expect("unpoisoned").push(service);
    }

    #[zbus(property)]
    fn is_status_notifier_host_registered(&self) -> bool {
        true
    }
}

fn watcher(items: &Arc<Mutex<Vec<String>>>) -> Connection {
    block_on(async {
        Builder::session()?
            .serve_at("/StatusNotifierWatcher", Watcher(items.clone()))?
            .name(WATCHER)?
            .build()
            .await
    })
    .expect("a private bus")
}

#[test]
#[ignore = "needs a private session bus"]
fn the_tray_follows_its_watcher() {
    allowed();
    let (events, mut received) = unbounded_channel();
    let backend = tray::backend(events).expect("a bus");
    assert_eq!(
        next(&mut received, SOON),
        Some(TrayCommand::Availability(false))
    );
    assert!(!backend.is_available());

    let items = Arc::new(Mutex::new(Vec::new()));
    let host = watcher(&items);
    assert_eq!(
        next(&mut received, SOON),
        Some(TrayCommand::Availability(true))
    );
    assert!(backend.is_available());
    let item = items.lock().expect("unpoisoned")[0].clone();

    let client = block_on(Connection::session()).expect("a bus");
    let call = |path: &str, interface: &str, method: &str, body: &(i32, i32)| {
        block_on(client.call_method(Some(item.as_str()), path, Some(interface), method, body))
    };
    call(
        "/StatusNotifierItem",
        "org.kde.StatusNotifierItem",
        "Activate",
        &(0, 0),
    )
    .expect("activate");
    assert_eq!(next(&mut received, SOON), Some(TrayCommand::ShowWindow));

    let layout = block_on(client.call_method(
        Some(item.as_str()),
        "/MenuBar",
        Some("com.canonical.dbusmenu"),
        "GetLayout",
        &(0, -1, Vec::<&str>::new()),
    ))
    .expect("a menu");
    assert_eq!(
        layout.body().signature().to_string_no_parens(),
        "u(ia{sv}av)"
    );
    let data = zbus::zvariant::Value::from(0);
    block_on(client.call_method(
        Some(item.as_str()),
        "/MenuBar",
        Some("com.canonical.dbusmenu"),
        "Event",
        &(2, "clicked", data, 0u32),
    ))
    .expect("an event");
    assert_eq!(
        next(&mut received, SOON),
        Some(TrayCommand::StopVoiceAndSharing)
    );

    // A panel restart: unavailable at once, but nothing is said if it is soon back.
    drop(host);
    std::thread::sleep(Duration::from_millis(500));
    assert!(!backend.is_available());
    let host = watcher(&items);
    assert_eq!(next(&mut received, Duration::from_secs(5)), None);
    assert!(backend.is_available());

    drop(host);
    assert_eq!(
        next(&mut received, SOON),
        Some(TrayCommand::Availability(false))
    );

    // Dropping the backend takes the icon's name off the bus.
    drop(backend);
    std::thread::sleep(Duration::from_millis(500));
    let dbus = block_on(zbus::fdo::DBusProxy::new(&client)).expect("the bus");
    let owned = block_on(dbus.name_has_owner(item.as_str().try_into().expect("a name")));
    assert_eq!(owned.ok(), Some(false));
}

type Sent = Arc<Mutex<Vec<(u32, String, String)>>>;

struct Daemon(Sent);

#[zbus::interface(name = "org.freedesktop.Notifications")]
impl Daemon {
    fn get_capabilities(&self) -> Vec<&str> {
        vec!["body", "body-markup", "actions"]
    }

    #[allow(clippy::too_many_arguments)]
    fn notify(
        &self,
        _app: &str,
        replaces: u32,
        _icon: &str,
        summary: String,
        body: String,
        actions: Vec<String>,
        hints: HashMap<String, OwnedValue>,
        _timeout: i32,
    ) -> u32 {
        assert_eq!(actions, ["default", "Open"]);
        assert!(hints.contains_key("image-data"));
        let mut sent = self.0.lock().expect("unpoisoned");
        let id = if replaces == 0 {
            sent.len() as u32 + 1
        } else {
            replaces
        };
        sent.push((replaces, summary, body));
        id
    }
}

#[test]
#[ignore = "needs a private session bus"]
fn notifications_escape_replace_and_answer_clicks() {
    allowed();
    let sent: Sent = Arc::default();
    let daemon = block_on(async {
        Builder::session()?
            .serve_at("/org/freedesktop/Notifications", Daemon(sent.clone()))?
            .name("org.freedesktop.Notifications")?
            .build()
            .await
    })
    .expect("a private bus");
    let (events, mut received) = unbounded_channel();
    let notifier = notify::Notifier::start(events).expect("a thread");
    let room: aaacord_types::Id = "7".into();
    notifier.show("One".into(), "<b> & co".into(), Some(room.clone()));
    notifier.show("Two".into(), "again".into(), Some(room.clone()));
    let end = Instant::now() + SOON;
    while sent.lock().expect("unpoisoned").len() < 2 {
        assert!(Instant::now() < end, "nothing arrived");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(
        *sent.lock().expect("unpoisoned"),
        [
            (0, "One".to_string(), "&lt;b&gt; &amp; co".to_string()),
            (1, "Two".to_string(), "again".to_string()),
        ]
    );
    // Someone else's notification is none of ours.
    for id in [99u32, 1] {
        block_on(daemon.emit_signal(
            None::<&str>,
            "/org/freedesktop/Notifications",
            "org.freedesktop.Notifications",
            "ActionInvoked",
            &(id, "default"),
        ))
        .expect("a signal");
    }
    assert_eq!(
        next(&mut received, SOON),
        Some(notify::Event::Open(Some(room)))
    );
    assert_eq!(next(&mut received, Duration::from_millis(200)), None);
}

struct Monitor;

#[zbus::interface(name = "org.gnome.Mutter.IdleMonitor")]
impl Monitor {
    fn add_idle_watch(&self, interval: u64) -> u32 {
        assert_eq!(interval, 30_000);
        1
    }

    fn add_user_active_watch(&self) -> u32 {
        2
    }
}

#[test]
#[ignore = "needs a private session bus"]
fn mutter_marks_the_start_and_end_of_an_idle_spell() {
    allowed();
    const PATH: &str = "/org/gnome/Mutter/IdleMonitor/Core";
    const NAME: &str = "org.gnome.Mutter.IdleMonitor";
    let monitor = block_on(async {
        Builder::session()?
            .serve_at(PATH, Monitor)?
            .name(NAME)?
            .build()
            .await
    })
    .expect("a private bus");
    let probe = idle::watched_mutter();
    let fire = |id: u32| {
        block_on(monitor.emit_signal(None::<&str>, PATH, NAME, "WatchFired", &(id,)))
            .expect("a signal");
        std::thread::sleep(Duration::from_millis(300));
    };
    let end = Instant::now() + SOON;
    while probe().is_none() {
        assert!(Instant::now() < end, "never listening");
        std::thread::sleep(Duration::from_millis(10));
    }
    assert_eq!(probe(), Some(Duration::ZERO));
    fire(1);
    assert!(probe().is_some_and(|idle| idle >= Duration::from_secs(30)));
    fire(2);
    assert_eq!(probe(), Some(Duration::ZERO));
}

/// Against the display server itself: X11's screen saver extension, or `ext-idle-notify-v1`
/// on a compositor with it. `AAACORD_TEST_INPUT` is a command that sends it some input.
#[test]
#[ignore = "needs a private display and half a minute of quiet"]
fn the_probe_follows_the_display_servers_input() {
    use crate::shell::idle::IdleProbe as _;
    allowed();
    let input = std::env::var("AAACORD_TEST_INPUT").expect("a command that sends input");
    let send = || {
        let sent = std::process::Command::new("sh")
            .args(["-c", &input])
            .status();
        assert!(sent.is_ok_and(|status| status.success()), "no input sent");
        std::thread::sleep(Duration::from_millis(500));
    };
    let probe = idle::SystemIdle::default();
    let end = Instant::now() + SOON;
    while probe.idle_duration().is_none() {
        assert!(Instant::now() < end, "no answer from this display");
        std::thread::sleep(Duration::from_millis(50));
    }
    send();
    let busy = probe.idle_duration().expect("an answer");
    assert!(busy < Duration::from_secs(5), "{busy:?}");
    std::thread::sleep(Duration::from_secs(34));
    let quiet = probe.idle_duration().expect("an answer");
    assert!(quiet >= Duration::from_secs(30), "{quiet:?}");
    send();
    let back = probe.idle_duration().expect("an answer");
    assert!(back < Duration::from_secs(5), "{back:?}");
    assert!(!idle::unsupported());
}
