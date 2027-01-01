//! Comprehensive offline tests for `aaacord-session` using in-memory `HttpTransport`
//! and `SocketTransport` fakes. Never contacts Discord or constructs `Transports::real()`.

use aaacord_net::cooldown::Cooldowns;
use aaacord_net::email_auth::AuthError;
use aaacord_net::error::Rejection;
use aaacord_net::gateway::GatewayError;
use aaacord_net::identity::Identity;
use aaacord_net::remote_auth::{RemoteAuthError, RemoteAuthStage, RemoteAuthUpdate};
use aaacord_net::rest::Session;
use aaacord_net::secret::Secret;
use aaacord_net::transport::{
    Body, BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Method, Socket,
    SocketReceiver, SocketSender, SocketTransport, TransportError, Transports,
};
use aaacord_session::accounts::{AccountSlot, AccountsManager, should_clear_session_key};
use aaacord_session::actions;
use aaacord_session::activity::{PRESENCE_COOLDOWN, PresenceAction, TYPING_THROTTLE, ack_channel};
use aaacord_session::auth::{
    EmailAuthController, EmailFlowError, NetQrRunner, QrFlowError, QrRunner, RemoteAuthController,
};
use aaacord_session::controller::{ConnectError, ControllerState, SessionController};
use aaacord_session::reducer::{
    AlertList, DispatchContext, InteractionUpdate, SessionReducer, SessionUpdate,
};
use aaacord_session::send::{
    MutationOutcome, SendOutcome, convert_upload, outgoing_allowed_mentions,
};
use aaacord_session::transport::{TransportGuard, TransportGuardError};
use aaacord_state::workspace::{QueuedSend, Room, Upload, UploadSource};
use aaacord_state::{Layout, Settings, Workspace};
use aaacord_types::{Channel, Post, Reaction, RoomKind, UserStatus};
use chrono::{DateTime, TimeDelta, Utc};
use serde_json::{Value, json};
use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::sync::{mpsc, watch};

const SELF_ID: &str = "100000000000000001";
const OTHER_ID: &str = "100000000000000002";
const GUILD_ID: &str = "200000000000000001";
const CHAN_GENERAL: &str = "300000000000000001";
const CHAN_RANDOM: &str = "300000000000000002";
const CHAN_VOICE: &str = "300000000000000003";
const THREAD_ID: &str = "400000000000000001";
const DM_ID: &str = "500000000000000001";
const MSG_1: &str = "600000000000000001";
const MSG_2: &str = "600000000000000002";
const ROLE_MOD: &str = "700000000000000001";

#[derive(Clone)]
struct RecordedPart {
    name: String,
    file_name: Option<String>,
    data: Vec<u8>,
}

#[derive(Clone)]
struct RecordedRequest {
    method: Method,
    url: String,
    body: Vec<u8>,
    parts: Vec<RecordedPart>,
}

impl RecordedRequest {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).expect("request body should be valid json")
    }
}

enum FakeReply {
    Ok(u16, String),
    Err(TransportError),
}

type HttpHandler = Box<dyn Fn(&RecordedRequest, usize) -> FakeReply + Send + Sync>;

#[derive(Clone)]
struct FakeHttp {
    handler: Arc<HttpHandler>,
    sent: Arc<Mutex<Vec<RecordedRequest>>>,
}

impl FakeHttp {
    fn new(handler: impl Fn(&RecordedRequest, usize) -> FakeReply + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(Box::new(handler)),
            sent: Arc::default(),
        }
    }

    fn always_json(body: Value) -> Self {
        let text = body.to_string();
        Self::new(move |_, _| FakeReply::Ok(200, text.clone()))
    }

    fn calls(&self) -> usize {
        self.sent.lock().expect("lock").len()
    }

    fn requests(&self) -> Vec<RecordedRequest> {
        self.sent.lock().expect("lock").clone()
    }
}

impl HttpTransport for FakeHttp {
    fn send(
        &self,
        request: HttpRequest,
        _max_response: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let (body, parts) = match request.body {
            Body::Empty => (Vec::new(), Vec::new()),
            Body::Json(bytes) => (bytes.to_vec(), Vec::new()),
            Body::Multipart(multipart) => {
                let first = multipart
                    .first()
                    .map(|p| p.data.clone())
                    .unwrap_or_default();
                let parts = multipart
                    .into_iter()
                    .map(|p| RecordedPart {
                        name: p.name,
                        file_name: p.file_name,
                        data: p.data,
                    })
                    .collect();
                (first, parts)
            }
        };
        let recorded = RecordedRequest {
            method: request.method,
            url: request.url,
            body,
            parts,
        };
        let index = {
            let mut sent = self.sent.lock().expect("lock");
            let idx = sent.len();
            sent.push(recorded.clone());
            idx
        };
        let reply = (self.handler)(&recorded, index);
        Box::pin(async move {
            match reply {
                FakeReply::Ok(status, body) => Ok(HttpResponse {
                    status,
                    headers: Headers::new(),
                    body: body.into_bytes(),
                }),
                FakeReply::Err(err) => Err(err),
            }
        })
    }
}

struct FakeSender {
    out: Arc<Mutex<Vec<String>>>,
}

impl SocketSender for FakeSender {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        if let Frame::Text(text) = frame {
            self.out.lock().expect("lock").push(text);
        }
        Box::pin(async { Ok(()) })
    }
}

struct FakeReceiver {
    rx: mpsc::UnboundedReceiver<Frame>,
}

impl SocketReceiver for FakeReceiver {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        Box::pin(async move { self.rx.recv().await.ok_or(TransportError::Io) })
    }
}

#[derive(Clone)]
struct FakeSocketHandle {
    inbound: mpsc::UnboundedSender<Frame>,
    outbound: Arc<Mutex<Vec<String>>>,
}

impl FakeSocketHandle {
    fn push_json(&self, value: Value) {
        let _ = self.inbound.send(Frame::Text(value.to_string()));
    }

    fn push_hello(&self) {
        self.push_json(json!({"op": 10, "d": {"heartbeat_interval": 45000}}));
    }

    fn outbound_frames(&self) -> Vec<Value> {
        self.outbound
            .lock()
            .expect("lock")
            .iter()
            .filter_map(|s| serde_json::from_str(s).ok())
            .collect()
    }
}

type QueuedSocket = (mpsc::UnboundedReceiver<Frame>, Arc<Mutex<Vec<String>>>);

#[derive(Clone)]
struct FakeSockets {
    queue: Arc<Mutex<VecDeque<QueuedSocket>>>,
    connects: Arc<AtomicUsize>,
}

impl FakeSockets {
    fn new() -> Self {
        Self {
            queue: Arc::default(),
            connects: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn add_connection(&self) -> FakeSocketHandle {
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let outbound = Arc::new(Mutex::new(Vec::new()));
        self.queue
            .lock()
            .expect("lock")
            .push_back((in_rx, outbound.clone()));
        FakeSocketHandle {
            inbound: in_tx,
            outbound,
        }
    }
}

impl SocketTransport for FakeSockets {
    fn connect<'a>(
        &'a self,
        _url: &'a str,
        _headers: Headers,
        _max_message: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        let next = self.queue.lock().expect("lock").pop_front();
        Box::pin(async move {
            let (in_rx, outbound) = next.ok_or(TransportError::Connect)?;
            Ok(Socket {
                sender: Box::new(FakeSender { out: outbound }),
                receiver: Box::new(FakeReceiver { rx: in_rx }),
            })
        })
    }
}

fn test_identity() -> Arc<Identity> {
    Arc::new(Identity::default())
}

fn test_session(http: FakeHttp, sockets: FakeSockets) -> Arc<Session> {
    let transports = Transports::new(http, sockets);
    let session = Session::new(
        Secret::new("synthetic-test-token"),
        transports,
        test_identity(),
    )
    .expect("session");
    session.set_self_id(SELF_ID.into());
    Arc::new(session)
}

fn ready_payload() -> Value {
    json!({
        "session_id": "sess-1",
        "resume_gateway_url": "wss://gateway.discord.gg/",
        "user": {
            "id": SELF_ID,
            "username": "alice",
            "global_name": "Alice",
            "avatar": "av1"
        },
        "users": [
            {"id": SELF_ID, "username": "alice", "global_name": "Alice", "avatar": "av1"},
            {"id": OTHER_ID, "username": "bob", "global_name": "Bob", "avatar": "av2"}
        ],
        "private_channels": [
            {
                "id": DM_ID,
                "type": 1,
                "recipient_ids": [OTHER_ID],
                "last_message_id": MSG_1
            }
        ],
        "relationships": [
            {"id": OTHER_ID, "user_id": OTHER_ID, "type": 1}
        ],
        "read_state": {
            "entries": [
                {"id": CHAN_GENERAL, "read_state_type": 0, "last_message_id": "0", "mention_count": 0}
            ]
        },
        "guilds": [
            {
                "id": GUILD_ID,
                "properties": {
                    "name": "Test Guild",
                    "owner_id": OTHER_ID,
                    "system_channel_flags": 0
                },
                "roles": [
                    {"id": GUILD_ID, "name": "@everyone", "position": 0, "permissions": "68608"},
                    {"id": ROLE_MOD, "name": "Mods", "position": 5, "hoist": true, "color": 0x3366ff, "permissions": "0"}
                ],
                "emojis": [
                    {"id": "800000000000000001", "name": "wave", "animated": false}
                ],
                "channels": [
                    {"id": CHAN_GENERAL, "type": 0, "name": "general", "position": 0, "permission_overwrites": []},
                    {"id": CHAN_RANDOM, "type": 0, "name": "random", "position": 1, "permission_overwrites": []},
                    {"id": CHAN_VOICE, "type": 2, "name": "lounge", "position": 2, "permission_overwrites": []},
                    {
                        "id": THREAD_ID,
                        "type": 11,
                        "name": "thread-one",
                        "parent_id": CHAN_GENERAL,
                        "owner_id": OTHER_ID,
                        "message_count": 2,
                        "member_count": 1,
                        "thread_metadata": {"archived": false, "locked": false, "auto_archive_duration": 1440}
                    }
                ]
            }
        ],
        "merged_members": [
            [
                {"user_id": SELF_ID, "roles": [ROLE_MOD], "nick": "AliceMod"},
                {"user_id": OTHER_ID, "roles": [], "nick": "Bobby"}
            ]
        ],
        "merged_presences": {
            "friends": [],
            "guilds": [[
                {"user": {"id": OTHER_ID}, "status": "online", "activities": []}
            ]]
        }
    })
}

fn post_json(id: &str, channel_id: &str, user_id: &str, content: &str) -> Value {
    json!({
        "id": id,
        "channel_id": channel_id,
        "guild_id": GUILD_ID,
        "type": 0,
        "content": content,
        "timestamp": "2026-12-28T12:00:00Z",
        "author": {"id": user_id, "username": "user", "global_name": "User"},
        "mentions": [],
        "mention_roles": [],
        "mention_everyone": false,
        "attachments": [],
        "embeds": [],
        "reactions": []
    })
}

#[test]
fn mentions_are_told_apart_and_alert_in_channels_never_opened() {
    use aaacord_session::NotificationItem;
    use aaacord_state::alerts::Ping;

    let mut reducer = SessionReducer::new(SELF_ID);
    let mut workspace = Workspace::new(SELF_ID, "Alice");
    let mut layout = Layout::default();
    let settings = Settings {
        notify_everyone: false,
        ..Settings::default()
    };
    let ctx = DispatchContext::new(&settings, Utc::now(), Instant::now());
    reducer.apply("READY", &ready_payload(), &mut workspace, &mut layout, ctx);
    let mut send = |id: &str, change: &dyn Fn(&mut Value)| {
        let mut post = post_json(id, CHAN_GENERAL, OTHER_ID, "hi");
        change(&mut post);
        let updates = reducer.apply("MESSAGE_CREATE", &post, &mut workspace, &mut layout, ctx);
        let alert = updates.into_iter().find_map(|u| match u {
            SessionUpdate::Alert { post, ping, .. } => Some((post.id.clone(), ping)),
            _ => None,
        });
        let listed = reducer
            .notifications()
            .iter()
            .find(|n| &*n.message_id == id);
        (listed.map(|n| (n.ping, n.reply)), alert)
    };
    let me = json!([{"id": SELF_ID, "username": "alice"}]);
    let them = json!({"id": "1", "channel_id": CHAN_GENERAL, "content": "x",
        "timestamp": "2026-12-28T12:00:00Z", "author": {"id": OTHER_ID, "username": "bob"}});

    // The channel was never opened, so it keeps no messages, and still alerts.
    let (listed, alert) = send("600000000000000101", &|p| p["mentions"] = me.clone());
    assert_eq!(listed, Some((Ping::You, false)));
    assert_eq!(alert, Some(("600000000000000101".into(), Some(Ping::You))));
    let (listed, alert) = send("600000000000000102", &|p| {
        p["mention_roles"] = json!([ROLE_MOD]);
    });
    assert_eq!(listed, Some((Ping::Role, false)));
    assert_eq!(alert, None, "role mentions alert only on request");
    let (listed, alert) = send("600000000000000103", &|p| {
        p["mention_everyone"] = json!(true)
    });
    assert_eq!(listed, Some((Ping::Everyone, false)));
    assert_eq!(alert, None, "turned off above");
    let (listed, alert) = send("600000000000000104", &|p| {
        p["type"] = json!(19);
        p["referenced_message"] = them.clone();
    });
    assert_eq!((listed, alert), (None, None), "a reply to someone else");

    // Clearing one list leaves the other, and what Discord sends is added without doubles.
    reducer.forget_alerts(AlertList::Broad, None);
    let left = reducer.notifications().to_vec();
    assert_eq!(left.len(), 1);
    let older = NotificationItem {
        message_id: "600000000000000100".into(),
        ..left[0].clone()
    };
    reducer.merge_notifications(vec![older, left[0].clone()]);
    let ids: Vec<_> = reducer
        .notifications()
        .iter()
        .map(|n| &*n.message_id)
        .collect();
    assert_eq!(ids, ["600000000000000101", "600000000000000100"]);
}

#[tokio::test]
async fn offline_mode_refuses_network_calls_and_never_touches_real_transports() {
    let guard = Arc::new(TransportGuard::offline());
    assert!(guard.is_offline());
    assert!(!guard.allows_network());
    assert!(!guard.real_attempted());

    let res = guard.resolve();
    assert!(matches!(res, Err(TransportGuardError::OfflineRefused)));
    assert_eq!(guard.refused_attempts(), 1);
    assert!(!guard.real_attempted());

    // SessionController refuses connect.
    let mut controller = SessionController::new(guard.clone(), test_identity());
    let settings = Settings::default();
    let connect_err = controller
        .connect(Secret::new("tok"), "Demo", None, &settings)
        .await
        .expect_err("offline connect must fail");
    assert!(matches!(
        connect_err,
        ConnectError::Offline(TransportGuardError::OfflineRefused)
    ));
    assert_eq!(controller.state(), ControllerState::Offline);
    assert_eq!(controller.running_tasks(), 0);
    assert!(!guard.real_attempted());

    // EmailAuthController refuses login.
    let email =
        EmailAuthController::new(guard.clone(), test_identity(), Arc::new(Cooldowns::new()));
    let email_err = email
        .login("alice@example.invalid", &Secret::new("password123"))
        .await
        .expect_err("offline email auth must fail");
    assert!(matches!(
        email_err,
        EmailFlowError::Offline(TransportGuardError::OfflineRefused)
    ));

    // RemoteAuthController refuses start before calling the runner.
    struct PanicRunner;
    impl QrRunner for PanicRunner {
        fn run<'a>(
            &'a self,
            _update: &'a (dyn Fn(RemoteAuthUpdate) + Send + Sync),
            _cancel: watch::Receiver<bool>,
        ) -> BoxFuture<'a, Result<Secret, RemoteAuthError>> {
            panic!("runner must not be called in offline mode")
        }
    }
    let mut qr = RemoteAuthController::new(guard.clone());
    assert_eq!(qr.started_count(), 0);
    let qr_err = qr
        .start(&PanicRunner, &|_| {})
        .await
        .expect_err("offline qr must fail");
    assert!(matches!(
        qr_err,
        QrFlowError::Offline(TransportGuardError::OfflineRefused)
    ));
    assert_eq!(qr.started_count(), 0);
    assert_eq!(guard.refused_attempts(), 4);
    assert!(!guard.real_attempted());
}

