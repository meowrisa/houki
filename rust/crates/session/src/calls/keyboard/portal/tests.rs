use super::*;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;
use zbus::object_server::SignalEmitter;
use zbus::{ObjectPath, OwnedObjectPath, OwnedVariant, Variant};

type Options = HashMap<String, OwnedVariant>;

#[derive(Default)]
struct Seen {
    session: Option<OwnedObjectPath>,
    triggers: Vec<String>,
    closed: usize,
    refuse: bool,
}

struct Portal(Arc<Mutex<Seen>>);

fn token(options: &Options, name: &str) -> String {
    String::try_from(options[name].try_clone().unwrap()).unwrap()
}

/// The object path the portal derives from a caller and its token.
fn path(kind: &str, header: &zbus::message::Header<'_>, token: &str) -> OwnedObjectPath {
    let sender = header.sender().unwrap().as_str()[1..].replace('.', "_");
    ObjectPath::try_from(format!(
        "/org/freedesktop/portal/desktop/{kind}/{sender}/{token}"
    ))
    .unwrap()
    .into()
}

async fn respond(
    connection: &zbus::Connection,
    request: &OwnedObjectPath,
    code: u32,
    results: HashMap<&str, Variant<'_>>,
) {
    connection
        .emit_signal(
            None::<&str>,
            request,
            "org.freedesktop.portal.Request",
            "Response",
            &(code, results),
        )
        .await
        .unwrap();
}

struct Session(Arc<Mutex<Seen>>);

#[zbus::interface(name = "org.freedesktop.portal.Session")]
impl Session {
    fn close(&self) {
        self.0.lock().unwrap().closed += 1;
    }
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }
}

#[zbus::interface(name = "org.freedesktop.portal.GlobalShortcuts")]
impl Portal {
    #[zbus(property, name = "version")]
    fn version(&self) -> u32 {
        1
    }

    async fn create_session(
        &self,
        options: Options,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> OwnedObjectPath {
        let request = path("request", &header, &token(&options, "handle_token"));
        let session = path("session", &header, &token(&options, "session_handle_token"));
        connection
            .object_server()
            .at(&session, Session(self.0.clone()))
            .await
            .unwrap();
        self.0.lock().unwrap().session = Some(session.clone());
        let results = HashMap::from([("session_handle", Variant::from(session.as_str()))]);
        respond(connection, &request, 0, results).await;
        request
    }

    async fn bind_shortcuts(
        &self,
        _session: OwnedObjectPath,
        shortcuts: Vec<(String, Options)>,
        _parent: String,
        options: Options,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> OwnedObjectPath {
        let request = path("request", &header, &token(&options, "handle_token"));
        let (id, details) = &shortcuts[0];
        let trigger = token(details, "preferred_trigger");
        let refuse = {
            let mut seen = self.0.lock().unwrap();
            seen.triggers.push(trigger.clone());
            seen.refuse
        };
        let bound: Vec<(String, HashMap<&str, Variant<'_>>)> = vec![(
            id.clone(),
            HashMap::from([
                ("description", Variant::from("Push to talk")),
                (
                    "trigger_description",
                    Variant::from(format!("desktop {trigger}")),
                ),
            ]),
        )];
        let results = HashMap::from([("shortcuts", Variant::from(bound))]);
        respond(connection, &request, u32::from(refuse), results).await;
        request
    }

    #[zbus(signal)]
    async fn activated(
        emitter: &SignalEmitter<'_>,
        session: ObjectPath<'_>,
        shortcut: &str,
        timestamp: u64,
        options: Options,
    ) -> zbus::Result<()>;

    #[zbus(signal)]
    async fn deactivated(
        emitter: &SignalEmitter<'_>,
        session: ObjectPath<'_>,
        shortcut: &str,
        timestamp: u64,
        options: Options,
    ) -> zbus::Result<()>;
}

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(30), "never {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn status() -> Background {
    background().borrow().clone()
}

async fn serve_portal(seen: Arc<Mutex<Seen>>) -> zbus::Connection {
    zbus::connection::Builder::session()
        .name("org.freedesktop.portal.Desktop")
        .serve_at("/org/freedesktop/portal/desktop", Portal(seen))
        .build()
        .await
        .unwrap()
}

/// The real client against a stand-in portal. Run inside `dbus-run-session` with
/// `AAACORD_ALLOW_REAL_CAPTURE=1`. One test, as the client is a process-wide thread.
#[test]
#[ignore = "needs a private session bus"]
fn real_portal_client() {
    assert_eq!(
        std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref(),
        Ok("1"),
        "only inside a private session bus"
    );
    async_io::block_on(async {
        // No portal yet.
        send(Command::Bind(Some(0x77)));
        until("unavailable", || {
            status() == Background::Unavailable(MISSING.into())
        });

        let seen = Arc::new(Mutex::new(Seen::default()));
        let portal = serve_portal(seen.clone()).await;
        send(Command::Bind(Some(0x77)));
        until("bound", || {
            status() == Background::Bound("desktop F8".into())
        });
        let interface = portal
            .object_server()
            .interface::<_, Portal>("/org/freedesktop/portal/desktop")
            .await
            .unwrap();
        let emitter = interface.signal_emitter();
        let session = seen.lock().unwrap().session.clone().unwrap();
        let press = || Portal::activated(emitter, session.as_ref(), SHORTCUT, 1, Options::new());
        let release =
            || Portal::deactivated(emitter, session.as_ref(), SHORTCUT, 2, Options::new());
        press().await.unwrap();
        until("held", held);
        release().await.unwrap();
        until("released", || !held());
        // Many taps in a burst must end released.
        for _ in 0..200 {
            press().await.unwrap();
            release().await.unwrap();
        }
        std::thread::sleep(Duration::from_millis(500));
        assert!(!held(), "a burst left the key held");

        // A new key closes the old session and drops what was held.
        press().await.unwrap();
        until("held", held);
        send(Command::Bind(Some(0xA3)));
        until("rebound", || {
            status() == Background::Bound("desktop Control_R".into())
        });
        assert!(!held());
        until("closed", || seen.lock().unwrap().closed == 1);

        send(Command::Bind(None));
        until("off", || status() == Background::Off);
        until("closed", || seen.lock().unwrap().closed == 2);

        seen.lock().unwrap().refuse = true;
        send(Command::Bind(Some(0x77)));
        until("refused", || {
            status() == Background::Unavailable(REFUSED.into())
        });
        seen.lock().unwrap().refuse = false;

        // The portal dies while the key is down: no release comes, so we let go ourselves.
        send(Command::Bind(Some(0x77)));
        until("bound", || {
            status() == Background::Bound("desktop F8".into())
        });
        let session = seen.lock().unwrap().session.clone().unwrap();
        Portal::activated(emitter, session.as_ref(), SHORTCUT, 3, Options::new())
            .await
            .unwrap();
        until("held", held);
        portal
            .release_name("org.freedesktop.portal.Desktop")
            .await
            .unwrap();
        until("let go", || {
            !held() && status() == Background::Unavailable(LOST.into())
        });
    });
}
