//! Rich presence tests: PresenceGuard with activities, RichPresence aggregation,
//! AppDirectory caching, matching_activity, paced invites/ask_to_join, and invite previews.

use aaacord_directory::presence::PresenceStore;
use aaacord_net::error::Rejection;
use aaacord_net::identity::Identity;
use aaacord_net::rest::Session;
use aaacord_net::secret::Secret;
use aaacord_net::transport::{
    BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Socket, SocketReceiver,
    SocketSender, SocketTransport, TransportError, Transports,
};
use aaacord_session::activity::{PRESENCE_COOLDOWN, PresenceAction};
use aaacord_session::controller::{ControllerState, SessionController};
use aaacord_session::reducer::DispatchContext;
use aaacord_session::rich::{AppDirectory, FAILURE_TTL, RichPresence, Source, matching_activity};
use aaacord_session::send::SendOutcome;
use aaacord_session::transport::TransportGuard;
use aaacord_state::{Layout, Settings, Workspace};
use aaacord_types::activity::{ActivityInvite, InviteKind, OwnActivity, kind};
use aaacord_types::{Channel, RoomKind, UserStatus};
use chrono::Utc;
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

const SELF_ID: &str = "100000000000000001";
const GUILD_ID: &str = "200000000000000001";
const CHAN_GENERAL: &str = "300000000000000001";
const CHAN_DM: &str = "300000000000000099";

type HttpHandler =
    Box<dyn Fn(&HttpRequest, usize) -> Result<HttpResponse, TransportError> + Send + Sync>;

struct MockHttp {
    handler: HttpHandler,
    urls: Mutex<Vec<String>>,
}

impl MockHttp {
    fn new(
        handler: impl Fn(&HttpRequest, usize) -> Result<HttpResponse, TransportError>
        + Send
        + Sync
        + 'static,
    ) -> Arc<Self> {
        Arc::new(Self {
            handler: Box::new(handler),
            urls: Mutex::new(Vec::new()),
        })
    }

    fn calls(&self) -> usize {
        self.urls.lock().unwrap().len()
    }
}

impl HttpTransport for MockHttp {
    fn send(
        &self,
        request: HttpRequest,
        _max_response: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let idx = {
            let mut urls = self.urls.lock().unwrap();
            let i = urls.len();
            urls.push(request.url.clone());
            i
        };
        let reply = (self.handler)(&request, idx);
        Box::pin(async move { reply })
    }
}

fn ok_json(body: Value) -> Result<HttpResponse, TransportError> {
    Ok(HttpResponse {
        status: 200,
        headers: Headers::new(),
        body: body.to_string().into_bytes(),
    })
}

fn status_json(status: u16, body: Value) -> Result<HttpResponse, TransportError> {
    Ok(HttpResponse {
        status,
        headers: Headers::new(),
        body: body.to_string().into_bytes(),
    })
}

struct MockConn {
    in_tx: mpsc::UnboundedSender<Frame>,
    out_rx: Mutex<mpsc::UnboundedReceiver<Frame>>,
}

impl MockConn {
    fn push_json(&self, v: Value) {
        let _ = self.in_tx.send(Frame::Text(v.to_string()));
    }

    fn push_hello(&self) {
        self.push_json(json!({"op": 10, "d": {"heartbeat_interval": 60_000}}));
    }

    fn close(&self, code: u16) {
        let _ = self.in_tx.send(Frame::Close(code));
    }

    fn drain_sent(&self) -> Vec<Value> {
        let mut rx = self.out_rx.lock().unwrap();
        let mut out = Vec::new();
        while let Ok(frame) = rx.try_recv() {
            if let Frame::Text(text) = frame
                && let Ok(v) = serde_json::from_str(&text)
            {
                out.push(v);
            }
        }
        out
    }
}

struct MockSender(mpsc::UnboundedSender<Frame>);
impl SocketSender for MockSender {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        let res = self.0.send(frame).map_err(|_| TransportError::Io);
        Box::pin(async move { res })
    }
}

struct MockReceiver(mpsc::UnboundedReceiver<Frame>);
impl SocketReceiver for MockReceiver {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        Box::pin(async move { self.0.recv().await.ok_or(TransportError::Io) })
    }
}