#[tokio::test]
async fn ready_supplemental_subscriptions_and_channel_switches() {
    let http = FakeHttp::always_json(json!({}));
    let sockets = FakeSockets::new();
    let conn = sockets.add_connection();
    let guard = Arc::new(TransportGuard::injected(Transports::new(
        http,
        sockets.clone(),
    )));

    let mut controller = SessionController::new(guard, test_identity());
    let settings = Settings::default();
    let mut workspace = Workspace::new("", "");
    let mut layout = Layout::default();

    controller
        .connect(Secret::new("fake-token"), "Alice", Some(SELF_ID), &settings)
        .await
        .expect("connect");

    conn.push_hello();
    conn.push_json(json!({"op": 0, "s": 1, "t": "READY", "d": ready_payload()}));
    let now = Utc::now();
    let mono = Instant::now();
    let updates = controller
        .next_event(&mut workspace, &mut layout, &settings, now, mono)
        .await
        .expect("ready event");
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::Ready { self_id } if &**self_id == SELF_ID))
    );
    assert_eq!(controller.state(), ControllerState::Live);
    assert!(workspace.group(GUILD_ID).is_some());
    assert!(workspace.room(CHAN_GENERAL).is_some());
    assert!(workspace.room(CHAN_RANDOM).is_some());
    assert!(workspace.room(DM_ID).is_some());

    // READY_SUPPLEMENTAL adds presence and voice states.
    conn.push_json(json!({
        "op": 0,
        "s": 2,
        "t": "READY_SUPPLEMENTAL",
        "d": {
            "guilds": [{"id": GUILD_ID, "voice_states": [
                {"user_id": OTHER_ID, "channel_id": CHAN_VOICE, "self_mute": true}
            ]}],
            "merged_members": [[]],
            "lazy_private_channels": [],
            "voice_states": []
        }
    }));
    let supp_updates = controller
        .next_event(&mut workspace, &mut layout, &settings, now, mono)
        .await
        .expect("ready supplemental");
    assert!(
        supp_updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::VoiceUpdated(Some(g)) if &**g == GUILD_ID))
    );
    assert_eq!(
        workspace
            .room(CHAN_VOICE)
            .expect("voice room")
            .listeners
            .len(),
        1
    );

    // Subscribe to CHAN_GENERAL, flush op 37, switch to CHAN_RANDOM and flush again.
    let dir_instance = controller
        .reducer
        .directory
        .guild(GUILD_ID)
        .expect("guild dir")
        .instance();
    let list_id = controller
        .reducer
        .directory
        .guild(GUILD_ID)
        .expect("guild dir")
        .member_list_id(CHAN_GENERAL);
    let session = controller.session().expect("session").clone();

    let (reset, _) = controller.roster.show(
        &mut controller.reducer.members,
        GUILD_ID,
        CHAN_GENERAL,
        false,
        list_id.as_deref(),
        dir_instance,
        0,
        30,
        mono,
    );
    assert!(reset);
    let due = controller.roster.pending_due().expect("pending due");
    assert!(
        controller
            .roster
            .flush_due(&session, &mut controller.reducer.members, due)
            .await
            .expect("flush general")
    );

    // Receive GUILD_MEMBER_LIST_UPDATE SYNC.
    let list_update = json!({
        "guild_id": GUILD_ID,
        "id": list_id.as_deref().unwrap_or("everyone"),
        "member_count": 2,
        "online_count": 2,
        "groups": [{"id": "online", "count": 2}],
        "ops": [{
            "op": "SYNC",
            "range": [0, 99],
            "items": [
                {"group": {"id": "online", "count": 2}},
                {"member": {"user": {"id": SELF_ID, "username": "alice"}, "roles": [ROLE_MOD]}},
                {"member": {"user": {"id": OTHER_ID, "username": "bob"}, "roles": []}}
            ]
        }]
    });
    let panel_updates = controller.reducer.apply(
        "GUILD_MEMBER_LIST_UPDATE",
        &list_update,
        &mut workspace,
        &mut layout,
        DispatchContext::new(&settings, now, mono),
    );
    assert!(
        panel_updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::MemberListUpdated { visible: true }))
    );
    assert!(
        controller
            .reducer
            .members
            .roster()
            .expect("roster")
            .received()
    );

    // Switch channel subscription to CHAN_RANDOM.
    assert!(workspace.open(CHAN_RANDOM, &layout));
    let list_id_random = controller
        .reducer
        .directory
        .guild(GUILD_ID)
        .expect("guild dir")
        .member_list_id(CHAN_RANDOM);
    controller.roster.show(
        &mut controller.reducer.members,
        GUILD_ID,
        CHAN_RANDOM,
        false,
        list_id_random.as_deref(),
        dir_instance,
        0,
        30,
        mono + Duration::from_secs(1),
    );
    let due2 = controller.roster.pending_due().expect("pending due 2");
    assert!(
        controller
            .roster
            .flush_due(&session, &mut controller.reducer.members, due2)
            .await
            .expect("flush random")
    );
    let op37_count = conn
        .outbound_frames()
        .iter()
        .filter(|v| v.get("op").and_then(Value::as_i64) == Some(37))
        .count();
    assert!(
        op37_count >= 2,
        "expected at least 2 op 37 frames, got {op37_count}"
    );

    // Permanent GUILD_DELETE purges layout metadata.
    layout.stars.insert(CHAN_GENERAL.into());
    layout.favorite_servers.insert(GUILD_ID.into());
    let del = controller.reducer.apply(
        "GUILD_DELETE",
        &json!({"id": GUILD_ID, "unavailable": false}),
        &mut workspace,
        &mut layout,
        DispatchContext::new(&settings, now, mono),
    );
    assert!(del.iter().any(|u| matches!(
        u,
        SessionUpdate::ServerRemoved { guild, unavailable: false } if &**guild == GUILD_ID
    )));
    assert!(!layout.stars.contains(CHAN_GENERAL));
    assert!(!layout.favorite_servers.contains(GUILD_ID));
    assert!(workspace.group(GUILD_ID).is_none());

    controller.disconnect().await;
    assert_eq!(controller.running_tasks(), 0);
}

