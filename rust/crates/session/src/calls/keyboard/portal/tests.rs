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
    /// What the desktop remembers, whichever session asked.
    bindings: Vec<(String, String)>,
    /// The ids each session bound. A desktop activates no others.
    bound: HashMap<OwnedObjectPath, Vec<String>>,
    /// The app id each connection registered.
    registered: HashMap<String, String>,
    /// The app id of whoever made each session.
    creators: Vec<Option<String>>,
    binds: usize,
    lists: usize,
    closed: usize,
    refuse: bool,
    /// Refuses any request that holds a voice shortcut, as when GNOME's dialog is declined.
    refuse_voice: bool,
    /// Leaves push to talk alone unanswered, as an open dialog does.
    hang: bool,
    /// Fails to make sessions.
    broken: bool,
}

type Shortcuts = Vec<(String, HashMap<&'static str, Variant<'static>>)>;

fn shortcuts(bindings: &[(String, String)]) -> Shortcuts {
    bindings
        .iter()
        .map(|(id, trigger)| {
            (
                id.clone(),
                HashMap::from([
                    ("description", Variant::from(id.clone())),
                    (
                        "trigger_description",
                        Variant::from(format!("desktop {trigger}")),
                    ),
                ]),
            )
        })
        .collect()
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

struct Registry(Arc<Mutex<Seen>>);

#[zbus::interface(name = "org.freedesktop.host.portal.Registry")]
impl Registry {
    fn register(
        &self,
        app_id: String,
        options: Options,
        #[zbus(header)] header: zbus::message::Header<'_>,
    ) {
        assert!(options.is_empty());
        let sender = header.sender().unwrap().to_string();
        let before = self.0.lock().unwrap().registered.insert(sender, app_id);
        assert_eq!(before, None, "registered twice");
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
        let broken = {
            let mut seen = self.0.lock().unwrap();
            seen.session = Some(session.clone());
            let sender = header.sender().unwrap().as_str();
            let creator = seen.registered.get(sender).cloned();
            seen.creators.push(creator);
            seen.broken
        };
        let results = HashMap::from([("session_handle", Variant::from(session.as_str()))]);
        respond(connection, &request, if broken { 2 } else { 0 }, results).await;
        request
    }

    async fn list_shortcuts(
        &self,
        _session: OwnedObjectPath,
        options: Options,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> OwnedObjectPath {
        let request = path("request", &header, &token(&options, "handle_token"));
        let bound = {
            let mut seen = self.0.lock().unwrap();
            seen.lists += 1;
            shortcuts(&seen.bindings)
        };
        let results = HashMap::from([("shortcuts", Variant::from(bound))]);
        respond(connection, &request, 0, results).await;
        request
    }

    #[zbus(signal)]
    async fn shortcuts_changed(
        emitter: &SignalEmitter<'_>,
        session: ObjectPath<'_>,
        shortcuts: Shortcuts,
    ) -> zbus::Result<()>;

    async fn bind_shortcuts(
        &self,
        session: OwnedObjectPath,
        shortcuts: Vec<(String, Options)>,
        _parent: String,
        options: Options,
        #[zbus(header)] header: zbus::message::Header<'_>,
        #[zbus(connection)] connection: &zbus::Connection,
    ) -> OwnedObjectPath {
        let request = path("request", &header, &token(&options, "handle_token"));
        let (bound, refuse, hang) = {
            let mut seen = self.0.lock().unwrap();
            seen.binds += 1;
            let bindings: Vec<_> = shortcuts
                .iter()
                .map(|(id, details)| {
                    let trigger = if details.contains_key("preferred_trigger") {
                        token(details, "preferred_trigger")
                    } else {
                        "assigned".into()
                    };
                    (id.clone(), trigger)
                })
                .collect();
            let bound = self::shortcuts(&bindings);
            let voice = bindings.iter().any(|(id, _)| id != SHORTCUT_PTT);
            let refuse = seen.refuse || (seen.refuse_voice && voice);
            let hang = seen.hang && !voice;
            if !refuse && !hang {
                let ids = bindings.iter().map(|(id, _)| id.clone()).collect();
                seen.bound.insert(session, ids);
                seen.bindings = bindings;
            }
            (bound, refuse, hang)
        };
        if !hang {
            let results = HashMap::from([("shortcuts", Variant::from(bound))]);
            respond(connection, &request, u32::from(refuse), results).await;
        }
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

/// Presses `id` as a desktop would: only if the newest session bound it.
async fn activate(emitter: &SignalEmitter<'_>, seen: &Mutex<Seen>, id: &str) -> bool {
    let session = {
        let seen = seen.lock().unwrap();
        let session = seen.session.clone().unwrap();
        let ids = seen.bound.get(&session);
        ids.is_some_and(|ids| ids.iter().any(|bound| bound == id))
            .then_some(session)
    };
    let Some(session) = session else {
        return false;
    };
    Portal::activated(emitter, session.as_ref(), id, 1, Options::new())
        .await
        .unwrap();
    true
}

fn until(what: &str, mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(
            start.elapsed() < Duration::from_secs(30),
            "never {what}: {:?}, {:?}",
            status(),
            voice_status()
        );
        std::thread::sleep(Duration::from_millis(5));
    }
}

fn status() -> Background {
    background().borrow().clone()
}

fn voice_status() -> VoiceBackground {
    voice_background().borrow().clone()
}

/// A portal daemon without a shortcuts backend.
async fn serve_portal(seen: Arc<Mutex<Seen>>) -> zbus::Connection {
    zbus::connection::Builder::session()
        .name(PORTAL)
        .serve_at(PORTAL_PATH, Registry(seen))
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
        use aaacord_state::shortcuts::Key;
        let wanted = Wanted {
            ptt: Some(0x77),
            voice: VoiceShortcuts {
                mute: Some(Chord::new(Key::M, Mods::CONTROL | Mods::SHIFT)),
                deafen: Some(Chord::new(Key::D, Mods::CONTROL | Mods::SHIFT)),
            },
        };
        let missing = Background::Unavailable(MISSING.into());
        let mut actions = subscribe_voice_actions();
        // No portal yet. Push to talk says so too, though only the voice keys are wanted.
        send(Command::Bind(Wanted {
            ptt: None,
            ..wanted.clone()
        }));
        until("unavailable", || {
            status() == missing && voice_status() == VoiceBackground::Unavailable(MISSING.into())
        });
        send(Command::Bind(Wanted::default()));
        until("off", || status() == Background::Off);
        send(Command::Bind(wanted.clone()));
        until("unavailable", || status() == missing);
        send(Command::Bind(Wanted::default()));
        until("off", || status() == Background::Off);
        send(Command::Probe);
        until("probed as missing", || status() == missing);

        // A portal without the interface is missing too.
        let seen = Arc::new(Mutex::new(Seen::default()));
        let portal = serve_portal(seen.clone()).await;
        send(Command::Bind(Wanted::default()));
        until("off", || status() == Background::Off);
        send(Command::Bind(wanted.clone()));
        until("no interface", || status() == missing);

        // An older portal, with shortcuts and no registry.
        let server = portal.object_server();
        server.remove::<Registry, _>(PORTAL_PATH).await.unwrap();
        server.at(PORTAL_PATH, Portal(seen.clone())).await.unwrap();
        send(Command::Bind(Wanted::default()));
        until("off", || status() == Background::Off);
        send(Command::Probe);
        send(Command::Bind(wanted.clone()));
        until("bound", || {
            status() == Background::Bound("desktop F8".into())
        });
        until("voice shortcuts bound", || {
            voice_status()
                == VoiceBackground::Bound {
                    mute: Some("desktop CTRL+SHIFT+m".into()),
                    deafen: Some("desktop CTRL+SHIFT+d".into()),
                }
        });
        assert_eq!(seen.lock().unwrap().creators, [None]);
        server
            .at(PORTAL_PATH, Registry(seen.clone()))
            .await
            .unwrap();
        let interface = server.interface::<_, Portal>(PORTAL_PATH).await.unwrap();
        let emitter = interface.signal_emitter();
        let session = seen.lock().unwrap().session.clone().unwrap();
        let press = || activate(emitter, &seen, SHORTCUT_PTT);
        let release =
            || Portal::deactivated(emitter, session.as_ref(), SHORTCUT_PTT, 2, Options::new());
        assert!(press().await);
        until("held", held);
        for (id, action) in [
            (SHORTCUT_MUTE, Action::MuteVoice),
            (SHORTCUT_DEAFEN, Action::DeafenVoice),
        ] {
            assert!(activate(emitter, &seen, id).await);
            until("voice action", || actions.try_recv() == Ok(action));
            assert!(held());
            Portal::deactivated(emitter, session.as_ref(), id, 2, Options::new())
                .await
                .unwrap();
        }
        Portal::shortcuts_changed(
            emitter,
            session.as_ref(),
            shortcuts(&[
                (SHORTCUT_PTT.into(), "F7".into()),
                (SHORTCUT_MUTE.into(), "F10".into()),
            ]),
        )
        .await
        .unwrap();
        until("new descriptions", || {
            status() == Background::Bound("desktop F7".into())
                && voice_status()
                    == VoiceBackground::Bound {
                        mute: Some("desktop F10".into()),
                        deafen: None,
                    }
        });
        assert!(held());
        release().await.unwrap();
        until("released", || !held());
        // Many taps in a burst must end released.
        for _ in 0..200 {
            assert!(press().await);
            release().await.unwrap();
        }
        std::thread::sleep(Duration::from_millis(500));
        assert!(!held(), "a burst left the key held");

        // A new key closes the old session and drops what was held.
        assert!(press().await);
        until("held", held);
        send(Command::Bind(Wanted {
            ptt: Some(0xA3),
            ..wanted.clone()
        }));
        until("rebound", || {
            status() == Background::Bound("desktop Control_R".into())
        });
        assert!(!held());
        until("closed", || seen.lock().unwrap().closed == 1);

        send(Command::Bind(Wanted::default()));
        until("off", || status() == Background::Off);
        until("closed", || seen.lock().unwrap().closed == 2);

        // The desktop remembers the ids, and still a new session has to bind them.
        send(Command::Bind(wanted.clone()));
        until("bound again", || {
            status() == Background::Bound("desktop F8".into())
        });
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.lists, 0);
            assert_eq!(seen.binds, 3);
            assert_eq!(seen.creators.last(), Some(&Some(APP_ID.into())));
        }
        assert!(press().await);
        until("held", held);

        // Leaving lets go of all of them, without asking for push to talk alone first.
        *WANTED.lock().unwrap() = wanted.clone();
        release_shortcuts();
        assert!(!held());
        until("let go of all", || seen.lock().unwrap().closed == 3);
        until("off", || {
            status() == Background::Off && voice_status() == VoiceBackground::Off
        });
        assert_eq!(seen.lock().unwrap().binds, 3);

        seen.lock().unwrap().refuse = true;
        let mut changed = wanted.clone();
        changed.voice.mute = Some(Chord::new(Key::F9, Mods::NONE));
        send(Command::Bind(changed));
        until("refused", || {
            status() == Background::Unavailable(REFUSED.into())
        });
        until("voice refused", || {
            voice_status() == VoiceBackground::Unavailable(REFUSED.into())
        });
        std::thread::sleep(Duration::from_millis(500));
        // Both asks were refused, and no third one followed.
        assert_eq!(seen.lock().unwrap().binds, 5);
        seen.lock().unwrap().refuse = false;

        // A portal that cannot make a session is not a missing one.
        seen.lock().unwrap().broken = true;
        send(Command::Bind(wanted.clone()));
        until("failed", || {
            status() == Background::Unavailable(FAILED.into())
                && voice_status() == VoiceBackground::Unavailable(FAILED.into())
        });
        seen.lock().unwrap().broken = false;

        // Declining the voice keys leaves push to talk, asked for once on its own.
        let (binds, closed) = {
            let mut seen = seen.lock().unwrap();
            seen.refuse_voice = true;
            (seen.binds, seen.closed)
        };
        let refused = VoiceBackground::Unavailable(REFUSED.into());
        let other = Wanted {
            ptt: Some(0x78),
            ..wanted.clone()
        };
        send(Command::Bind(other.clone()));
        until("push to talk alone", || {
            status() == Background::Bound("desktop F9".into()) && voice_status() == refused
        });
        assert!(press().await);
        until("held", held);
        assert!(!activate(emitter, &seen, SHORTCUT_MUTE).await);
        std::thread::sleep(Duration::from_millis(500));
        {
            let seen = seen.lock().unwrap();
            assert_eq!(seen.binds, binds + 2);
            assert_eq!(seen.closed, closed + 1);
        }

        // A newer command ends the second ask while its dialog is open.
        seen.lock().unwrap().hang = true;
        send(Command::Bind(wanted.clone()));
        until("asked alone", || seen.lock().unwrap().binds == binds + 4);
        assert_eq!(status(), Background::Binding);
        assert_eq!(voice_status(), refused);
        assert!(!held());
        seen.lock().unwrap().hang = false;
        send(Command::Bind(other));
        until("bound past the dialog", || {
            status() == Background::Bound("desktop F9".into())
        });

        // The portal dies while the key is down: no release comes, so we let go ourselves.
        assert!(press().await);
        until("held", held);
        portal.release_name(PORTAL).await.unwrap();
        until("let go", || {
            !held() && status() == Background::Unavailable(LOST.into()) && voice_status() == refused
        });
    });
}