struct MockSockets {
    queue: Mutex<VecDeque<Socket>>,
}

impl MockSockets {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            queue: Mutex::new(VecDeque::new()),
        })
    }

    fn push(&self) -> Arc<MockConn> {
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        self.queue.lock().unwrap().push_back(Socket {
            sender: Box::new(MockSender(out_tx)),
            receiver: Box::new(MockReceiver(in_rx)),
        });
        Arc::new(MockConn {
            in_tx,
            out_rx: Mutex::new(out_rx),
        })
    }
}

impl SocketTransport for MockSockets {
    fn connect<'a>(
        &'a self,
        _url: &'a str,
        _headers: Headers,
        _max_message: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        let socket = self.queue.lock().unwrap().pop_front();
        Box::pin(async move { socket.ok_or(TransportError::Connect) })
    }
}

fn ready_payload() -> Value {
    json!({
        "session_id": "sess_live_1",
        "resume_gateway_url": "wss://gateway.discord.gg",
        "user": {"id": SELF_ID, "username": "alice"},
        "guilds": [{
            "id": GUILD_ID,
            "name": "Guild",
            "channels": [{"id": CHAN_GENERAL, "type": 0, "name": "general"}]
        }],
        "private_channels": [{
            "id": CHAN_DM,
            "type": 1,
            "recipients": [{"id": "100000000000000002", "username": "bob"}]
        }],
        "relationships": []
    })
}

fn make_session(http: Arc<MockHttp>, sockets: Arc<MockSockets>) -> Arc<Session> {
    Arc::new(
        Session::new(
            Secret::new("tok"),
            Transports { http, sockets },
            Arc::new(Identity::with_system("en-US".into(), "UTC".into())),
        )
        .unwrap(),
    )
}

#[test]
fn rich_presence_ordering_dedup_hiding_and_limit() {
    let mut rp = RichPresence::new();
    let app = |id: &str, name: &str| OwnActivity {
        app_id: Some(id.into()),
        name: name.into(),
        kind: kind::PLAYING,
        ..Default::default()
    };
    let spotify = OwnActivity {
        kind: kind::LISTENING,
        details: "Song".into(),
        sync_id: "track1".into(),
        ..Default::default()
    };

    assert!(rp.set(Source::Music, Some(spotify.clone())));
    assert!(!rp.set(Source::Music, Some(spotify.clone())));
    assert!(rp.set(Source::Game, Some(app("10", "Detected Game"))));
    assert!(rp.set(Source::App(1), Some(app("1", "First App"))));
    assert!(rp.set(Source::App(2), Some(app("2", "Second App"))));

    // Newest app first, then older app, then game, then music.
    let shared = rp.shared();
    let names: Vec<&str> = shared.iter().map(|a| &*a.name).collect();
    assert_eq!(names, ["Second App", "First App", "Detected Game", ""]);
    assert_eq!(rp.find(Some("2")).unwrap().name.as_ref(), "Second App");
    assert_eq!(rp.find(None).unwrap().sync_id.as_ref(), "track1");

    // Detected game is hidden when an app reports the same app_id.
    assert!(rp.set(Source::App(3), Some(app("10", "RPC Game"))));
    let shared = rp.shared();
    assert_eq!(shared.len(), 4);
    assert_eq!(shared[0].name.as_ref(), "RPC Game");
    assert!(
        shared
            .iter()
            .filter(|a| a.app_id.as_deref() == Some("10"))
            .count()
            == 1
    );

    // One entry per app_id (newest wins).
    assert!(rp.set(Source::App(4), Some(app("1", "Newer First App"))));
    let shared = rp.shared();
    assert_eq!(shared.len(), 4);
    assert_eq!(shared[0].name.as_ref(), "Newer First App");
    assert!(
        shared
            .iter()
            .filter(|a| a.app_id.as_deref() == Some("1"))
            .count()
            == 1
    );

    // At most 4 overall.
    rp.set(Source::App(5), Some(app("5", "App 5")));
    rp.set(Source::App(6), Some(app("6", "App 6")));
    assert_eq!(rp.shared().len(), 4);

    // clear_kind removes only filtered sources.
    assert!(rp.clear_kind(|s| matches!(s, Source::Music)));
    assert_eq!(rp.shared().len(), 1);
    assert!(rp.find(None).is_some());
    assert!(!rp.clear_kind(|s| matches!(s, Source::Music)));

    assert!(rp.clear());
    assert!(!rp.clear());
    assert!(rp.shared().is_empty());
}