#[test]
fn thread_members_update_routes_to_both_directory_and_member_panel() {
    let mut reducer = SessionReducer::new(SELF_ID);
    let mut workspace = Workspace::new(SELF_ID, "Alice");
    let mut layout = Layout::default();
    let settings = Settings::default();
    let now = Utc::now();
    let mono = Instant::now();
    let ctx = DispatchContext::new(&settings, now, mono);

    reducer.apply("READY", &ready_payload(), &mut workspace, &mut layout, ctx);

    // Subscribe MemberPanel to THREAD_ID and seed initial roster via THREAD_MEMBER_LIST_UPDATE.
    let dir_instance = reducer.directory.guild(GUILD_ID).expect("dir").instance();
    reducer.members.show(
        GUILD_ID,
        THREAD_ID,
        true,
        Some(THREAD_ID),
        dir_instance,
        0,
        20,
        mono,
    );
    let ticket = reducer.members.begin_send(mono).expect("ticket");
    reducer.members.complete(ticket, true);

    reducer.apply(
        "THREAD_MEMBER_LIST_UPDATE",
        &json!({
            "guild_id": GUILD_ID,
            "thread_id": THREAD_ID,
            "members": [{"user_id": OTHER_ID}]
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(
        !reducer
            .directory
            .guild(GUILD_ID)
            .expect("dir")
            .channel(THREAD_ID, now)
            .expect("thread")
            .thread
            .expect("info")
            .joined
    );

    // Now dispatch THREAD_MEMBERS_UPDATE adding SELF_ID and bumping member_count to 5.
    let updates = reducer.apply(
        "THREAD_MEMBERS_UPDATE",
        &json!({
            "id": THREAD_ID,
            "guild_id": GUILD_ID,
            "member_count": 5,
            "added_members": [{"user_id": SELF_ID}],
            "removed_member_ids": []
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );

    // BOTH MemberPanel and Directory must have received it!
    assert!(
        updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::MemberListUpdated { visible: true }))
    );
    assert!(updates.iter().any(
        |u| matches!(u, SessionUpdate::ChannelsUpdated { guild, .. } if &**guild == GUILD_ID)
    ));
    assert!(reducer.members.roster().expect("roster").contains(SELF_ID));
    let thread_info = reducer
        .directory
        .guild(GUILD_ID)
        .expect("dir")
        .channel(THREAD_ID, now)
        .expect("thread")
        .thread
        .expect("info");
    assert!(thread_info.joined);
    assert_eq!(thread_info.member_count, 5);
}

#[test]
fn reducer_handles_messages_reactions_typing_interactions_and_reconnecting() {
    let mut reducer = SessionReducer::new(SELF_ID);
    let mut workspace = Workspace::new(SELF_ID, "Alice");
    let mut layout = Layout::default();
    let settings = Settings {
        message_log: true,
        log_edits: true,
        log_deletes: true,
        ..Settings::default()
    };
    let now = Utc::now();
    let mono = Instant::now();
    let ctx = DispatchContext::new(&settings, now, mono);

    reducer.apply("READY", &ready_payload(), &mut workspace, &mut layout, ctx);
    workspace.open(CHAN_GENERAL, &layout);

    // Typing start -> indicator present.
    reducer.apply(
        "TYPING_START",
        &json!({"channel_id": CHAN_GENERAL, "user_id": OTHER_ID, "member": {"nick": "Bobby"}}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(reducer.typing.line(CHAN_GENERAL, mono).is_some());

    // MESSAGE_CREATE with mention clears typing and records notification when unfocused.
    let mut msg = post_json(MSG_1, CHAN_GENERAL, OTHER_ID, "hi <@100000000000000001>");
    msg["mentions"] = json!([{"id": SELF_ID, "username": "alice", "global_name": "Alice"}]);
    let unfocused = DispatchContext {
        app_focused: false,
        ..ctx
    };
    let updates = reducer.apply(
        "MESSAGE_CREATE",
        &msg,
        &mut workspace,
        &mut layout,
        unfocused,
    );
    assert!(reducer.typing.line(CHAN_GENERAL, mono).is_none());
    assert!(updates.iter().any(|u| matches!(
        u,
        SessionUpdate::MessageAdded {
            mention: true,
            notify: true,
            ..
        }
    )));
    assert_eq!(reducer.notification_count(), 1);
    assert_eq!(reducer.activity().len(), 1);

    // Forgetting an alert leaves the other list, and other messages, alone.
    let this = (CHAN_GENERAL.into(), MSG_1.into());
    let other = (CHAN_GENERAL.into(), "1".into());
    reducer.forget_alerts(AlertList::Activity, Some(&other));
    assert_eq!(reducer.activity().len(), 1);
    reducer.forget_alerts(AlertList::Activity, Some(&this));
    assert!(reducer.activity().is_empty());
    assert_eq!(reducer.notification_count(), 1);

    // MESSAGE_UPDATE records edit history.
    reducer.apply(
        "MESSAGE_UPDATE",
        &json!({"id": MSG_1, "channel_id": CHAN_GENERAL, "content": "edited hi", "edited_timestamp": "2026-12-28T12:01:00Z"}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    let post = workspace
        .room(CHAN_GENERAL)
        .expect("room")
        .message(MSG_1)
        .expect("post");
    assert_eq!(&*post.text, "edited hi");
    assert_eq!(post.history.len(), 1);

    // Reaction add / remove all.
    reducer.apply(
        "MESSAGE_REACTION_ADD",
        &json!({"channel_id": CHAN_GENERAL, "message_id": MSG_1, "user_id": OTHER_ID, "emoji": {"name": "👍"}}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert_eq!(
        workspace
            .room(CHAN_GENERAL)
            .expect("room")
            .message(MSG_1)
            .expect("post")
            .reactions
            .len(),
        1
    );
    reducer.apply(
        "MESSAGE_REACTION_REMOVE_ALL",
        &json!({"channel_id": CHAN_GENERAL, "message_id": MSG_1}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(
        workspace
            .room(CHAN_GENERAL)
            .expect("room")
            .message(MSG_1)
            .expect("post")
            .reactions
            .is_empty()
    );

    // MESSAGE_DELETE logs deletion instead of removing.
    let del_updates = reducer.apply(
        "MESSAGE_DELETE",
        &json!({"channel_id": CHAN_GENERAL, "id": MSG_1}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(
        del_updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::MessageDeleted { logged: true, .. }))
    );
    assert!(
        workspace
            .room(CHAN_GENERAL)
            .expect("room")
            .message(MSG_1)
            .expect("post")
            .deleted
    );

    // MESSAGE_ACK marks read and prunes notifications.
    reducer.apply(
        "MESSAGE_ACK",
        &json!({"channel_id": CHAN_GENERAL, "message_id": MSG_1}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert_eq!(workspace.room(CHAN_GENERAL).expect("room").unread, 0);
    assert_eq!(reducer.notification_count(), 0);

    // Interaction autocomplete and RECONNECTING.
    let inter = reducer.apply(
        "APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE",
        &json!({"nonce": "n1", "choices": [{"name": "Alpha", "value": "alpha"}]}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(inter.iter().any(|u| matches!(
        u,
        SessionUpdate::Interaction(InteractionUpdate::AutocompleteResponse { choices, .. })
            if choices.len() == 1
    )));
    let recon = reducer.apply(
        "RECONNECTING",
        &json!({"seconds": 5}),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(recon.contains(&SessionUpdate::Reconnecting { seconds: 5 }));
}

#[tokio::test(start_paused = true)]
async fn send_pacer_first_confirmation_nonce_reuse_and_challenge_stop() {
    let seen_nonces = Arc::new(Mutex::new(Vec::<String>::new()));
    let nonces_for_http = seen_nonces.clone();
    let http = FakeHttp::new(move |req, idx| {
        let body = req.json();
        if let Some(n) = body.get("nonce").and_then(Value::as_str) {
            nonces_for_http.lock().expect("lock").push(n.to_owned());
        }
        match idx {
            // First send: Uncertain network failure -> must record nonce & restore draft.
            0 => FakeReply::Err(TransportError::Timeout),
            // Second send (same text after >= 2 s): succeeds and must REUSE nonce.
            1 => FakeReply::Ok(
                200,
                post_json(MSG_1, CHAN_GENERAL, SELF_ID, "hello <@100000000000000002>").to_string(),
            ),
            // Third send: succeeds after pacing delay.
            2 => FakeReply::Ok(
                200,
                post_json(MSG_2, CHAN_GENERAL, SELF_ID, "second").to_string(),
            ),
            // Fourth send: captcha challenge -> MUST stop session immediately!
            _ => FakeReply::Ok(
                400,
                json!({"captcha_key": ["captcha-required"]}).to_string(),
            ),
        }
    });
    let sockets = FakeSockets::new();
    let session = test_session(http.clone(), sockets);

    let mut room = Room::new(Channel::new(CHAN_GENERAL, "general", RoomKind::Text));
    room.channel.guild_id = Some(GUILD_ID.into());
    let mut pipeline = aaacord_session::SendPipeline::new();
    let base: DateTime<Utc> = Utc::now();
    let clock = Arc::new(Mutex::new(base));
    let now_fn = || *clock.lock().expect("lock");

    // 1. First-send confirmation blocks before any HTTP call.
    let draft = QueuedSend {
        text: "hello <@100000000000000002>".into(),
        silent: true,
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", draft.clone(), now_fn, None)
        .await;
    assert!(matches!(
        outcome,
        SendOutcome::NeedsFirstConfirmation { .. }
    ));
    assert_eq!(http.calls(), 0);
    assert_eq!(room.draft, draft.text);

    // Confirm first send; verify allowed_mentions helper.
    pipeline.confirm_first_send();
    assert_eq!(
        outgoing_allowed_mentions(&draft.text),
        json!({"parse": ["users"], "replied_user": false})
    );

    // 2. First HTTP attempt fails with Timeout -> Uncertain, draft restored, nonce saved.
    let draft = QueuedSend {
        text: std::mem::take(&mut room.draft),
        silent: true,
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", draft, now_fn, None)
        .await;
    let first_nonce = match outcome {
        SendOutcome::Uncertain {
            nonce, restored, ..
        } => {
            assert!(restored);
            nonce
        }
        other => panic!("expected Uncertain, got {other:?}"),
    };
    assert_eq!(http.calls(), 1);
    assert_eq!(room.send_nonce.as_deref(), Some(&*first_nonce));

    // 3. Immediate retry (< 2 s) is blocked locally.
    let retry_too_soon = QueuedSend {
        text: std::mem::take(&mut room.draft),
        silent: true,
        nonce: room.send_nonce.take(),
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", retry_too_soon, now_fn, None)
        .await;
    assert!(matches!(outcome, SendOutcome::WaitBeforeRetry { .. }));
    assert_eq!(http.calls(), 1);

    // 4. Retry after 2 s reuses exact same nonce and succeeds!
    *clock.lock().expect("lock") = base + TimeDelta::seconds(3);
    let retry_ok = QueuedSend {
        text: std::mem::take(&mut room.draft),
        silent: true,
        nonce: room.send_nonce.take(),
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", retry_ok, now_fn, None)
        .await;
    assert!(matches!(outcome, SendOutcome::Sent(_)));
    assert_eq!(http.calls(), 2);
    {
        let nonces = seen_nonces.lock().expect("lock");
        assert_eq!(nonces[0], &*first_nonce);
        assert_eq!(nonces[1], &*first_nonce);
    }
    let req2 = http.requests()[1].json();
    assert_eq!(req2["flags"], json!(Post::FLAG_SILENT));
    assert_eq!(
        req2["allowed_mentions"],
        json!({"parse": ["users"], "replied_user": false})
    );

    // 5. Pacing delay: send another message 100ms later -> pacer sleeps 900ms.
    *clock.lock().expect("lock") = base + TimeDelta::milliseconds(3100);
    let t0 = tokio::time::Instant::now();
    let paced = QueuedSend {
        text: "second".into(),
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", paced, now_fn, None)
        .await;
    assert!(matches!(outcome, SendOutcome::Sent(_)));
    assert!(t0.elapsed() >= Duration::from_millis(890));

    // 6. Captcha challenge rejection stops the session immediately and restores the draft.
    *clock.lock().expect("lock") = base + TimeDelta::seconds(10);
    let challenged = QueuedSend {
        text: "after challenge".into(),
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", challenged, now_fn, None)
        .await;
    assert!(matches!(
        outcome,
        SendOutcome::SessionRejected {
            rejection: Rejection::Verification,
            restored: true,
            ..
        }
    ));
    assert!(session.ended());
    assert_eq!(session.rejection(), Some(Rejection::Verification));
    assert_eq!(room.draft, "after challenge");
    assert_eq!(http.calls(), 4);
}

#[tokio::test]
async fn presence_cooldown_and_voice_typing_block() {
    let http = FakeHttp::always_json(json!({}));
    let sockets = FakeSockets::new();
    let conn = sockets.add_connection();
    let guard = Arc::new(TransportGuard::injected(Transports::new(
        http.clone(),
        sockets,
    )));
    let mut controller = SessionController::new(guard, test_identity());
    let settings = Settings {
        report_typing: true,
        presence: UserStatus::Online,
        ..Settings::default()
    };
    let mut workspace = Workspace::new("", "");
    let mut layout = Layout::default();

    controller
        .connect(Secret::new("tok"), "Alice", Some(SELF_ID), &settings)
        .await
        .expect("connect");
    conn.push_hello();
    conn.push_json(json!({"op": 0, "s": 1, "t": "READY", "d": ready_payload()}));
    let mono = Instant::now();
    controller
        .next_event(&mut workspace, &mut layout, &settings, Utc::now(), mono)
        .await
        .expect("ready");
    let session = controller.session().expect("session").clone();

    // First presence change sends immediately.
    let first = controller
        .presence
        .apply(&session, UserStatus::Idle, &[], mono)
        .await
        .expect("presence idle");
    assert_eq!(first, PresenceAction::Send(UserStatus::Idle));

    // Second change within 15 s is deferred.
    let second = controller
        .presence
        .apply(
            &session,
            UserStatus::DoNotDisturb,
            &[],
            mono + Duration::from_secs(5),
        )
        .await
        .expect("presence dnd deferred");
    assert!(matches!(
        second,
        PresenceAction::Defer { status: UserStatus::DoNotDisturb, after } if after >= Duration::from_secs(9)
    ));

    // After 15 s cooldown it sends.
    let third = controller
        .presence
        .apply(
            &session,
            UserStatus::DoNotDisturb,
            &[],
            mono + PRESENCE_COOLDOWN,
        )
        .await
        .expect("presence dnd sent");
    assert_eq!(third, PresenceAction::Send(UserStatus::DoNotDisturb));

    // Typing guards:
    let mut text_room = workspace.room(CHAN_GENERAL).expect("text").clone();
    text_room.draft = "typing...".into();
    let mut voice_room = workspace.room(CHAN_VOICE).expect("voice").clone();
    voice_room.draft = "in voice chat".into();

    // Default settings keep report_typing off.
    let default_settings = Settings::default();
    assert!(!default_settings.report_typing);
    assert!(
        !controller
            .typing
            .send_if_allowed(&session, &default_settings, true, &text_room, true, mono)
            .await
            .expect("typing default off")
    );

    // Blocked before first-send confirmation.
    assert!(
        !controller
            .typing
            .send_if_allowed(&session, &settings, false, &text_room, true, mono)
            .await
            .expect("typing unconfirmed")
    );

    // NEVER sent in voice-channel text chats!
    assert!(
        !controller
            .typing
            .send_if_allowed(&session, &settings, true, &voice_room, true, mono)
            .await
            .expect("typing voice blocked")
    );

    // Blocked while Invisible.
    let invisible = Settings {
        presence: UserStatus::Invisible,
        ..settings.clone()
    };
    assert!(
        !controller
            .typing
            .send_if_allowed(&session, &invisible, true, &text_room, true, mono)
            .await
            .expect("typing invisible blocked")
    );

    let typing_calls = || {
        http.requests()
            .into_iter()
            .filter(|r| r.method == Method::Post && r.url.ends_with("/typing"))
            .count()
    };

    assert_eq!(typing_calls(), 0);

    // Allowed in text room once confirmed, focused, and enabled; throttled for 9 s.
    assert!(
        controller
            .typing
            .send_if_allowed(&session, &settings, true, &text_room, true, mono)
            .await
            .expect("typing allowed")
    );
    assert_eq!(typing_calls(), 1);
    assert!(
        !controller
            .typing
            .send_if_allowed(
                &session,
                &settings,
                true,
                &text_room,
                true,
                mono + Duration::from_secs(4)
            )
            .await
            .expect("typing throttled")
    );
    assert_eq!(typing_calls(), 1);

    // Clearing on send resets the throttle and removes the indicator.
    controller
        .reducer
        .typing
        .start(CHAN_GENERAL, SELF_ID, "Alice".into(), mono);
    controller
        .typing
        .clear_on_send(CHAN_GENERAL, SELF_ID, &mut controller.reducer.typing);
    assert!(controller.reducer.typing.line(CHAN_GENERAL, mono).is_none());
    assert!(
        controller
            .typing
            .send_if_allowed(
                &session,
                &settings,
                true,
                &text_room,
                true,
                mono + Duration::from_secs(1)
            )
            .await
            .expect("typing after clear")
    );
    assert_eq!(typing_calls(), 2);
    assert!(
        !controller
            .typing
            .send_if_allowed(
                &session,
                &settings,
                true,
                &text_room,
                true,
                mono + Duration::from_secs(1) + TYPING_THROTTLE - Duration::from_secs(1),
            )
            .await
            .expect("still throttled")
    );

    controller.disconnect().await;
}

#[tokio::test]
async fn clean_non_overlapping_account_switch() {
    let http = FakeHttp::always_json(json!({}));
    let sockets = FakeSockets::new();
    let conn1 = sockets.add_connection();
    let conn2 = sockets.add_connection();
    let guard = Arc::new(TransportGuard::injected(Transports::new(
        http,
        sockets.clone(),
    )));
    let mut controller = SessionController::new(guard, test_identity());
    let settings = Settings::default();
    let mut workspace = Workspace::new("", "");
    let mut layout = Layout::default();

    controller
        .connect(Secret::new("tok-1"), "Alice", Some(SELF_ID), &settings)
        .await
        .expect("connect 1");
    conn1.push_hello();
    conn1.push_json(json!({"op": 0, "s": 1, "t": "READY", "d": ready_payload()}));
    controller
        .next_event(
            &mut workspace,
            &mut layout,
            &settings,
            Utc::now(),
            Instant::now(),
        )
        .await
        .expect("ready 1");
    controller.sends.confirm_first_send();
    assert_eq!(controller.running_tasks(), 1);
    assert_eq!(controller.max_concurrent_tasks(), 1);

    // Switch to second account: first gateway task MUST finish before second starts.
    controller
        .switch_account(Secret::new("tok-2"), "Bob", Some(OTHER_ID), &settings)
        .await
        .expect("switch 2");
    assert_eq!(controller.switch_count(), 1);
    assert_eq!(controller.running_tasks(), 1);
    assert_eq!(controller.max_concurrent_tasks(), 1);
    assert!(controller.sends.needs_first_confirmation());

    let mut ready2 = ready_payload();
    ready2["user"]["id"] = json!(OTHER_ID);
    ready2["user"]["username"] = json!("bob");
    conn2.push_hello();
    conn2.push_json(json!({"op": 0, "s": 1, "t": "READY", "d": ready2}));
    controller
        .next_event(
            &mut workspace,
            &mut layout,
            &settings,
            Utc::now(),
            Instant::now(),
        )
        .await
        .expect("ready 2");
    assert_eq!(&**controller.reducer.directory.self_id(), OTHER_ID);
    assert_eq!(controller.max_concurrent_tasks(), 1);

    controller.disconnect().await;
    assert_eq!(controller.running_tasks(), 0);
    assert_eq!(controller.state(), ControllerState::Offline);
}

#[tokio::test]
async fn explicit_only_qr_start_and_cancel() {
    struct FakeQrRunner {
        started: Arc<AtomicBool>,
        updates: bool,
    }
    impl QrRunner for FakeQrRunner {
        fn run<'a>(
            &'a self,
            update: &'a (dyn Fn(RemoteAuthUpdate) + Send + Sync),
            mut cancel: watch::Receiver<bool>,
        ) -> BoxFuture<'a, Result<Secret, RemoteAuthError>> {
            self.started.store(true, Ordering::SeqCst);
            let emit = self.updates;
            Box::pin(async move {
                if emit {
                    update(RemoteAuthUpdate::WaitingForScan {
                        fingerprint: "fp123".into(),
                        url: "https://discord.com/ra/fp123".into(),
                    });
                    let _ = cancel.changed().await;
                    Err(RemoteAuthError {
                        stage: RemoteAuthStage::Canceled,
                        message: "canceled".into(),
                        rate_limited: false,
                        challenge: false,
                        retry_after: None,
                    })
                } else {
                    Err(RemoteAuthError {
                        stage: RemoteAuthStage::Failed,
                        message: "challenge".into(),
                        rate_limited: false,
                        challenge: true,
                        retry_after: None,
                    })
                }
            })
        }
    }

    let http = FakeHttp::always_json(json!({}));
    let sockets = FakeSockets::new();
    let guard = Arc::new(TransportGuard::injected(Transports::new(http, sockets)));
    let mut qr = RemoteAuthController::new(guard);
    let started = Arc::new(AtomicBool::new(false));
    assert!(!qr.is_active());
    assert_eq!(qr.started_count(), 0);
    assert!(!started.load(Ordering::SeqCst));

    // Explicit start with challenge stops cleanly.
    let challenge_runner = FakeQrRunner {
        started: started.clone(),
        updates: false,
    };
    let err = qr
        .start(&challenge_runner, &|_| {})
        .await
        .expect_err("challenge should fail");
    assert!(matches!(
        err,
        QrFlowError::Remote(RemoteAuthError {
            challenge: true,
            ..
        })
    ));
    assert!(started.load(Ordering::SeqCst));
    assert_eq!(qr.started_count(), 1);
    assert!(!qr.is_active());
    assert_eq!(qr.stage(), RemoteAuthStage::Failed);

    // Email auth error helper sanity (ensures AuthError type is wired).
    let _ = AuthError::default();
}

#[test]
fn accounts_read_late_do_not_undo_what_happened_meanwhile() {
    let row = |id: &str, key: &str| aaacord_net::accounts::StoredAccount {
        id: id.into(),
        name: format!("name-{id}"),
        handle: String::new(),
        avatar: String::new(),
        session_key: Secret::new(key),
    };
    let mut mgr = AccountsManager::new("unused.accounts").expect("explicit path");
    // Signed in again as 2, newly as 3 and signed out of 4 while the file was being read.
    for id in ["3", "2"] {
        mgr.upsert(AccountSlot::new(
            id,
            "new",
            "",
            "",
            Some(Secret::new("fresh")),
        ));
    }
    mgr.clear_key("4", "Signed out");
    mgr.merge_loaded(vec![row("1", "a"), row("2", "stale"), row("4", "d")]);
    let slots: Vec<(&str, &str)> = mgr
        .slots
        .iter()
        .map(|s| (&*s.id, s.session_key.as_ref().map_or("", |k| k.expose())))
        .collect();
    assert_eq!(slots, [("1", "a"), ("2", "fresh"), ("3", "fresh")]);
}

#[test]
fn accounts_manager_requires_explicit_path_and_tracks_drafts() {
    assert!(AccountsManager::new("").is_err());
    let mut mgr =
        AccountsManager::new("C:\\nonexistent\\test-only.accounts").expect("explicit path");
    assert_eq!(mgr.slots.len(), 0);

    let mut slot = AccountSlot::new(SELF_ID, "Alice", "alice", "", Some(Secret::new("tok")));
    let mut ws = Workspace::new(SELF_ID, "Alice");
    ws.put_group(aaacord_state::workspace::Group::new(GUILD_ID, "Guild"));
    ws.add_channel(
        GUILD_ID,
        Channel::new(CHAN_GENERAL, "general", RoomKind::Text),
    );
    ws.room_mut(CHAN_GENERAL).expect("room").draft = "unsent".into();

    slot.keep_drafts(&ws);
    ws.room_mut(CHAN_GENERAL).expect("room").draft.clear();
    slot.restore_drafts(&mut ws);
    assert_eq!(ws.room(CHAN_GENERAL).expect("room").draft, "unsent");

    mgr.upsert(slot);
    assert!(should_clear_session_key(
        Some(Rejection::SessionExpired),
        None
    ));
    assert!(should_clear_session_key(
        None,
        Some(GatewayError::Closed(4004))
    ));
    assert!(!should_clear_session_key(
        None,
        Some(GatewayError::Closed(1006))
    ));
    mgr.clear_key(SELF_ID, "expired");
    assert!(mgr.find(SELF_ID).expect("slot").session_key.is_none());
}

#[tokio::test]
async fn actions_history_bookmarks_friends_threads_and_servers() {
    let http = FakeHttp::new(|req, _| {
        let path = req.url.as_str();
        if path.contains("/messages?limit=") {
            FakeReply::Ok(
                200,
                json!([
                    post_json(MSG_2, CHAN_GENERAL, OTHER_ID, "newer"),
                    post_json(MSG_1, CHAN_GENERAL, OTHER_ID, "older")
                ])
                .to_string(),
            )
        } else if path.contains("/relationships") && req.method == Method::Get {
            FakeReply::Ok(200, json!([{"id": OTHER_ID, "type": 1, "user": {"id": OTHER_ID, "username": "bob", "global_name": "Bob"}}]).to_string())
        } else if path.contains("/threads/active") {
            FakeReply::Ok(200, json!({"threads": [{"id": THREAD_ID, "type": 11, "name": "t1", "parent_id": CHAN_GENERAL, "guild_id": GUILD_ID, "thread_metadata": {"archived": false, "locked": false}}]}).to_string())
        } else if path.ends_with("/guilds") && req.method == Method::Post {
            FakeReply::Ok(
                200,
                json!({"id": GUILD_ID, "name": "New Guild"}).to_string(),
            )
        } else if path.contains("/settings-proto/2") {
            FakeReply::Ok(200, json!({"settings": ""}).to_string())
        } else if path.contains("/messages/pins") && req.method == Method::Get {
            FakeReply::Ok(200, json!({"items": [], "has_more": false}).to_string())
        } else {
            FakeReply::Ok(200, json!({}).to_string())
        }
    });
    let session = test_session(http, FakeSockets::new());
    let mut room = Room::new(Channel::new(CHAN_GENERAL, "general", RoomKind::Text));
    let hist = actions::load_history(&session, &mut room, false)
        .await
        .expect("history");
    assert_eq!(hist.loaded, 2);
    assert!(hist.end_reached);
    assert_eq!(&*room.messages[0].id, MSG_1);
    assert_eq!(&*room.messages[1].id, MSG_2);

    let mut layout = Layout::default();
    assert!(actions::toggle_bookmark(&mut layout, CHAN_GENERAL, MSG_1));
    assert_eq!(actions::bookmarks(&layout).len(), 1);
    assert!(!actions::toggle_bookmark(&mut layout, CHAN_GENERAL, MSG_1));
    assert!(actions::bookmarks(&layout).is_empty());

    let friends = actions::load_friends(&session, &aaacord_directory::UserCache::default())
        .await
        .expect("friends");
    assert_eq!(friends.len(), 1);

    let threads = actions::load_active_threads(&session, GUILD_ID)
        .await
        .expect("threads");
    assert_eq!(threads.len(), 1);

    let pins = actions::load_pins(&session, CHAN_GENERAL, None)
        .await
        .expect("pins");
    assert!(pins.items.is_empty());

    let guild = actions::create_server(&session, "New Guild")
        .await
        .expect("create server");
    assert_eq!(guild["id"], json!(GUILD_ID));

    let favs = actions::load_frecency_settings(&session)
        .await
        .expect("favs");
    assert!(favs.is_empty());

    let mut ws = Workspace::new(SELF_ID, "Alice");
    ws.put_group(aaacord_state::workspace::Group::new(GUILD_ID, "Guild"));
    ws.add_channel(GUILD_ID, room.channel.clone());
    assert_eq!(
        ack_channel(
            &mut ws,
            &mut layout,
            &mut aaacord_directory::Directory::new(SELF_ID),
            CHAN_GENERAL,
            true,
            true
        ),
        None
    );
    ws.room_mut(CHAN_GENERAL).expect("room").channel.last_id = Some(MSG_2.into());
    let mut dir = aaacord_directory::Directory::new(SELF_ID);
    assert_eq!(
        ack_channel(&mut ws, &mut layout, &mut dir, CHAN_GENERAL, true, true),
        Some(MSG_2.into())
    );
    assert_eq!(
        dir.read_state(CHAN_GENERAL)
            .expect("read state")
            .last_message_id
            .as_ref(),
        MSG_2
    );
}

#[tokio::test]
async fn edit_delete_and_react_mutations_and_rejection_stop() {
    let http = FakeHttp::new(|req, _| match (req.method, req.url.as_str()) {
        (Method::Patch, url)
            if url.ends_with(&format!("/channels/{CHAN_GENERAL}/messages/{MSG_1}")) =>
        {
            FakeReply::Ok(
                200,
                post_json(MSG_1, CHAN_GENERAL, SELF_ID, "edited body").to_string(),
            )
        }
        (Method::Delete, url)
            if url.ends_with(&format!("/channels/{CHAN_GENERAL}/messages/{MSG_1}")) =>
        {
            FakeReply::Ok(204, String::new())
        }
        (Method::Put | Method::Delete, url) if url.contains("/reactions/") => {
            FakeReply::Ok(204, String::new())
        }
        _ => FakeReply::Ok(
            400,
            json!({"captcha_key": ["captcha-required"]}).to_string(),
        ),
    });
    let session = test_session(http.clone(), FakeSockets::new());
    let pipeline = aaacord_session::SendPipeline::new();

    // edit_message
    let edited = pipeline
        .edit_message(&session, CHAN_GENERAL, MSG_1, "edited body")
        .await;
    assert!(matches!(edited, MutationOutcome::Ok(ref p) if &*p.text == "edited body"));
    let req0 = &http.requests()[0];
    assert_eq!(req0.method, Method::Patch);
    assert_eq!(req0.json()["content"], json!("edited body"));
    assert_eq!(
        req0.json()["allowed_mentions"],
        json!({"parse": [], "replied_user": false})
    );

    // delete_message
    let deleted = pipeline.delete_message(&session, CHAN_GENERAL, MSG_1).await;
    assert_eq!(deleted, MutationOutcome::Ok(()));
    assert_eq!(http.requests()[1].method, Method::Delete);

    // set_reaction: Unicode add & remove
    let unicode = Reaction {
        name: "👍".into(),
        id: None,
        animated: false,
        count: 1,
        mine: false,
    };
    assert_eq!(
        pipeline
            .set_reaction(&session, CHAN_GENERAL, MSG_1, &unicode, true)
            .await,
        MutationOutcome::Ok(())
    );
    assert_eq!(
        pipeline
            .set_reaction(&session, CHAN_GENERAL, MSG_1, &unicode, false)
            .await,
        MutationOutcome::Ok(())
    );
    let r_u_add = &http.requests()[2];
    let r_u_del = &http.requests()[3];
    assert_eq!(r_u_add.method, Method::Put);
    assert!(
        r_u_add.url.ends_with("/reactions/%F0%9F%91%8D/@me"),
        "unexpected unicode reaction url: {}",
        r_u_add.url
    );
    assert_eq!(r_u_del.method, Method::Delete);
    assert!(r_u_del.url.ends_with("/reactions/%F0%9F%91%8D/@me"));

    // set_reaction: Custom add & remove
    let custom = Reaction {
        name: "wave".into(),
        id: Some("800000000000000001".into()),
        animated: false,
        count: 1,
        mine: false,
    };
    assert_eq!(
        pipeline
            .set_reaction(&session, CHAN_GENERAL, MSG_1, &custom, true)
            .await,
        MutationOutcome::Ok(())
    );
    assert_eq!(
        pipeline
            .set_reaction(&session, CHAN_GENERAL, MSG_1, &custom, false)
            .await,
        MutationOutcome::Ok(())
    );
    let r_c_add = &http.requests()[4];
    let r_c_del = &http.requests()[5];
    assert_eq!(r_c_add.method, Method::Put);
    assert!(
        r_c_add
            .url
            .ends_with("/reactions/wave%3A800000000000000001/@me"),
        "unexpected custom reaction url: {}",
        r_c_add.url
    );
    assert_eq!(r_c_del.method, Method::Delete);
    assert!(
        r_c_del
            .url
            .ends_with("/reactions/wave%3A800000000000000001/@me")
    );

    // Rejection stops the session cleanly for edit_message.
    let reject_http = FakeHttp::new(|_, _| {
        FakeReply::Ok(
            400,
            json!({"captcha_key": ["captcha-required"]}).to_string(),
        )
    });
    let reject_session = test_session(reject_http, FakeSockets::new());
    let outcome = pipeline
        .edit_message(&reject_session, CHAN_GENERAL, MSG_1, "nope")
        .await;
    assert!(matches!(
        outcome,
        MutationOutcome::SessionRejected {
            rejection: Rejection::Verification,
            ..
        }
    ));
    assert!(reject_session.ended());

    // Rejection stops the session cleanly for delete_message.
    let reject_http_del = FakeHttp::new(|_, _| {
        FakeReply::Ok(
            400,
            json!({"captcha_key": ["captcha-required"]}).to_string(),
        )
    });
    let reject_session_del = test_session(reject_http_del, FakeSockets::new());
    let outcome = pipeline
        .delete_message(&reject_session_del, CHAN_GENERAL, MSG_1)
        .await;
    assert!(matches!(
        outcome,
        MutationOutcome::SessionRejected {
            rejection: Rejection::Verification,
            ..
        }
    ));
    assert!(reject_session_del.ended());

    // Rejection stops the session cleanly for set_reaction.
    let reject_http_react = FakeHttp::new(|_, _| {
        FakeReply::Ok(
            400,
            json!({"captcha_key": ["captcha-required"]}).to_string(),
        )
    });
    let reject_session_react = test_session(reject_http_react, FakeSockets::new());
    let outcome = pipeline
        .set_reaction(&reject_session_react, CHAN_GENERAL, MSG_1, &unicode, true)
        .await;
    assert!(matches!(
        outcome,
        MutationOutcome::SessionRejected {
            rejection: Rejection::Verification,
            ..
        }
    ));
    assert!(reject_session_react.ended());
}

#[tokio::test]
async fn block_user_valid_invalid_and_rejection() {
    let http = FakeHttp::always_json(json!({}));
    let session = test_session(http.clone(), FakeSockets::new());

    // Valid ID sends PUT users/@me/relationships/{id} with {"type": 2}.
    actions::block_user(&session, OTHER_ID)
        .await
        .expect("block valid user");
    assert_eq!(http.calls(), 1);
    let req = &http.requests()[0];
    assert_eq!(req.method, Method::Put);
    assert!(
        req.url
            .ends_with(&format!("/users/@me/relationships/{OTHER_ID}")),
        "unexpected block url: {}",
        req.url
    );
    assert_eq!(req.json(), json!({"type": 2}));

    // Invalid IDs return Error::Invalid and send NOTHING.
    for bad in ["", "not-a-snowflake", "123456789012345678901", "../@me"] {
        let err = actions::block_user(&session, bad)
            .await
            .expect_err("invalid user id must fail");
        assert!(matches!(err, aaacord_net::error::Error::Invalid(_)));
    }
    assert_eq!(http.calls(), 1);

    // Session rejection closes the session cleanly.
    let reject_http = FakeHttp::new(|_, _| {
        FakeReply::Ok(
            400,
            json!({"captcha_key": ["captcha-required"]}).to_string(),
        )
    });
    let reject_session = test_session(reject_http, FakeSockets::new());
    let err = actions::block_user(&reject_session, OTHER_ID)
        .await
        .expect_err("challenge must fail");
    assert!(matches!(
        err,
        aaacord_net::error::Error::SessionRejected(Rejection::Verification)
    ));
    assert!(reject_session.ended());
}

struct TempFile {
    path: std::path::PathBuf,
}

impl TempFile {
    fn new(tag: &str, bytes: &[u8]) -> Self {
        let pid = std::process::id();
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .expect("clock")
            .as_nanos();
        let path = std::env::temp_dir().join(format!("aaacord-session-{tag}-{pid}-{nanos}.txt"));
        std::fs::write(&path, bytes).expect("write temp file");
        Self { path }
    }
}

impl Drop for TempFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

#[tokio::test(start_paused = true)]
async fn convert_upload_disk_file_and_modified_file_rejection() {
    let initial = b"hello from disk";
    let temp = TempFile::new("upload", initial);
    let meta = std::fs::metadata(&temp.path).expect("metadata");
    let modified = meta.modified().expect("modified");

    let state_upload = Upload {
        name: "note.txt".into(),
        description: "synthetic note".into(),
        spoiler: true,
        size: meta.len(),
        source: UploadSource::File {
            path: temp.path.clone(),
            modified: Some(modified),
        },
    };

    let converted = convert_upload(&state_upload).expect("convert_upload");
    assert_eq!(converted.name(), "SPOILER_note.txt");
    assert_eq!(converted.size(), initial.len() as u64);
    assert_eq!(converted.description, "synthetic note");
    assert!(converted.spoiler);

    let http = FakeHttp::new(|_, _| {
        FakeReply::Ok(
            200,
            post_json(MSG_1, CHAN_GENERAL, SELF_ID, "with file").to_string(),
        )
    });
    let session = test_session(http.clone(), FakeSockets::new());
    let mut room = Room::new(Channel::new(CHAN_GENERAL, "general", RoomKind::Text));
    let mut pipeline = aaacord_session::SendPipeline::new();
    pipeline.confirm_first_send();
    let base = Utc::now();

    // Send succeeds with disk bytes in multipart upload.
    let draft_ok = QueuedSend {
        text: "with file".into(),
        uploads: vec![state_upload.clone()],
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", draft_ok, || base, None)
        .await;
    assert!(matches!(outcome, SendOutcome::Sent(_)));
    assert_eq!(http.calls(), 1);
    let req = &http.requests()[0];
    assert_eq!(req.parts.len(), 2);
    let payload: Value = serde_json::from_slice(&req.parts[0].data).expect("payload_json");
    assert_eq!(
        payload["attachments"][0]["filename"],
        json!("SPOILER_note.txt")
    );
    assert_eq!(
        payload["attachments"][0]["description"],
        json!("synthetic note")
    );
    assert_eq!(req.parts[1].name, "files[0]");
    assert_eq!(req.parts[1].file_name.as_deref(), Some("SPOILER_note.txt"));
    assert_eq!(req.parts[1].data, initial);

    // Modify file on disk (different length ensures instant detection).
    std::fs::write(&temp.path, b"modified content that is longer").expect("modify temp file");

    let later = base + TimeDelta::seconds(5);
    let draft_changed = QueuedSend {
        text: "should reject".into(),
        uploads: vec![state_upload],
        ..Default::default()
    };
    let outcome = pipeline
        .send_queued(&session, &mut room, "Alice", draft_changed, || later, None)
        .await;
    assert!(matches!(
        outcome,
        SendOutcome::Invalid { restored: true, .. }
    ));
    assert_eq!(http.calls(), 1, "modified file must not be sent");
    assert_eq!(room.draft, "should reject");

    // Same size but mismatched recorded modification time must also be rejected.
    std::fs::write(&temp.path, initial).expect("restore initial size");
    let stale_upload = Upload {
        name: "note.txt".into(),
        description: "synthetic note".into(),
        spoiler: false,
        size: initial.len() as u64,
        source: UploadSource::File {
            path: temp.path.clone(),
            modified: Some(modified - Duration::from_secs(10)),
        },
    };
    assert!(matches!(
        convert_upload(&stale_upload),
        Err(aaacord_net::error::Error::Invalid(
            "An attachment changed. Remove it and select it again."
        ))
    ));
}

#[tokio::test]
async fn roster_scheduler_two_step_release_and_renew_retry() {
    let http = FakeHttp::always_json(json!({}));
    let sockets = FakeSockets::new();
    let conn = sockets.add_connection();
    let guard = Arc::new(TransportGuard::injected(Transports::new(http, sockets)));
    let mut controller = SessionController::new(guard, test_identity());
    let settings = Settings::default();
    let mut workspace = Workspace::new("", "");
    let mut layout = Layout::default();

    controller
        .connect(Secret::new("tok"), "Alice", Some(SELF_ID), &settings)
        .await
        .expect("connect");
    conn.push_hello();
    conn.push_json(json!({"op": 0, "s": 1, "t": "READY", "d": ready_payload()}));
    let mono = Instant::now();
    controller
        .next_event(&mut workspace, &mut layout, &settings, Utc::now(), mono)
        .await
        .expect("ready");

    let dir_instance = controller
        .reducer
        .directory
        .guild(GUILD_ID)
        .expect("guild dir")
        .instance();
    let list_id = controller
        .reducer
        .directory
        .guild(GUILD_ID)
        .expect("guild dir")
        .member_list_id(CHAN_GENERAL);
    let session = controller.session().expect("session").clone();

    // Initial subscription.
    controller.roster.show(
        &mut controller.reducer.members,
        GUILD_ID,
        CHAN_GENERAL,
        false,
        list_id.as_deref(),
        dir_instance,
        0,
        30,
        mono,
    );
    let due1 = controller.roster.pending_due().expect("initial due");
    assert!(
        controller
            .roster
            .flush_due(&session, &mut controller.reducer.members, due1)
            .await
            .expect("initial flush")
    );
    let before = conn
        .outbound_frames()
        .into_iter()
        .filter(|v| v.get("op").and_then(Value::as_i64) == Some(37))
        .count();
    assert_eq!(before, 1);

    // Trigger timeout -> panel enters failed state.
    controller
        .roster
        .update_timeout(&controller.reducer.members, true, due1);
    let timeout_due = controller.roster.timeout_due().expect("timeout due");
    assert!(
        controller
            .roster
            .check_timeout(&mut controller.reducer.members, timeout_due)
    );
    assert!(controller.reducer.members.failed());

    // Retry must send two op 37 frames: release (typing: false) then renew (typing: true).
    controller.roster.retry(
        &mut controller.reducer.members,
        due1 + Duration::from_secs(1),
    );
    let due2 = controller.roster.pending_due().expect("retry due");
    assert!(
        controller
            .roster
            .flush_due(&session, &mut controller.reducer.members, due2)
            .await
            .expect("retry flush")
    );

    let op37s: Vec<Value> = conn
        .outbound_frames()
        .into_iter()
        .filter(|v| v.get("op").and_then(Value::as_i64) == Some(37))
        .collect();
    assert_eq!(op37s.len(), 3, "expected initial + release + renew op 37");

    let release_sub = &op37s[1]["d"]["subscriptions"][GUILD_ID];
    assert_eq!(release_sub["typing"], json!(false));
    assert_eq!(release_sub["activities"], json!(false));
    assert_eq!(release_sub["threads"], json!(false));
    assert_eq!(release_sub["channels"], json!({}));
    assert_eq!(release_sub["thread_member_lists"], json!([]));

    let renew_sub = &op37s[2]["d"]["subscriptions"][GUILD_ID];
    assert_eq!(renew_sub["typing"], json!(true));
    assert_eq!(renew_sub["activities"], json!(true));
    assert_eq!(renew_sub["threads"], json!(true));
    assert!(renew_sub["channels"].get(CHAN_GENERAL).is_some());

    assert!(!controller.reducer.members.failed());
    assert_eq!(
        controller
            .reducer
            .members
            .acknowledged()
            .map(|s| &*s.channel),
        Some(CHAN_GENERAL)
    );
    assert_eq!(
        controller.reducer.members.subscribed().map(|s| &*s.channel),
        Some(CHAN_GENERAL)
    );

    controller.disconnect().await;
}

// --- Minimal pure-Rust RFC 8017 RSA-OAEP-SHA256 helper for offline NetQrRunner test ---

mod qr_crypto_test_helper {
    const B64_STD: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    const B64_URL: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";

    pub fn b64_encode(bytes: &[u8], table: &[u8; 64], pad: bool) -> String {
        let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
        for chunk in bytes.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = u32::from(chunk.get(1).copied().unwrap_or(0));
            let b2 = u32::from(chunk.get(2).copied().unwrap_or(0));
            let n = (b0 << 16) | (b1 << 8) | b2;
            out.push(table[((n >> 18) & 63) as usize] as char);
            out.push(table[((n >> 12) & 63) as usize] as char);
            if chunk.len() > 1 {
                out.push(table[((n >> 6) & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
            if chunk.len() > 2 {
                out.push(table[(n & 63) as usize] as char);
            } else if pad {
                out.push('=');
            }
        }
        out
    }

    pub fn b64_encode_std(bytes: &[u8]) -> String {
        b64_encode(bytes, B64_STD, true)
    }

    pub fn b64_encode_url_no_pad(bytes: &[u8]) -> String {
        b64_encode(bytes, B64_URL, false)
    }

    pub fn b64_decode_std(input: &str) -> Vec<u8> {
        let val = |c: u8| -> Option<u32> {
            match c {
                b'A'..=b'Z' => Some(u32::from(c - b'A')),
                b'a'..=b'z' => Some(u32::from(c - b'a' + 26)),
                b'0'..=b'9' => Some(u32::from(c - b'0' + 52)),
                b'+' => Some(62),
                b'/' => Some(63),
                _ => None,
            }
        };
        let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
        let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
        for chunk in bytes.chunks(4) {
            let v0 = val(chunk[0]).expect("b64");
            let v1 = val(chunk[1]).expect("b64");
            out.push(((v0 << 2) | (v1 >> 4)) as u8);
            if chunk.len() > 2 && chunk[2] != b'=' {
                let v2 = val(chunk[2]).expect("b64");
                out.push((((v1 & 0x0f) << 4) | (v2 >> 2)) as u8);
                if chunk.len() > 3 && chunk[3] != b'=' {
                    let v3 = val(chunk[3]).expect("b64");
                    out.push((((v2 & 0x03) << 6) | v3) as u8);
                }
            }
        }
        out
    }

    pub fn sha256(data: &[u8]) -> [u8; 32] {
        const K: [u32; 64] = [
            0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4,
            0xab1c5ed5, 0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe,
            0x9bdc06a7, 0xc19bf174, 0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f,
            0x4a7484aa, 0x5cb0a9dc, 0x76f988da, 0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7,
            0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967, 0x27b70a85, 0x2e1b2138, 0x4d2c6dfc,
            0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85, 0xa2bfe8a1, 0xa81a664b,
            0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070, 0x19a4c116,
            0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
            0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7,
            0xc67178f2,
        ];
        let mut h: [u32; 8] = [
            0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
            0x5be0cd19,
        ];
        let mut buf = data.to_vec();
        let bit_len = (data.len() as u64) * 8;
        buf.push(0x80);
        while (buf.len() % 64) != 56 {
            buf.push(0);
        }
        buf.extend_from_slice(&bit_len.to_be_bytes());
        for block in buf.as_chunks::<64>().0 {
            let mut w = [0u32; 64];
            for i in 0..16 {
                w[i] = u32::from_be_bytes([
                    block[4 * i],
                    block[4 * i + 1],
                    block[4 * i + 2],
                    block[4 * i + 3],
                ]);
            }
            for i in 16..64 {
                let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
                let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
                w[i] = w[i - 16]
                    .wrapping_add(s0)
                    .wrapping_add(w[i - 7])
                    .wrapping_add(s1);
            }
            let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
            for i in 0..64 {
                let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
                let ch = (e & f) ^ ((!e) & g);
                let t1 = hh
                    .wrapping_add(s1)
                    .wrapping_add(ch)
                    .wrapping_add(K[i])
                    .wrapping_add(w[i]);
                let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
                let maj = (a & b) ^ (a & c) ^ (b & c);
                let t2 = s0.wrapping_add(maj);
                hh = g;
                g = f;
                f = e;
                e = d.wrapping_add(t1);
                d = c;
                c = b;
                b = a;
                a = t1.wrapping_add(t2);
            }
            h[0] = h[0].wrapping_add(a);
            h[1] = h[1].wrapping_add(b);
            h[2] = h[2].wrapping_add(c);
            h[3] = h[3].wrapping_add(d);
            h[4] = h[4].wrapping_add(e);
            h[5] = h[5].wrapping_add(f);
            h[6] = h[6].wrapping_add(g);
            h[7] = h[7].wrapping_add(hh);
        }
        let mut out = [0u8; 32];
        for (i, word) in h.iter().enumerate() {
            out[4 * i..4 * i + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    fn mgf1_sha256(seed: &[u8], len: usize) -> Vec<u8> {
        let mut out = Vec::with_capacity(len + 32);
        let mut counter = 0u32;
        while out.len() < len {
            let mut input = Vec::with_capacity(seed.len() + 4);
            input.extend_from_slice(seed);
            input.extend_from_slice(&counter.to_be_bytes());
            out.extend_from_slice(&sha256(&input));
            counter += 1;
        }
        out.truncate(len);
        out
    }

    fn read_der_tlv(data: &[u8], expected_tag: u8) -> (&[u8], &[u8]) {
        assert_eq!(data[0], expected_tag, "unexpected DER tag");
        let len_byte = data[1];
        let (len, start) = if len_byte < 0x80 {
            (len_byte as usize, 2)
        } else {
            let n = (len_byte & 0x7f) as usize;
            let mut len = 0usize;
            for &b in &data[2..2 + n] {
                len = (len << 8) | b as usize;
            }
            (len, 2 + n)
        };
        (&data[start..start + len], &data[start + len..])
    }

    /// Parses DER-encoded SPKI RSA public key into (modulus_be, exponent_be).
    pub fn parse_spki_rsa(der: &[u8]) -> (Vec<u8>, Vec<u8>) {
        let (spki_body, _) = read_der_tlv(der, 0x30);
        let (_alg, rest) = read_der_tlv(spki_body, 0x30);
        let (bit_string, _) = read_der_tlv(rest, 0x03);
        assert_eq!(bit_string[0], 0);
        let (rsa_pub, _) = read_der_tlv(&bit_string[1..], 0x30);
        let (mut n, rest) = read_der_tlv(rsa_pub, 0x02);
        let (mut e, _) = read_der_tlv(rest, 0x02);
        while n.len() > 1 && n[0] == 0 {
            n = &n[1..];
        }
        while e.len() > 1 && e[0] == 0 {
            e = &e[1..];
        }
        (n.to_vec(), e.to_vec())
    }

    // Little-endian u64-limb modular arithmetic for RSA public exponent encryption.
    fn from_be(bytes: &[u8], limbs: usize) -> Vec<u64> {
        let mut out = vec![0u64; limbs];
        for (i, &b) in bytes.iter().rev().enumerate() {
            let limb = i / 8;
            let shift = (i % 8) * 8;
            if limb < limbs {
                out[limb] |= u64::from(b) << shift;
            }
        }
        out
    }

    fn to_be(val: &[u64], len: usize) -> Vec<u8> {
        let mut out = vec![0u8; len];
        for (i, slot) in out.iter_mut().rev().enumerate() {
            let limb = i / 8;
            let shift = (i % 8) * 8;
            if limb < val.len() {
                *slot = ((val[limb] >> shift) & 0xff) as u8;
            }
        }
        out
    }

    fn ge(a: &[u64], b: &[u64]) -> bool {
        for i in (0..a.len()).rev() {
            if a[i] != b[i] {
                return a[i] > b[i];
            }
        }
        true
    }

    fn sub_in_place(a: &mut [u64], b: &[u64]) {
        let mut borrow = 0i128;
        for i in 0..a.len() {
            let diff = i128::from(a[i]) - i128::from(b[i]) - borrow;
            if diff < 0 {
                a[i] = (diff + (1i128 << 64)) as u64;
                borrow = 1;
            } else {
                a[i] = diff as u64;
                borrow = 0;
            }
        }
    }

    fn add_mod(a: &[u64], b: &[u64], m: &[u64]) -> Vec<u64> {
        let n = m.len();
        let mut out = vec![0u64; n];
        let mut carry = 0u128;
        for i in 0..n {
            let sum = u128::from(a[i]) + u128::from(b[i]) + carry;
            out[i] = sum as u64;
            carry = sum >> 64;
        }
        if carry != 0 || ge(&out, m) {
            sub_in_place(&mut out, m);
        }
        out
    }

    fn mul_mod(a: &[u64], b: &[u64], m: &[u64]) -> Vec<u64> {
        let n = m.len();
        let mut res = vec![0u64; n];
        let mut cur = a.to_vec();
        for &word in b {
            for bit in 0..64 {
                if ((word >> bit) & 1) == 1 {
                    res = add_mod(&res, &cur, m);
                }
                let shifted = add_mod(&cur, &cur, m);
                cur = shifted;
            }
        }
        res
    }

    pub fn oaep_sha256_encrypt(n_bytes: &[u8], e_bytes: &[u8], msg: &[u8]) -> String {
        let k = n_bytes.len();
        let h_len = 32usize;
        let l_hash = sha256(b"");
        let ps_len = k - msg.len() - 2 * h_len - 2;
        let mut db = Vec::with_capacity(k - h_len - 1);
        db.extend_from_slice(&l_hash);
        db.resize(h_len + ps_len, 0);
        db.push(0x01);
        db.extend_from_slice(msg);

        let seed = [0x42u8; 32];
        let db_mask = mgf1_sha256(&seed, db.len());
        let masked_db: Vec<u8> = db.iter().zip(db_mask.iter()).map(|(a, b)| a ^ b).collect();
        let seed_mask = mgf1_sha256(&masked_db, h_len);
        let masked_seed: Vec<u8> = seed
            .iter()
            .zip(seed_mask.iter())
            .map(|(a, b)| a ^ b)
            .collect();

        let mut em = Vec::with_capacity(k);
        em.push(0x00);
        em.extend_from_slice(&masked_seed);
        em.extend_from_slice(&masked_db);

        let limbs = k.div_ceil(8);
        let modulus = from_be(n_bytes, limbs);
        let mut base = from_be(&em, limbs);
        let mut acc = vec![0u64; limbs];
        acc[0] = 1;
        for &byte in e_bytes.iter().rev() {
            for bit in 0..8 {
                if ((byte >> bit) & 1) == 1 {
                    acc = mul_mod(&acc, &base, &modulus);
                }
                base = mul_mod(&base, &base, &modulus);
            }
        }
        b64_encode_std(&to_be(&acc, k))
    }
}

struct NotifySender {
    tx: mpsc::UnboundedSender<Value>,
}

impl SocketSender for NotifySender {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        if let Frame::Text(text) = frame
            && let Ok(val) = serde_json::from_str::<Value>(&text)
        {
            let _ = self.tx.send(val);
        }
        Box::pin(async { Ok(()) })
    }
}

type NotifyQueue = VecDeque<(mpsc::UnboundedReceiver<Frame>, mpsc::UnboundedSender<Value>)>;
type RsaPublicParts = (Vec<u8>, Vec<u8>);

#[derive(Clone)]
struct NotifySockets {
    queue: Arc<Mutex<NotifyQueue>>,
    connects: Arc<AtomicUsize>,
}

impl NotifySockets {
    fn new() -> Self {
        Self {
            queue: Arc::default(),
            connects: Arc::new(AtomicUsize::new(0)),
        }
    }

    fn add(&self) -> (mpsc::UnboundedSender<Frame>, mpsc::UnboundedReceiver<Value>) {
        let (in_tx, in_rx) = mpsc::unbounded_channel();
        let (out_tx, out_rx) = mpsc::unbounded_channel();
        self.queue.lock().expect("lock").push_back((in_rx, out_tx));
        (in_tx, out_rx)
    }
}

impl SocketTransport for NotifySockets {
    fn connect<'a>(
        &'a self,
        _url: &'a str,
        _headers: Headers,
        _max_message: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        self.connects.fetch_add(1, Ordering::SeqCst);
        let next = self.queue.lock().expect("lock").pop_front();
        Box::pin(async move {
            let (in_rx, out_tx) = next.ok_or(TransportError::Connect)?;
            Ok(Socket {
                sender: Box::new(NotifySender { tx: out_tx }),
                receiver: Box::new(FakeReceiver { rx: in_rx }),
            })
        })
    }
}

#[tokio::test]
async fn net_qr_runner_explicit_start_scan_approve_cancel_and_offline_guard() {
    // 1. Offline mode: NetQrRunner refuses both direct run() and controller start().
    let offline_guard = Arc::new(TransportGuard::offline());
    let offline_runner = NetQrRunner::new(
        offline_guard.clone(),
        test_identity(),
        Arc::new(Cooldowns::new()),
    );
    let (_tx, rx) = watch::channel(false);
    let err = offline_runner
        .run(&|_| {}, rx)
        .await
        .expect_err("offline direct run must fail");
    assert_eq!(err.stage, RemoteAuthStage::Failed);
    assert_eq!(offline_guard.refused_attempts(), 1);
    assert!(!offline_guard.real_attempted());

    let mut offline_ctrl = RemoteAuthController::new(offline_guard.clone());
    let err = offline_ctrl
        .start(&offline_runner, &|_| {})
        .await
        .expect_err("offline controller start must fail");
    assert!(matches!(
        err,
        QrFlowError::Offline(TransportGuardError::OfflineRefused)
    ));
    assert_eq!(offline_ctrl.started_count(), 0);
    assert_eq!(offline_guard.refused_attempts(), 2);
    assert!(!offline_guard.real_attempted());

    // 2. Full flow: explicit start only -> Connecting -> WaitingForScan -> Scanned -> Approved -> token.
    let key_slot: Arc<Mutex<Option<RsaPublicParts>>> = Arc::default();
    let key_for_http = key_slot.clone();
    let http = FakeHttp::new(move |req, _| {
        if req.url.contains("/api/v9/experiments") {
            return FakeReply::Ok(200, json!({"fingerprint": "fp-test"}).to_string());
        }
        let (n, e) = key_for_http
            .lock()
            .expect("lock")
            .clone()
            .expect("public key captured");
        let encrypted = qr_crypto_test_helper::oaep_sha256_encrypt(&n, &e, b"synthetic-qr-token");
        FakeReply::Ok(200, json!({"encrypted_token": encrypted}).to_string())
    });
    let sockets = NotifySockets::new();
    let (ws_in, mut ws_out) = sockets.add();
    let guard = Arc::new(TransportGuard::injected(Transports::new(
        http.clone(),
        sockets.clone(),
    )));
    let runner = NetQrRunner::new(guard.clone(), test_identity(), Arc::new(Cooldowns::new()));
    let mut ctrl = RemoteAuthController::new(guard.clone());

    // Constructing NetQrRunner and RemoteAuthController must never connect or send HTTP.
    assert_eq!(sockets.connects.load(Ordering::SeqCst), 0);
    assert_eq!(http.calls(), 0);
    assert_eq!(ctrl.started_count(), 0);

    let updates = Arc::new(Mutex::new(Vec::<RemoteAuthUpdate>::new()));
    let updates_cb = updates.clone();
    let peer = tokio::spawn(async move {
        let _ = ws_in.send(Frame::Text(
            json!({"op": "hello", "heartbeat_interval": 150_000, "timeout_ms": 120_000})
                .to_string(),
        ));
        let init = ws_out.recv().await.expect("init frame");
        assert_eq!(init["op"], json!("init"));
        let der = qr_crypto_test_helper::b64_decode_std(
            init["encoded_public_key"].as_str().expect("pubkey"),
        );
        let (n, e) = qr_crypto_test_helper::parse_spki_rsa(&der);
        *key_slot.lock().expect("lock") = Some((n.clone(), e.clone()));

        let nonce = [1u8, 2, 3, 4, 5, 6, 7, 8];
        let enc_nonce = qr_crypto_test_helper::oaep_sha256_encrypt(&n, &e, &nonce);
        let _ = ws_in.send(Frame::Text(
            json!({"op": "nonce_proof", "encrypted_nonce": enc_nonce}).to_string(),
        ));
        let proof = ws_out.recv().await.expect("nonce_proof reply");
        assert_eq!(proof["op"], json!("nonce_proof"));
        assert_eq!(
            proof["nonce"],
            json!(qr_crypto_test_helper::b64_encode_url_no_pad(&nonce))
        );

        let fp = qr_crypto_test_helper::b64_encode_url_no_pad(&qr_crypto_test_helper::sha256(&der));
        let _ = ws_in.send(Frame::Text(
            json!({"op": "pending_remote_init", "fingerprint": fp}).to_string(),
        ));
        let enc_user = qr_crypto_test_helper::oaep_sha256_encrypt(
            &n,
            &e,
            format!("{OTHER_ID}:0:avatar123:Bob").as_bytes(),
        );
        let _ = ws_in.send(Frame::Text(
            json!({"op": "pending_ticket", "encrypted_user_payload": enc_user}).to_string(),
        ));
        let _ = ws_in.send(Frame::Text(
            json!({"op": "pending_login", "ticket": "fake-ticket"}).to_string(),
        ));
    });

    let token = ctrl
        .start(&runner, &move |u| {
            updates_cb.lock().expect("lock").push(u);
        })
        .await
        .expect("qr sign-in should succeed");
    peer.await.expect("peer task");
    assert_eq!(token.expose(), "synthetic-qr-token");
    assert_eq!(ctrl.started_count(), 1);
    assert_eq!(ctrl.stage(), RemoteAuthStage::Approved);
    assert!(!guard.real_attempted());

    let seen = updates.lock().expect("lock").clone();
    assert_eq!(seen[0], RemoteAuthUpdate::Connecting);
    assert!(matches!(seen[1], RemoteAuthUpdate::WaitingForScan { .. }));
    assert_eq!(
        seen[2],
        RemoteAuthUpdate::Scanned {
            user_id: OTHER_ID.into(),
            username: "Bob".into(),
            avatar: "avatar123".into(),
        }
    );
    assert_eq!(seen[3], RemoteAuthUpdate::Approved);
    assert!(
        http.requests()
            .iter()
            .any(|r| r.method == Method::Post && r.url.contains("/remote-auth/login"))
    );

    // 3. Pre-canceled watch::Receiver refuses immediately without opening a socket.
    let (_pre_tx, pre_rx) = watch::channel(true);
    let connects_before = sockets.connects.load(Ordering::SeqCst);
    let err = runner
        .run(&|_| {}, pre_rx)
        .await
        .expect_err("pre-canceled must stop");
    assert_eq!(err.stage, RemoteAuthStage::Canceled);
    assert_eq!(sockets.connects.load(Ordering::SeqCst), connects_before);

    // 4. Mid-flow cancel via watch::Sender bridges to CancellationToken cleanly.
    let (ws_in2, mut ws_out2) = sockets.add();
    let (cancel_tx, cancel_rx) = watch::channel(false);
    let peer_cancel = tokio::spawn(async move {
        let _ = ws_in2.send(Frame::Text(
            json!({"op": "hello", "heartbeat_interval": 150_000, "timeout_ms": 120_000})
                .to_string(),
        ));
        let _init = ws_out2.recv().await.expect("init for cancel");
        let _ = cancel_tx.send(true);
    });
    let err = runner
        .run(&|_| {}, cancel_rx)
        .await
        .expect_err("canceled run must return error");
    peer_cancel.await.expect("peer cancel task");
    assert_eq!(err.stage, RemoteAuthStage::Canceled);
    assert!(!guard.real_attempted());
}

#[test]
fn reducer_syncs_voice_listeners_on_channel_and_member_updates() {
    let mut reducer = SessionReducer::new(SELF_ID);
    let mut workspace = Workspace::new(SELF_ID, "Alice");
    let mut layout = Layout::default();
    let settings = Settings::default();
    let ctx = DispatchContext::new(&settings, Utc::now(), Instant::now());

    // READY lists the guild without channels yet.
    reducer.apply(
        "READY",
        &json!({
            "user": {"id": SELF_ID, "username": "alice", "global_name": "Alice"},
            "users": [{"id": OTHER_ID, "username": "bob", "global_name": "Bob"}],
            "guilds": [{
                "id": GUILD_ID,
                "properties": {"name": "Test Guild"},
                "roles": [{"id": GUILD_ID, "name": "@everyone", "permissions": "68608"}]
            }],
            "merged_members": [[{"user_id": SELF_ID, "roles": []}]]
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );

    // Voice state arrives before the channel list exists.
    reducer.apply(
        "PASSIVE_UPDATE_V2",
        &json!({
            "guild_id": GUILD_ID,
            "voice_states": [],
            "updated_voice_states": [{
                "channel_id": CHAN_VOICE,
                "user_id": OTHER_ID,
                "member": {"user": {"id": OTHER_ID, "username": "bob", "global_name": "Bob"}, "roles": []}
            }]
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(workspace.room(CHAN_VOICE).is_none());

    // Channels arrive via GUILD_CREATE without voice_states (Change::Channels).
    let updates = reducer.apply(
        "GUILD_CREATE",
        &json!({
            "id": GUILD_ID,
            "properties": {"name": "Test Guild"},
            "roles": [{"id": GUILD_ID, "name": "@everyone", "permissions": "68608"}],
            "channels": [
                {"id": CHAN_GENERAL, "type": 0, "name": "general", "position": 0},
                {"id": CHAN_VOICE, "type": 2, "name": "lounge", "position": 1}
            ]
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(updates.iter().any(
        |u| matches!(u, SessionUpdate::ChannelsUpdated { guild, .. } if &**guild == GUILD_ID)
    ));
    assert_eq!(
        workspace
            .room(CHAN_VOICE)
            .expect("voice room")
            .listeners
            .get(OTHER_ID)
            .expect("listener")
            .name
            .as_ref(),
        "Bob"
    );

    // GUILD_MEMBER_UPDATE (Change::Members) updates voice listener display name and emits VoiceUpdated.
    let member_updates = reducer.apply(
        "GUILD_MEMBER_UPDATE",
        &json!({
            "guild_id": GUILD_ID,
            "user_id": OTHER_ID,
            "nick": "Bobby"
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(
        member_updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::VoiceUpdated(Some(g)) if &**g == GUILD_ID))
    );
    assert_eq!(
        workspace
            .room(CHAN_VOICE)
            .expect("voice room")
            .listeners
            .get(OTHER_ID)
            .expect("listener")
            .name
            .as_ref(),
        "Bobby"
    );

    // Unrelated member update does not emit VoiceUpdated.
    let unrelated = reducer.apply(
        "GUILD_MEMBER_UPDATE",
        &json!({
            "guild_id": GUILD_ID,
            "user": {"id": "900000000000000099", "username": "carol", "global_name": "Carol"},
            "nick": "Caz"
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(
        !unrelated
            .iter()
            .any(|u| matches!(u, SessionUpdate::VoiceUpdated(_)))
    );

    // GUILD_MEMBER_LIST_UPDATE refreshes voice listener display name and emits VoiceUpdated.
    let instance = reducer.directory.guild(GUILD_ID).expect("dir").instance();
    reducer.members.show(
        GUILD_ID,
        CHAN_GENERAL,
        false,
        Some("everyone"),
        instance,
        0,
        20,
        ctx.monotonic,
    );
    let ticket = reducer.members.begin_send(ctx.monotonic).expect("ticket");
    reducer.members.complete(ticket, true);
    let list_updates = reducer.apply(
        "GUILD_MEMBER_LIST_UPDATE",
        &json!({
            "guild_id": GUILD_ID,
            "id": "everyone",
            "member_count": 2,
            "online_count": 1,
            "groups": [{"id": "online", "count": 1}],
            "ops": [{
                "op": "SYNC",
                "range": [0, 99],
                "items": [
                    {"group": {"id": "online", "count": 1}},
                    {"member": {"user": {"id": OTHER_ID, "username": "bob", "global_name": "Bob"}, "nick": "Rob", "roles": []}}
                ]
            }]
        }),
        &mut workspace,
        &mut layout,
        ctx,
    );
    assert!(
        list_updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::MemberListUpdated { .. }))
    );
    assert!(
        list_updates
            .iter()
            .any(|u| matches!(u, SessionUpdate::VoiceUpdated(Some(g)) if &**g == GUILD_ID))
    );
    assert_eq!(
        workspace
            .room(CHAN_VOICE)
            .expect("voice room")
            .listeners
            .get(OTHER_ID)
            .expect("listener")
            .name
            .as_ref(),
        "Rob"
    );
}

#[test]
fn reads_are_reported_together_spaced_and_tried_again() {
    use aaacord_net::error::{Error, Rejection, Uncertain};
    use aaacord_session::{READ_DELAY, READ_SPACING, ReadReports};
    let start = Instant::now();
    let mut reads = ReadReports::new();
    assert_eq!(reads.next_due(), None);
    reads.queue("friends".into(), "5".into(), start);
    assert_eq!(reads.next_due(), None, "pages have nothing to report");
    reads.queue("1".into(), "20".into(), start);
    reads.queue("1".into(), "100".into(), start);
    reads.queue("1".into(), "30".into(), start);
    reads.queue("2".into(), "7".into(), start);
    assert_eq!(reads.take_due(start), None);
    let sent = start + READ_DELAY;
    let batch = reads.take_due(sent).expect("due");
    let both = [("1".into(), "100".into()), ("2".into(), "7".into())];
    assert_eq!(batch.reads, both);

    // One at a time, and not at once after the last.
    reads.queue("1".into(), "101".into(), sent);
    assert_eq!(reads.next_due(), None);
    let lost = Err(Error::Uncertain(Uncertain::Network));
    assert_eq!(reads.finish(batch, lost, sent), None);
    let due = reads.next_due().expect("another try");
    assert!(due > sent + READ_SPACING);
    let batch = reads.take_due(due).expect("due");
    let both = [("1".into(), "101".into()), ("2".into(), "7".into())];
    assert_eq!(batch.reads, both, "the newer read stays");

    // A limit is waited out.
    let wait = Duration::from_secs(40);
    let limited = Err(Error::RateLimited {
        retry_after: wait,
        local: false,
    });
    assert_eq!(reads.finish(batch, limited, due), None);
    assert_eq!(reads.next_due(), Some(due + wait));

    // An answer for an earlier account changes nothing.
    let batch = reads.take_due(due + wait).expect("due");
    reads.reset();
    let ended = || Err(Error::SessionRejected(Rejection::SessionExpired));
    assert_eq!(reads.finish(batch, ended(), due), None);
    reads.queue("3".into(), "9".into(), start);
    let batch = reads.take_due(sent).expect("due");
    assert_eq!(
        reads.finish(batch, ended(), sent),
        Some(Rejection::SessionExpired)
    );

    // Hundreds of channels go out in parts, and lost ones are given up in the end.
    let mut reads = ReadReports::new();
    for channel in 1..=150 {
        reads.queue(channel.to_string().as_str().into(), "5".into(), start);
    }
    let batch = reads.take_due(sent).expect("due");
    assert_eq!(batch.reads.len(), 100);
    reads.finish(batch, Ok(()), sent);
    assert_eq!(reads.next_due(), Some(sent + READ_SPACING));
    let mut tries = 0;
    while let Some(due) = reads.next_due() {
        let batch = reads.take_due(due).expect("due");
        assert_eq!(batch.reads.len(), 50);
        reads.finish(batch, Err(Error::Uncertain(Uncertain::Timeout)), due);
        tries += 1;
    }
    assert_eq!(tries, 3);
}

#[test]
fn only_news_to_discord_is_reported() {
    use aaacord_session::read_channel;
    let mut workspace = Workspace::new(SELF_ID, "alice");
    let mut layout = Layout::default();
    let mut directory = aaacord_directory::Directory::new(SELF_ID);
    let mut channel = Channel::new(CHAN_GENERAL, "general", RoomKind::Text);
    channel.last_id = Some("50".into());
    workspace.put_group(aaacord_state::Group::new(GUILD_ID, "Guild"));
    workspace.add_channel(GUILD_ID, channel);
    let mut read = |workspace: &mut Workspace, directory: &mut _, explicit| {
        read_channel(
            workspace,
            &mut layout,
            directory,
            CHAN_GENERAL,
            explicit,
            true,
        )
    };
    assert_eq!(
        read(&mut workspace, &mut directory, true),
        None,
        "no read state, and nothing new"
    );
    directory.set_read(CHAN_GENERAL, "40");
    assert_eq!(
        read(&mut workspace, &mut directory, true).as_deref(),
        Some("50")
    );
    assert_eq!(
        read(&mut workspace, &mut directory, true),
        None,
        "told once"
    );
    assert_eq!(read(&mut workspace, &mut directory, false), None);
}

#[tokio::test]
async fn frecency_updates_and_initial_load_agree() {
    // Field 5 favorites [cat], field 13 reaction frecency {sob: 42}.
    let proto = "KgUKA2NhdGoLCgkKA3NvYhICGCo=";
    let http = FakeHttp::always_json(json!({"settings":proto}));
    let session = test_session(http, FakeSockets::new());
    let loaded = actions::load_frecency_settings(&session).await.unwrap();
    assert_eq!(loaded.favorite_emojis.as_ref().unwrap(), &["cat"]);
    let reaction = &loaded.emoji_reaction_frecency.as_ref().unwrap()[0];
    assert_eq!((&*reaction.key, reaction.frecency), ("sob", 42));

    let settings = Settings::default();
    let mut reducer = SessionReducer::new(SELF_ID);
    let mut apply = |encoded: &str| {
        reducer.apply(
            "USER_SETTINGS_PROTO_UPDATE",
            &json!({"settings":{"type":2,"proto":encoded}}),
            &mut Workspace::new(SELF_ID, "Alice"),
            &mut Layout::default(),
            DispatchContext::new(&settings, Utc::now(), Instant::now()),
        )
    };
    assert!(
        matches!(apply(proto).as_slice(),[SessionUpdate::FrecencySettings(value)] if value == &loaded)
    );
    assert!(apply("invalid!").is_empty());
}