#[tokio::test]
async fn app_directory_caches_apps_assets_proxies_and_failures() {
    let miss_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let miss_calls_h = miss_calls.clone();
    let http = MockHttp::new(move |req, _| {
        if req.url.ends_with("/applications/100/rpc") {
            return ok_json(json!({"id": "100", "name": "Hades", "icon": "ic"}));
        }
        if req.url.ends_with("/applications/404/rpc") {
            let count = miss_calls_h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if count == 0 {
                return status_json(404, json!({}));
            }
            return ok_json(json!({"id": "404", "name": "Recovered", "icon": ""}));
        }
        if req.url.ends_with("/oauth2/applications/100/assets") {
            return ok_json(json!([{"id": "999", "name": "Hero_Icon", "type": 1}]));
        }
        if req.url.ends_with("/applications/100/external-assets") {
            return ok_json(json!([{
                "url": "https://img.test/a.png",
                "external_asset_path": "external/h1/https/img.test/a.png"
            }]));
        }
        status_json(500, json!({}))
    });
    let session = make_session(http.clone(), MockSockets::new());
    let dir = AppDirectory::new();
    let t0 = Instant::now();

    // Reported name + numeric asset id makes zero HTTP calls.
    let named = OwnActivity {
        app_id: Some("100".into()),
        name: "Local Name".into(),
        large_image: "123456".into(),
        ..Default::default()
    };
    let p = dir.payload_at(&session, &named, SELF_ID, t0).await.unwrap();
    assert_eq!(p["name"], "Local Name");
    assert_eq!(p["assets"]["large_image"], "123456");
    assert_eq!(http.calls(), 0);

    // Spotify makes zero HTTP calls and fills party.id with self_id.
    let sp = OwnActivity {
        kind: kind::LISTENING,
        details: "Track".into(),
        state: "Artist".into(),
        large_image: "spotify:abc".into(),
        sync_id: "trk1".into(),
        ..Default::default()
    };
    let sp_payload = dir.payload_at(&session, &sp, SELF_ID, t0).await.unwrap();
    assert_eq!(sp_payload["party"]["id"], format!("spotify:{SELF_ID}"));
    assert_eq!(sp_payload["assets"]["large_image"], "spotify:abc");
    assert_eq!(http.calls(), 0);

    // Empty name + asset key + external URL resolves all three and caches them.
    let lookup = OwnActivity {
        app_id: Some("100".into()),
        large_image: "hero_icon".into(),
        small_image: "https://img.test/a.png".into(),
        ..Default::default()
    };
    let p1 = dir
        .payload_at(&session, &lookup, SELF_ID, t0)
        .await
        .unwrap();
    assert_eq!(p1["name"], "Hades");
    assert_eq!(p1["assets"]["large_image"], "999");
    assert_eq!(
        p1["assets"]["small_image"],
        "mp:external/h1/https/img.test/a.png"
    );
    let calls_after_first = http.calls();
    assert_eq!(calls_after_first, 3);

    // Second call uses caches (0 new HTTP calls).
    let p2 = dir
        .payload_at(&session, &lookup, SELF_ID, t0)
        .await
        .unwrap();
    assert_eq!(p1, p2);
    assert_eq!(http.calls(), calls_after_first);

    // Unknown asset key and failed proxy drop pictures without losing the activity.
    let bad_pics = OwnActivity {
        app_id: Some("100".into()),
        large_image: "missing_key".into(),
        small_image: "https://img.test/missing.png".into(),
        ..Default::default()
    };
    let p3 = dir
        .payload_at(&session, &bad_pics, SELF_ID, t0)
        .await
        .unwrap();
    assert_eq!(p3["name"], "Hades");
    assert!(p3.get("assets").is_none());

    // Failed app lookup returns None and is cached for 10 minutes.
    let missing_app = OwnActivity {
        app_id: Some("404".into()),
        ..Default::default()
    };
    let calls_before = http.calls();
    assert!(
        dir.payload_at(&session, &missing_app, SELF_ID, t0)
            .await
            .is_none()
    );
    assert_eq!(http.calls(), calls_before + 1);
    assert!(
        dir.payload_at(
            &session,
            &missing_app,
            SELF_ID,
            t0 + Duration::from_secs(60)
        )
        .await
        .is_none()
    );
    assert_eq!(http.calls(), calls_before + 1);
    // After 10 minutes it retries and succeeds.
    let recovered = dir
        .payload_at(&session, &missing_app, SELF_ID, t0 + FAILURE_TTL)
        .await
        .unwrap();
    assert_eq!(recovered["name"], "Recovered");
}

#[test]
fn matching_activity_finds_same_app_and_party_or_none() {
    let mut store = PresenceStore::default();
    store.apply(
        &json!({
            "user": {"id": "42"},
            "status": "online",
            "activities": [
                {"type": 0, "name": "Hades", "application_id": "555", "party": {"id": "p1"}},
                {"type": 2, "name": "Spotify", "party": {"id": "spotify:42"}, "sync_id": "trk1"}
            ]
        }),
        None,
    );
    let game_invite = ActivityInvite {
        kind: InviteKind::Join,
        party_id: "p1".into(),
        app_id: Some("555".into()),
        name: "Hades".into(),
        icon: "".into(),
    };
    assert_eq!(
        matching_activity(&store, "42", &game_invite)
            .unwrap()
            .name
            .as_ref(),
        "Hades"
    );
    let ended = ActivityInvite {
        party_id: "p-old".into(),
        ..game_invite.clone()
    };
    assert!(matching_activity(&store, "42", &ended).is_none());

    let listen_invite = ActivityInvite {
        kind: InviteKind::Listen,
        party_id: "spotify:42".into(),
        app_id: None,
        name: "".into(),
        icon: "".into(),
    };
    assert_eq!(
        matching_activity(&store, "42", &listen_invite)
            .unwrap()
            .sync_id
            .as_ref(),
        "trk1"
    );
}

#[tokio::test]
async fn presence_guard_handles_activities_cooldown_ready_and_resumed() {
    let http = MockHttp::new(|_, _| ok_json(json!({})));
    let sockets = MockSockets::new();
    let conn1 = sockets.push();
    let guard = Arc::new(TransportGuard::injected(Transports {
        http: http.clone(),
        sockets: sockets.clone(),
    }));
    let mut controller = SessionController::new(
        guard,
        Arc::new(Identity::with_system("en-US".into(), "UTC".into())),
    );
    let settings = Settings::default();
    let mut workspace = Workspace::new("", "");
    let mut layout = Layout::default();

    controller
        .connect(Secret::new("tok"), "Alice", Some(SELF_ID), &settings)
        .await
        .unwrap();
    conn1.push_hello();
    conn1.push_json(json!({"op": 0, "s": 1, "t": "READY", "d": ready_payload()}));
    let t0 = Instant::now();
    controller
        .next_event(&mut workspace, &mut layout, &settings, Utc::now(), t0)
        .await
        .unwrap();
    let session = controller.session().unwrap().clone();
    let _ = conn1.drain_sent();

    // Unchanged (online, []) sends nothing.
    assert_eq!(
        controller
            .presence
            .apply(&session, UserStatus::Online, &[], t0)
            .await
            .unwrap(),
        PresenceAction::Unchanged
    );

    // Activity change sends immediately.
    let g1 = vec![json!({"name": "Hades", "type": 0})];
    assert_eq!(
        controller
            .presence
            .apply(&session, UserStatus::Online, &g1, t0)
            .await
            .unwrap(),
        PresenceAction::Send(UserStatus::Online)
    );

    // Another activity change inside 15 s is deferred; retrying at 15 s with newer state sends latest.
    let g2 = vec![json!({"name": "Celeste", "type": 0})];
    assert!(matches!(
        controller
            .presence
            .apply(
                &session,
                UserStatus::Online,
                &g2,
                t0 + Duration::from_secs(3)
            )
            .await
            .unwrap(),
        PresenceAction::Defer {
            status: UserStatus::Online,
            ..
        }
    ));
    let g3 = vec![json!({"name": "Hollow Knight", "type": 0})];
    assert_eq!(
        controller
            .presence
            .apply(&session, UserStatus::Online, &g3, t0 + PRESENCE_COOLDOWN)
            .await
            .unwrap(),
        PresenceAction::Send(UserStatus::Online)
    );
    let sent = conn1.drain_sent();
    assert_eq!(sent.last().unwrap()["d"]["activities"], json!(g3));

    // RESUMED keeps sent state so unchanged sends nothing.
    conn1.push_json(json!({"op": 0, "s": 2, "t": "RESUMED", "d": {}}));
    controller
        .next_event(
            &mut workspace,
            &mut layout,
            &settings,
            Utc::now(),
            t0 + PRESENCE_COOLDOWN * 2,
        )
        .await
        .unwrap();
    assert_eq!(
        controller
            .presence
            .apply(
                &session,
                UserStatus::Online,
                &g3,
                t0 + PRESENCE_COOLDOWN * 2
            )
            .await
            .unwrap(),
        PresenceAction::Unchanged
    );

    // A fresh READY with different activities (e.g. empty) means g3 will be sent again.
    controller
        .presence
        .mark_identified(UserStatus::Online, vec![]);
    assert_eq!(
        controller
            .presence
            .apply(
                &session,
                UserStatus::Online,
                &g3,
                t0 + PRESENCE_COOLDOWN * 3
            )
            .await
            .unwrap(),
        PresenceAction::Send(UserStatus::Online)
    );

    // Failed send does not mark state as sent.
    conn1.close(1000);
    controller.disconnect().await;
    assert!(
        controller
            .presence
            .apply(
                &session,
                UserStatus::DoNotDisturb,
                &g1,
                t0 + PRESENCE_COOLDOWN * 4
            )
            .await
            .is_err()
    );
    assert_ne!(controller.presence.sent(), Some(UserStatus::DoNotDisturb));
}

#[tokio::test]
async fn invites_and_ask_to_join_respect_confirmation_pacing_and_rejection() {
    let msg_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let msg_calls_h = msg_calls.clone();
    let http = MockHttp::new(move |req, _| {
        if req.url.contains("/messages") {
            let n = msg_calls_h.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if n == 2 {
                return status_json(401, json!({"message": "401: Unauthorized"}));
            }
            return ok_json(json!({
                "id": format!("900{n}"),
                "channel_id": CHAN_DM,
                "author": {"id": SELF_ID, "username": "alice"},
                "timestamp": "2026-05-02T05:00:00Z",
                "content": "",
                "activity": {"type": 1, "party_id": "p1"},
                "application": {"id": "555", "name": "Hades"}
            }));
        }
        ok_json(json!({}))
    });
    let sockets = MockSockets::new();
    let conn = sockets.push();
    let guard = Arc::new(TransportGuard::injected(Transports {
        http: http.clone(),
        sockets: sockets.clone(),
    }));
    let mut controller = SessionController::new(
        guard,
        Arc::new(Identity::with_system("en-US".into(), "UTC".into())),
    );
    let settings = Settings::default();
    let mut workspace = Workspace::new("", "");
    let mut layout = Layout::default();

    controller
        .connect(Secret::new("tok"), "Alice", Some(SELF_ID), &settings)
        .await
        .unwrap();
    conn.push_hello();
    conn.push_json(json!({"op": 0, "s": 1, "t": "READY", "d": ready_payload()}));
    let mono = Instant::now();
    controller
        .next_event(&mut workspace, &mut layout, &settings, Utc::now(), mono)
        .await
        .unwrap();

    // Before first-send confirmation: refused, zero HTTP calls.
    let now = Utc::now();
    let before = controller
        .invite_to_activity(
            &mut workspace,
            CHAN_GENERAL,
            InviteKind::Join,
            Some("555".into()),
            "p1".into(),
            || now,
            None,
        )
        .await;
    assert!(matches!(before, SendOutcome::NeedsFirstConfirmation { .. }));
    assert_eq!(msg_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    // ask_to_join refuses a guild text channel or missing room.
    controller.sends.confirm_first_send();
    let bad_room = controller
        .ask_to_join(
            &mut workspace,
            CHAN_GENERAL,
            "555".into(),
            "p1".into(),
            || now,
            None,
        )
        .await;
    assert!(matches!(bad_room, SendOutcome::Invalid { .. }));
    let missing_room = controller
        .ask_to_join(
            &mut workspace,
            "999999999999999999",
            "555".into(),
            "p1".into(),
            || now,
            None,
        )
        .await;
    assert!(matches!(missing_room, SendOutcome::Invalid { .. }));
    assert_eq!(msg_calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    // Confirmed invite sends and records in pacer.
    let sent = controller
        .invite_to_activity(
            &mut workspace,
            CHAN_GENERAL,
            InviteKind::Join,
            Some("555".into()),
            "p1".into(),
            || now,
            None,
        )
        .await;
    assert!(matches!(sent, SendOutcome::Sent(_)));
    assert_eq!(msg_calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert!(
        !controller
            .sends
            .pacer()
            .delay(CHAN_GENERAL, now, "")
            .is_zero()
    );

    // Confirmed ask_to_join to existing DM succeeds.
    let asked = controller
        .ask_to_join(
            &mut workspace,
            CHAN_DM,
            "555".into(),
            "p1".into(),
            || now + chrono::TimeDelta::seconds(2),
            None,
        )
        .await;
    assert!(matches!(asked, SendOutcome::Sent(_)));
    assert_eq!(msg_calls.load(std::sync::atomic::Ordering::SeqCst), 2);

    // 401 rejection stops the session immediately.
    let rejected = controller
        .invite_to_activity(
            &mut workspace,
            CHAN_DM,
            InviteKind::Listen,
            None,
            "spotify:1".into(),
            || now + chrono::TimeDelta::seconds(5),
            None,
        )
        .await;
    assert!(matches!(
        rejected,
        SendOutcome::SessionRejected {
            rejection: Rejection::SessionExpired,
            ..
        }
    ));
    assert_eq!(
        controller.state(),
        ControllerState::Rejected(Rejection::SessionExpired)
    );
}

#[test]
fn reducer_previews_invite_messages_in_activity_and_notifications() {
    let mut reducer = aaacord_session::SessionReducer::new(SELF_ID);
    let mut workspace = Workspace::new(SELF_ID, "alice");
    let mut layout = Layout::default();
    let settings = Settings::default();
    workspace.put_group(aaacord_state::Group::new(GUILD_ID, "Guild"));
    let mut general = Channel::new(CHAN_GENERAL, "general", RoomKind::Text);
    general.guild_id = Some(GUILD_ID.into());
    workspace.add_channel(GUILD_ID, general);
    workspace.put_group(aaacord_state::Group::new(
        aaacord_state::workspace::DM_GROUP_ID,
        "Direct Messages",
    ));
    workspace.add_channel(
        aaacord_state::workspace::DM_GROUP_ID,
        Channel::new(CHAN_DM, "bob", RoomKind::Dm),
    );

    let ctx = DispatchContext::new(&settings, Utc::now(), Instant::now());
    reducer.apply(
        "MESSAGE_CREATE",
        &json!({
            "id": "5001",
            "channel_id": CHAN_DM,
            "author": {"id": "100000000000000002", "username": "bob"},
            "timestamp": "2026-05-02T05:00:00Z",
            "content": "",
            "activity": {"type": 1, "party_id": "p1"},
            "application": {"id": "555", "name": "Hades"}
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert_eq!(
        reducer.activity()[0].preview.as_ref(),
        "Invited you to play Hades"
    );

    reducer.apply(
        "MESSAGE_CREATE",
        &json!({
            "id": "5002",
            "channel_id": CHAN_GENERAL,
            "guild_id": GUILD_ID,
            "author": {"id": "100000000000000002", "username": "bob"},
            "timestamp": "2026-05-02T05:00:01Z",
            "content": "",
            "mentions": [{"id": SELF_ID, "username": "alice"}],
            "activity": {"type": 3, "party_id": "spotify:2"}
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert_eq!(
        reducer.notifications()[0].preview.as_ref(),
        "Invited you to listen along"
    );
}
