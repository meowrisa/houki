//! Behaviour of the whole shell, driven in a test window.

use super::*;
use crate::live::accounts_path_beside;
use crate::store::MessageChange;
use aaacord_net::remote_auth::{RemoteAuthError, RemoteAuthStage, RemoteAuthUpdate};
use aaacord_net::secret::Secret;
use aaacord_net::transport::{
    Body, BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Method, Socket,
    SocketReceiver, SocketSender, SocketTransport, TransportError, Transports,
};
use aaacord_session::{QrRunner, TransportGuard, TransportGuardError};
use aaacord_state::{Settings, settings::Corner, shortcuts::Action, workspace::QueuedSend};
use gpui::{
    AnyWindowHandle, Keystroke, MouseButton, TestAppContext, VisualTestContext, WindowHandle,
};
use gpui_component::Root;
use std::cell::Cell;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicUsize, Ordering},
};
use tokio::sync::{mpsc, watch};

mod review;
mod session;
mod sounds;
mod updates;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| crate::init(cx, Default::default(), false));
}

fn open(
    settings: Settings,
    cx: &mut TestAppContext,
) -> (Entity<Shell>, Entity<Store>, &mut VisualTestContext) {
    init(cx);
    let store = cx.new(|_| Store::demo(settings, None));
    let given = store.clone();
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::new(given, window, cx));
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    (shell, store, cx)
}

fn press(keys: &'static str, cx: &mut VisualTestContext) {
    for key in keys.split_whitespace() {
        let key = Keystroke::parse(key).expect("a key");
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(key, cx);
        });
        cx.run_until_parked();
    }
}

fn run(shell: &Entity<Shell>, command: Cmd, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.run(command, window, cx));
    });
    cx.run_until_parked();
}

fn current(store: &Entity<Store>, cx: &mut VisualTestContext) -> String {
    store.read_with(cx, |store, _| {
        store
            .workspace()
            .current_id()
            .map(ToString::to_string)
            .unwrap_or_default()
    })
}

fn tabs(store: &Entity<Store>, cx: &mut VisualTestContext) -> usize {
    store.read_with(cx, |store, _| store.workspace().tabs().len())
}

// --- Offline fake transports for end-to-end Shell integration tests ---

#[derive(Clone)]
struct RecordedHttp {
    method: Method,
    url: String,
    _body: Vec<u8>,
}

type FakeHttpHandler = dyn Fn(&RecordedHttp) -> (u16, String) + Send + Sync;
type PendingSocket = (mpsc::UnboundedReceiver<Frame>, Arc<Mutex<Vec<String>>>);

struct FakeHttp {
    handler: Arc<FakeHttpHandler>,
    sent: Arc<Mutex<Vec<RecordedHttp>>>,
}

impl FakeHttp {
    fn new(handler: impl Fn(&RecordedHttp) -> (u16, String) + Send + Sync + 'static) -> Self {
        Self {
            handler: Arc::new(handler),
            sent: Arc::default(),
        }
    }

    fn requests(&self) -> Vec<RecordedHttp> {
        self.sent.lock().expect("http lock").clone()
    }
}

impl HttpTransport for FakeHttp {
    fn send(
        &self,
        request: HttpRequest,
        _max_response: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let body = match request.body {
            Body::Empty => Vec::new(),
            Body::Json(bytes) => bytes.to_vec(),
            Body::Multipart(parts) => parts.first().map(|p| p.data.clone()).unwrap_or_default(),
        };
        let recorded = RecordedHttp {
            method: request.method,
            url: request.url,
            _body: body,
        };
        self.sent.lock().expect("http lock").push(recorded.clone());
        let (status, text) = (self.handler)(&recorded);
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers: Headers::new(),
                body: text.into_bytes(),
            })
        })
    }
}

struct FakeSocketSender {
    out: Arc<Mutex<Vec<String>>>,
}

impl SocketSender for FakeSocketSender {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        if let Frame::Text(text) = frame {
            self.out.lock().expect("ws out lock").push(text);
        }
        Box::pin(async { Ok(()) })
    }
}

struct FakeSocketReceiver {
    rx: mpsc::UnboundedReceiver<Frame>,
}

impl SocketReceiver for FakeSocketReceiver {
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
    fn send_json(&self, text: impl Into<String>) {
        let _ = self.inbound.send(Frame::Text(text.into()));
    }

    fn close_with(&self, code: u16, _reason: &str) {
        let _ = self.inbound.send(Frame::Close(code));
    }

    fn outbound_count(&self) -> usize {
        self.outbound.lock().expect("ws out lock").len()
    }
}

struct FakeSockets {
    _handles: Arc<Mutex<Vec<FakeSocketHandle>>>,
    next_rx: Arc<Mutex<Option<PendingSocket>>>,
}

impl FakeSockets {
    fn pair() -> (Arc<Self>, FakeSocketHandle) {
        let (tx, rx) = mpsc::unbounded_channel();
        let out = Arc::new(Mutex::new(Vec::new()));
        let handle = FakeSocketHandle {
            inbound: tx,
            outbound: out.clone(),
        };
        let sockets = Arc::new(Self {
            _handles: Arc::new(Mutex::new(vec![handle.clone()])),
            next_rx: Arc::new(Mutex::new(Some((rx, out)))),
        });
        (sockets, handle)
    }
}

impl SocketTransport for FakeSockets {
    fn connect(
        &self,
        _url: &str,
        _headers: Headers,
        _max_frame: usize,
    ) -> BoxFuture<'_, Result<Socket, TransportError>> {
        let taken = self.next_rx.lock().expect("ws lock").take();
        Box::pin(async move {
            let (rx, out) = taken.ok_or(TransportError::Io)?;
            Ok(Socket {
                sender: Box::new(FakeSocketSender { out }),
                receiver: Box::new(FakeSocketReceiver { rx }),
            })
        })
    }
}

struct CountingQrRunner {
    calls: Arc<AtomicUsize>,
}

impl QrRunner for CountingQrRunner {
    fn run<'a>(
        &'a self,
        update: &'a (dyn Fn(RemoteAuthUpdate) + Send + Sync),
        _cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<Secret, RemoteAuthError>> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        update(RemoteAuthUpdate::Connecting);
        Box::pin(async {
            Err(RemoteAuthError {
                stage: RemoteAuthStage::Canceled,
                message: "Stopped by test.".into(),
                rate_limited: false,
                challenge: false,
                retry_after: None,
            })
        })
    }
}

fn wait_until(
    store: &Entity<Store>,
    cx: &mut VisualTestContext,
    mut condition: impl FnMut(&mut VisualTestContext) -> bool,
) {
    for _ in 0..300 {
        store.update(cx, |s, cx| s.drain_bridge_events(cx));
        cx.run_until_parked();
        if condition(cx) {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(10));
    }
    store.update(cx, |s, cx| s.drain_bridge_events(cx));
    cx.run_until_parked();
    assert!(condition(cx), "timed out waiting for async live event");
}

const TEST_SELF_ID: &str = "100000000000000001";
const TEST_OTHER_ID: &str = "100000000000000002";
const TEST_GUILD_ID: &str = "200000000000000001";
const TEST_CHAN_GENERAL: &str = "300000000000000001";
const TEST_FORUM_ID: &str = "300000000000000005";
const TEST_THREAD_ID: &str = "400000000000000001";
const TEST_MSG_1: &str = "600000000000000001";
const TEST_MSG_2: &str = "600000000000000002";

fn synthetic_hello() -> String {
    synthetic_hello_with_interval(60_000)
}

fn synthetic_hello_with_interval(interval_ms: u64) -> String {
    format!(r#"{{"op":10,"d":{{"heartbeat_interval":{interval_ms}}}}}"#)
}

fn synthetic_ready() -> String {
    format!(
        r#"{{"op":0,"s":1,"t":"READY","d":{{"session_id":"fake-session","resume_gateway_url":"wss://127.0.0.1/gw","user":{{"id":"{TEST_SELF_ID}","username":"mika","global_name":"Mika"}},"users":[{{"id":"{TEST_OTHER_ID}","username":"mika","global_name":"Mika"}}],"relationships":[{{"id":"{TEST_OTHER_ID}","type":3,"user":{{"id":"{TEST_OTHER_ID}","username":"mika","global_name":"Mika"}}}}],"private_channels":[],"guilds":[{{"id":"{TEST_GUILD_ID}","properties":{{"name":"Test Guild"}},"roles":[{{"id":"{TEST_GUILD_ID}","name":"@everyone","permissions":"2248473465835073","position":0}}],"channels":[{{"id":"{TEST_CHAN_GENERAL}","type":0,"name":"general","position":0}},{{"id":"{TEST_FORUM_ID}","type":15,"name":"ideas","position":1}}],"threads":[{{"id":"{TEST_THREAD_ID}","type":11,"name":"Release Notes","parent_id":"{TEST_CHAN_GENERAL}","thread_metadata":{{"archived":false,"locked":false}},"flags":16}}]}}]}}}}"#
    )
}

fn synthetic_ready_supplemental() -> String {
    format!(
        r#"{{"op":0,"s":2,"t":"READY_SUPPLEMENTAL","d":{{"merged_presences":{{"friends":[{{"user_id":"{TEST_OTHER_ID}","status":"online","activities":[]}}],"guilds":[]}}}}}}"#
    )
}

fn open_live(
    http: Arc<FakeHttp>,
    sockets: Arc<FakeSockets>,
    cx: &mut TestAppContext,
) -> (
    Entity<Shell>,
    Entity<Store>,
    Arc<TransportGuard>,
    &mut VisualTestContext,
) {
    init(cx);
    let guard = Arc::new(TransportGuard::injected(Transports { http, sockets }));
    let g = guard.clone();
    let store = cx.new(|_| Store::live_with_guard(Settings::default(), None, g, None));
    let given = store.clone();
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::new(given, window, cx));
    cx.run_until_parked();
    (shell, store, guard, cx)
}

/// Verifies that demo mode refuses all network attempts without touching real transports.
#[gpui::test]
fn demo_mode_refuses_all_network_attempts_without_touching_real_transport(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let qr_calls = Arc::new(AtomicUsize::new(0));
    let qr_runner: Arc<dyn QrRunner> = Arc::new(CountingQrRunner {
        calls: qr_calls.clone(),
    });
    let guard = store.read_with(cx, |s, _| s.guard().clone());
    assert!(store.read_with(cx, |s, _| s.is_offline()));
    assert!(!guard.real_attempted());

    let draft = QueuedSend {
        text: "hello".into(),
        reply: None,
        uploads: Vec::new(),
        sticker: None,
        silent: false,
        nonce: None,
    };

    store.update(cx, |s, cx| {
        assert_eq!(
            s.live_connect(Secret::new("fake"), "Demo", None, cx),
            Err(TransportGuardError::OfflineRefused)
        );
        s.live_send_draft(&"studio/general".into(), draft, cx);
        assert_eq!(
            s.bridge_mut()
                .email_login("user@example.invalid".into(), Secret::new("pw")),
            Err(TransportGuardError::OfflineRefused)
        );
        assert_eq!(
            s.bridge_mut().start_qr(qr_runner.clone()),
            Err(TransportGuardError::OfflineRefused)
        );
    });

    assert_eq!(guard.refused_attempts(), 4);
    assert!(!guard.real_attempted());
    assert_eq!(qr_calls.load(Ordering::SeqCst), 0);

    // Explicit QR click in demo SignInView is refused without invoking runner or real transport.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.set_qr_runner(qr_runner);
            shell.open_signin(crate::signin::SignInMode::Startup, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(
        qr_calls.load(Ordering::SeqCst),
        0,
        "QR must never auto-start"
    );
    let signin = shell
        .read_with(cx, |s, _| s.signin_view().cloned())
        .expect("signin view");
    signin.update(cx, |v, cx| v.request_qr(cx));
    cx.run_until_parked();
    assert!(guard.refused_attempts() >= 5);
    assert!(!guard.real_attempted());
    assert_eq!(qr_calls.load(Ordering::SeqCst), 0);
}

#[test]
fn accounts_path_sits_beside_dev_settings_and_never_uses_relay_discord() {
    let path = accounts_path_beside(std::path::Path::new(
        r"C:\dev\aaacord-rust-dev\workspace.json",
    ));
    let text = path.to_string_lossy();
    assert!(text.ends_with("workspace.json.accounts"));
    assert!(!text.to_ascii_lowercase().contains("relaydiscord"));
}

#[gpui::test]
fn live_ready_populates_shell_sidebar_tabs_friends_and_notifications(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, guard, cx) = open_live(http, sockets, cx);

    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .expect("injected connect");
    });

    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    ws.send_json(synthetic_ready_supplemental());

    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            s.workspace().group(TEST_GUILD_ID).is_some()
                && s.room(TEST_CHAN_GENERAL).is_some()
                && s.live().friends.len() == 1
        })
    });

    assert!(!guard.real_attempted());
    assert_eq!(guard.refused_attempts(), 0);
    assert!(ws.outbound_count() >= 1);

    // Open Friends tab inside Shell and verify real FriendsView mounts.
    run(&shell, Cmd::Open(aaacord_types::FRIENDS_ID.into()), cx);
    let has_friends = shell.read_with(cx, |s, _| s.friends_view().is_some());
    assert!(has_friends, "FriendsView should mount on FRIENDS_ID");

    // Push a mention MESSAGE_CREATE and verify Notifications view mounts & receives it.
    ws.send_json(format!(
        r#"{{"op":0,"s":3,"t":"MESSAGE_CREATE","d":{{"id":"{TEST_MSG_1}","channel_id":"{TEST_CHAN_GENERAL}","guild_id":"{TEST_GUILD_ID}","author":{{"id":"{TEST_OTHER_ID}","username":"mika","global_name":"Mika"}},"content":"hey <@{TEST_SELF_ID}>","mentions":[{{"id":"{TEST_SELF_ID}","username":"mika"}}],"timestamp":"2026-12-29T01:00:00+00:00"}}}}"#
    ));

    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| !s.live().notifications.is_empty())
    });

    run(
        &shell,
        Cmd::Open(aaacord_types::NOTIFICATIONS_ID.into()),
        cx,
    );
    assert!(
        shell.read_with(cx, |s, _| s.notifications_view().is_some()),
        "NotificationsView should mount on NOTIFICATIONS_ID"
    );
}

#[gpui::test]
fn live_send_requires_first_confirmation_then_sends_and_renders_message(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        if req.method == Method::Post && req.url.contains("/messages") {
            let reply = format!(
                r#"{{"id":"{TEST_MSG_2}","channel_id":"{TEST_CHAN_GENERAL}","author":{{"id":"{TEST_SELF_ID}","username":"mika","global_name":"Mika"}},"content":"first live message","timestamp":"2026-12-29T01:05:00+00:00"}}"#
            );
            (200, reply)
        } else {
            (200, "{}".into())
        }
    }));
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, guard, cx) = open_live(http.clone(), sockets, cx);

    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .unwrap();
    });
    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });

    // Submit a draft: first send must ask for confirmation and NOT hit HTTP yet.
    let draft = QueuedSend {
        text: "first live message".into(),
        reply: None,
        uploads: Vec::new(),
        sticker: None,
        silent: false,
        nonce: None,
    };
    store.update(cx, |s, cx| {
        s.live_send_draft(&TEST_CHAN_GENERAL.into(), draft, cx);
    });
    wait_until(&store, cx, |cx| {
        shell.read_with(cx, |s, _| s.first_send_dialog_open())
    });
    assert!(
        http.requests().iter().all(|r| r.method != Method::Post),
        "no HTTP POST before first-send confirmation"
    );

    // Confirm first send -> paced HTTP send fires -> MESSAGE_CREATE renders in Conversation.
    store.update(cx, |s, cx| s.live_confirm_first_send(cx));
    wait_until(&store, cx, |_cx| {
        http.requests()
            .iter()
            .any(|r| r.method == Method::Post && r.url.contains("/messages"))
    });
    ws.send_json(format!(
        r#"{{"op":0,"s":3,"t":"MESSAGE_CREATE","d":{{"id":"{TEST_MSG_2}","channel_id":"{TEST_CHAN_GENERAL}","guild_id":"{TEST_GUILD_ID}","author":{{"id":"{TEST_SELF_ID}","username":"mika","global_name":"Mika"}},"content":"first live message","timestamp":"2026-12-29T01:05:00+00:00"}}}}"#
    ));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            s.room(TEST_CHAN_GENERAL)
                .is_some_and(|r| r.message(TEST_MSG_2).is_some())
        })
    });
    assert!(!guard.real_attempted());
}

#[gpui::test]
fn live_session_rejected_stops_immediately_and_updates_status(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| {
        (401, r#"{"message":"Unauthorized"}"#.into())
    }));
    let (sockets, ws) = FakeSockets::pair();
    let (_shell, store, guard, cx) = open_live(http, sockets, cx);

    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .unwrap();
    });
    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });

    // Simulate non-retryable auth rejection close (4004 Authentication failed).
    ws.close_with(4004, "Authentication failed");
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            matches!(
                s.controller_state(),
                aaacord_session::ControllerState::Rejected(_)
            ) && s.live().rejected_reason.is_some()
        })
    });
    assert!(!guard.real_attempted());
}

#[gpui::test]
fn search_jump_forum_thread_self_popover_and_explicit_qr_work_in_shell(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, guard, cx) = open_live(http, sockets, cx);

    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .unwrap();
    });
    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });

    // Forum view mounts for RoomKind::Forum.
    run(&shell, Cmd::Open(TEST_FORUM_ID.into()), cx);
    assert!(shell.read_with(cx, |s, _| s.forum_view().is_some()));

    // Thread bar mounts on channel with announcement thread (flags=16 -> announcement).
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    let has_thread_bar = shell.read_with(cx, |s, _| s.thread_bar().is_some());
    assert!(
        has_thread_bar,
        "ThreadBar should render for channel with threads"
    );

    // Self profile popover opens and closes.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.open_self_profile(window, cx));
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.self_profile_view().is_some()));

    // Search view opens via Ctrl+F / Action::Find and Jump emits StoreEvent::Reveal.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.run(Cmd::Run(Action::Find), window, cx));
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.search_view().is_some()));

    // Sign-in QR NEVER starts until explicitly clicked.
    let qr_calls = Arc::new(AtomicUsize::new(0));
    let runner: Arc<dyn QrRunner> = Arc::new(CountingQrRunner {
        calls: qr_calls.clone(),
    });
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.set_qr_runner(runner);
            s.open_signin(crate::signin::SignInMode::AddAccount, window, cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(qr_calls.load(Ordering::SeqCst), 0);
    let signin = shell
        .read_with(cx, |s, _| s.signin_view().cloned())
        .expect("signin view");
    signin.update(cx, |v, cx| v.request_qr(cx));
    wait_until(&store, cx, |_| qr_calls.load(Ordering::SeqCst) == 1);
    assert!(!guard.real_attempted());
}

#[test]
fn the_side_panes_give_way_to_the_conversation() {
    assert_eq!(pane_widths(1024., true, false, false), (0., 380.));
    assert_eq!(pane_widths(1024., true, true, false), (220., 380.));
    assert_eq!(pane_widths(1024., true, true, true), (190., 380.));
    assert_eq!(pane_widths(640., true, true, false), (165., 165.));
    assert_eq!(pane_widths(700., false, false, false), (0., 352.));
}

#[test]
fn the_title_names_the_room_unless_hidden() {
    let mut settings = Settings::default();
    assert_eq!(
        window_title(&settings, Some("#pixel-art")),
        "#pixel-art - Houki"
    );
    assert_eq!(window_title(&settings, None), "Houki");
    settings.hide_title = true;
    assert_eq!(window_title(&settings, Some("Mika")), "Houki");
}

#[gpui::test]
fn tabs_open_cycle_close_and_reopen_from_the_keyboard(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let first = current(&store, cx);
    let count = tabs(&store, cx);
    assert!(count >= 3, "the demo starts with its tabs");
    press("ctrl-tab", cx);
    assert_ne!(current(&store, cx), first);
    press("ctrl-shift-tab", cx);
    assert_eq!(current(&store, cx), first);
    press("ctrl-2", cx);
    let second = current(&store, cx);
    assert_ne!(second, first);
    press("alt-left", cx);
    assert_eq!(current(&store, cx), first);
    press("alt-right", cx);
    assert_eq!(current(&store, cx), second);
    press("ctrl-w", cx);
    assert_eq!(tabs(&store, cx), count - 1);
    press("ctrl-shift-t", cx);
    assert_eq!(tabs(&store, cx), count);
    assert_eq!(current(&store, cx), second);
    run(&shell, Cmd::CloseOthers(second.clone().into()), cx);
    assert_eq!(tabs(&store, cx), 1);
}

#[gpui::test]
fn switching_back_reuses_the_rooms_views(cx: &mut TestAppContext) {
    let (shell, _, cx) = open(Settings::default(), cx);
    let first = shell.read_with(cx, |shell, _| shell.conversation().cloned());
    run(&shell, Cmd::Open("studio/general".into()), cx);
    let other = shell.read_with(cx, |shell, _| shell.conversation().cloned());
    assert_ne!(first, other);
    press("alt-left", cx);
    let again = shell.read_with(cx, |shell, _| shell.conversation().cloned());
    assert_eq!(first, again);
    assert_eq!(shell.read_with(cx, |shell, _| shell.cached_rooms()), 2);
}

#[gpui::test]
fn opening_a_room_marks_it_read(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let unread = |store: &Entity<Store>, cx: &mut VisualTestContext| {
        store.read_with(cx, |store, _| {
            store.room("studio/general").map_or(0, |room| room.unread)
        })
    };
    assert!(unread(&store, cx) > 0);
    run(&shell, Cmd::Open("studio/general".into()), cx);
    assert_eq!(unread(&store, cx), 0);
}

#[gpui::test]
fn a_new_message_does_not_redraw_the_window(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let (window, side) = (Rc::new(Cell::new(0)), Rc::new(Cell::new(0)));
    let sidebar = shell.read_with(cx, |shell, _| shell.sidebar.clone());
    let _watching = cx.update(|_, cx| {
        let (window, side) = (window.clone(), side.clone());
        (
            cx.observe(&shell, move |_, _| window.set(window.get() + 1)),
            cx.observe(&sidebar, move |_, _| side.set(side.get() + 1)),
        )
    });
    let room = current(&store, cx);
    store.update(cx, |_, cx| {
        cx.emit(StoreEvent::Messages {
            room: room.into(),
            change: MessageChange::Reset,
        });
    });
    cx.run_until_parked();
    assert_eq!((window.get(), side.get()), (0, 0));
    // A change to the sidebar reaches it, and the window only if its own parts changed.
    store.update(cx, |_, cx| cx.emit(StoreEvent::Sidebar));
    cx.run_until_parked();
    assert_eq!(window.get(), 0);
    assert!(side.get() > 0);
}

#[gpui::test]
fn ctrl_k_filters_and_enter_opens_the_first_match(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    press("ctrl-k", cx);
    cx.simulate_input("announce");
    cx.run_until_parked();
    let sidebar = shell.read_with(cx, |shell, _| shell.sidebar.clone());
    assert_eq!(sidebar.read_with(cx, |s, cx| s.filter_text(cx)), "announce");
    press("enter", cx);
    assert_eq!(current(&store, cx), "studio/announcements");
}

#[gpui::test]
fn shortcuts_toggle_panes_and_hidden_sidebars_return_for_ctrl_k(cx: &mut TestAppContext) {
    let (_, store, cx) = open(Settings::default(), cx);
    let shown = |store: &Entity<Store>, cx: &mut VisualTestContext| {
        store.read_with(cx, |store, _| {
            (store.settings().show_sidebar, store.settings().size)
        })
    };
    let (_, size) = shown(&store, cx);
    press("ctrl-b", cx);
    assert!(!shown(&store, cx).0);
    press("ctrl-k", cx);
    assert!(shown(&store, cx).0);
    press("ctrl-=", cx);
    assert_eq!(shown(&store, cx).1, size + 1);
}

#[gpui::test]
fn typing_in_the_message_box_is_never_taken_as_a_shortcut(cx: &mut TestAppContext) {
    let mut settings = Settings::default();
    settings.shortcuts.insert(
        Action::ToggleSidebar.id().into(),
        aaacord_state::shortcuts::Chord::new(
            aaacord_state::shortcuts::Key::B,
            aaacord_state::shortcuts::Mods::NONE,
        ),
    );
    let (_, store, cx) = open(settings, cx);
    press("b", cx);
    assert!(store.read_with(cx, |store, _| store.settings().show_sidebar));
}

#[gpui::test]
fn server_groups_are_made_and_renamed_through_the_prompt(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    run(&shell, Cmd::NewGroup(Some("studio".into())), cx);
    cx.simulate_input("Friends of pixels");
    press("enter", cx);
    let groups = |store: &Entity<Store>, cx: &mut VisualTestContext| {
        store.read_with(cx, |store, _| {
            store
                .settings()
                .server_groups_of(store.workspace().id())
                .iter()
                .map(|g| (g.id.clone(), g.name.clone(), g.server_ids.len()))
                .collect::<Vec<_>>()
        })
    };
    let made = groups(&store, cx);
    assert_eq!(made.len(), 1);
    assert_eq!((made[0].1.as_str(), made[0].2), ("Friends of pixels", 1));
    run(&shell, Cmd::DeleteGroup(made[0].0.clone()), cx);
    assert!(groups(&store, cx).is_empty());
}

#[gpui::test]
fn transparent_backgrounds_clear_the_main_window_and_restore_it(cx: &mut TestAppContext) {
    init(cx);
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let (_, cx) = cx.add_window_view(|window, cx| {
        let shell = cx.new(|cx| Shell::new(store.clone(), window, cx));
        Shell::root(shell, window, cx)
    });
    for enabled in [false, true, false] {
        store.update(cx, |store, cx| {
            store.configure(cx, |s| s.transparent_backgrounds.0 = enabled);
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let size = window.viewport_size().scale(window.scale_factor());
            let large_fills: Vec<_> = window
                .painted_quads()
                .into_iter()
                .filter(|q| {
                    // GPUI paints borders as full-size quads clipped to narrow strips.
                    let visible = q.bounds.intersect(&q.content_mask.bounds).size;
                    visible.width > size.width * 0.5 && visible.height > size.height * 0.5
                })
                .filter_map(|q| q.background.as_solid())
                .filter(|color| color.a > 0.)
                .collect();
            assert!(!large_fills.is_empty());
            let expected = if enabled { 0.82 } else { 1. };
            assert!(
                large_fills.iter().all(|c| (c.a - expected).abs() < 0.001),
                "{large_fills:?}"
            );
            assert_eq!(theme(cx).colors.ink.a, 1.);
        });
    }
}

#[gpui::test]
fn adjustable_window_opacity_updates_main_window_fill_alpha(cx: &mut TestAppContext) {
    init(cx);
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let (_, cx) = cx.add_window_view(|window, cx| {
        let shell = cx.new(|cx| Shell::new(store.clone(), window, cx));
        Shell::root(shell, window, cx)
    });
    for opacity in [100, 60, 35, 100] {
        store.update(cx, |store, cx| {
            store.configure(cx, |s| s.set_window_opacity(opacity));
        });
        cx.run_until_parked();
        cx.update(|window, cx| {
            window.draw(cx).clear(cx);
            let size = window.viewport_size().scale(window.scale_factor());
            let large_fills: Vec<_> = window
                .painted_quads()
                .into_iter()
                .filter(|q| {
                    let visible = q.bounds.intersect(&q.content_mask.bounds).size;
                    visible.width > size.width * 0.5 && visible.height > size.height * 0.5
                })
                .filter_map(|q| q.background.as_solid())
                .filter(|color| color.a > 0.)
                .collect();
            assert!(!large_fills.is_empty());
            let expected = opacity as f32 / 100.;
            assert!(
                large_fills.iter().all(|c| (c.a - expected).abs() < 0.001),
                "{opacity}%: {large_fills:?}"
            );
            assert_eq!(theme(cx).colors.ink.a, 1.);
        });
    }
}

#[gpui::test]
fn preferences_change_nothing_until_applied(cx: &mut TestAppContext) {
    init(cx);
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let given = store.clone();
    let (preferences, cx) = cx.add_window_view(|window, cx| Preferences::new(given, window, cx));
    preferences.update(cx, |preferences, cx| {
        preferences.edit(cx, |draft| {
            draft.light = true;
            draft.compact = true;
        });
    });
    assert!(!store.read_with(cx, |store, _| store.settings().light));
    // Changed by the client while the window is open; Apply must not undo it.
    store.update(cx, |store, cx| {
        store.configure(cx, |settings| settings.sidebar = 300.);
    });
    assert!(preferences.update(cx, |preferences, cx| preferences.apply(cx)));
    cx.run_until_parked();
    store.read_with(cx, |store, _| {
        assert!(store.settings().light && store.settings().compact);
        assert_eq!(store.settings().sidebar, 300.);
    });
    preferences.update(cx, |preferences, cx| preferences.restore_defaults(cx));
    assert!(store.read_with(cx, |store, _| store.settings().light));
    assert!(preferences.read_with(cx, |preferences, _| !preferences.draft().light));
}

#[gpui::test]
fn the_window_size_is_remembered_only_when_asked(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let saved = |store: &Entity<Store>, cx: &mut VisualTestContext| {
        store.read_with(cx, |store, _| {
            (
                store.settings().window_width,
                store.settings().window_height,
            )
        })
    };
    let before = saved(&store, cx);
    store.update(cx, |store, cx| {
        store.configure(cx, |settings| settings.remember_size = false);
    });
    cx.update(|window, cx| shell.update(cx, |shell, cx| shell.close(window, cx)));
    assert_eq!(saved(&store, cx), before);
    store.update(cx, |store, cx| {
        store.configure(cx, |settings| settings.remember_size = true);
    });
    cx.update(|window, cx| shell.update(cx, |shell, cx| shell.close(window, cx)));
    let size = cx.update(|window, _| window.bounds().size);
    assert_eq!(
        saved(&store, cx),
        (
            f32::from(size.width).round().clamp(650., 16000.) as i32,
            f32::from(size.height).round().clamp(430., 16000.) as i32
        )
    );
}

#[gpui::test]
fn opt11_idle_demo_window_runs_no_timers_or_redraws(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    assert_demo_idle(shell, store, cx);
}

fn assert_demo_idle(shell: Entity<Shell>, store: Entity<Store>, cx: &mut VisualTestContext) {
    assert_eq!(
        cx.update(|_, cx| gpui_component::Theme::global(cx)
            .cursor_blink
            .idle_timeout()),
        Some(std::time::Duration::from_secs(5)),
        "caret blink must stop after 5 s idle (OPT-11)"
    );
    // Advance past the 5 s caret blink idle timeout and any initial settle work.
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    cx.run_until_parked();

    let sidebar = shell.read_with(cx, |s, _| s.sidebar.clone());
    let room = current(&store, cx);
    let (conversation, composer) = shell.read_with(cx, |s, _| {
        let views = s.rooms.get(&room).expect("open room views");
        (views.conversation.clone(), views.composer.clone())
    });

    let shell_draws = Rc::new(Cell::new(0usize));
    let side_draws = Rc::new(Cell::new(0usize));
    let conv_draws = Rc::new(Cell::new(0usize));
    let comp_draws = Rc::new(Cell::new(0usize));
    let store_events = Rc::new(Cell::new(0usize));
    let _watchers = cx.update(|_, cx| {
        let (a, b, c, d, e) = (
            shell_draws.clone(),
            side_draws.clone(),
            conv_draws.clone(),
            comp_draws.clone(),
            store_events.clone(),
        );
        (
            cx.observe(&shell, move |_, _| a.set(a.get() + 1)),
            cx.observe(&sidebar, move |_, _| b.set(b.get() + 1)),
            cx.observe(&conversation, move |_, _| c.set(c.get() + 1)),
            cx.observe(&composer, move |_, _| d.set(d.get() + 1)),
            cx.subscribe(&store, move |_, _: &StoreEvent, _| e.set(e.get() + 1)),
        )
    });

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();

    assert_eq!(shell_draws.get(), 0, "idle Shell must not redraw");
    assert_eq!(side_draws.get(), 0, "idle Sidebar must not redraw");
    assert_eq!(conv_draws.get(), 0, "idle Conversation must not redraw");
    assert_eq!(comp_draws.get(), 0, "idle Composer must not redraw");
    assert_eq!(store_events.get(), 0, "idle Store must not emit events");
    assert!(!store.read_with(cx, |s, _| s.bridge().has_active_timer()));
    assert!(!store.read_with(cx, |s, _| s.has_pending_save()));
}

pub(super) struct BackgroundFile(pub(super) String);

impl BackgroundFile {
    pub(super) fn new(label: &str) -> Self {
        let path = std::env::temp_dir().join(format!("bg-{}-{label}.png", std::process::id()));
        image::RgbaImage::from_pixel(90, 60, image::Rgba([42, 195, 145, 255]))
            .save(&path)
            .unwrap();
        Self(path.into_os_string().into_string().unwrap())
    }

    fn settings(&self) -> Settings {
        let mut s = Settings::default();
        s.background.enabled = true;
        s.background.path.clone_from(&self.0);
        s
    }
}

impl Drop for BackgroundFile {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

#[gpui::test]
fn opt11_idle_background_is_a_static_image(cx: &mut TestAppContext) {
    let picture = BackgroundFile::new("idle");
    let (shell, store, cx) = open(picture.settings(), cx);
    assert_eq!(
        shell.read_with(cx, |s, _| s.wallpaper_size()),
        Some((90, 60))
    );
    assert!(cx.update(|_, cx| theme(cx).has_wallpaper()));
    cx.update(|window, cx| {
        window.draw(cx).clear(cx);
        let image = shell.read(cx).wallpaper_image().unwrap();
        assert_eq!(image.frame_count(), 1);
        assert!(window.has_image_atlas_entry(&image));
        // Deliver initial layout callbacks before observing the idle window.
        window.simulate_next_frame(cx);
    });
    assert_demo_idle(shell, store, cx);
    assert_eq!(cx.update(|window, cx| window.simulate_next_frame(cx)), 0);
}

#[gpui::test]
fn background_reuses_pixels_for_theme_changes_and_releases_them_on_disable(
    cx: &mut TestAppContext,
) {
    let file = BackgroundFile::new("release");
    let (shell, store, cx) = open(file.settings(), cx);
    let image = shell.read_with(cx, |s, _| Arc::downgrade(&s.wallpaper_image().unwrap()));
    let id = image.upgrade().unwrap().id;
    store.update(cx, |store, cx| {
        store.configure(cx, |s| {
            s.light = true;
            s.palette = theme::Palette::Nord;
            s.background.opacity = 0;
        });
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert!(Arc::ptr_eq(
            &image.upgrade().unwrap(),
            &s.wallpaper_image().unwrap()
        ));
        let t = theme(cx);
        assert!(t.light && t.matched() && !t.has_wallpaper());
        assert_ne!(t.colors, theme::Colors::new(t.palette, true));
    });
    store.update(cx, |s, cx| {
        s.configure(cx, |s| s.background.enabled = false)
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert!(s.wallpaper_image().is_none());
        assert_eq!(
            theme(cx).colors,
            theme::Colors::new(theme::Palette::Nord, true)
        );
    });
    assert!(image.upgrade().is_none(), "old wallpaper retained");
    cx.update(|window, _| assert!(!window.has_image_frame_atlas_entry(id, 0)));
}

#[gpui::test]
fn background_file_changes_replace_the_texture_and_cancel_old_loads(cx: &mut TestAppContext) {
    let a = BackgroundFile::new("first");
    let b = BackgroundFile::new("second");
    image::RgbImage::from_pixel(64, 42, image::Rgb([204, 28, 94]))
        .save(&b.0)
        .unwrap();
    let (shell, store, cx) = open(a.settings(), cx);
    let first = shell.read_with(cx, |s, _| Arc::downgrade(&s.wallpaper_image().unwrap()));
    let id = first.upgrade().unwrap().id;
    let old = cx.update(|_, cx| theme(cx).colors);
    for path in [&b.0, &a.0, &b.0] {
        store.update(cx, |s, cx| {
            s.configure(cx, |s| s.background.path.clone_from(path));
        });
    }
    cx.run_until_parked();
    assert!(first.upgrade().is_none());
    cx.update(|window, _| assert!(!window.has_image_frame_atlas_entry(id, 0)));
    shell.read_with(cx, |s, cx| {
        assert_eq!(s.wallpaper_size(), Some((64, 42)));
        assert!(theme(cx).sample(&a.0).is_none());
        assert!(theme(cx).sample(&b.0).is_some());
        assert_ne!(theme(cx).colors, old);
    });
}

#[gpui::test]
fn background_reselecting_a_repaired_file_retries_only_after_apply(cx: &mut TestAppContext) {
    let file = BackgroundFile::new("reselect");
    std::fs::remove_file(&file.0).unwrap();
    let mut settings = file.settings();
    settings.show_status = false;
    let (shell, _, cx) = open(settings, cx);
    shell.update(cx, |s, cx| {
        assert_eq!(s.status.read(cx).notice(), Some(background::LOAD_FAILED));
        s.open_addons(cx);
    });
    cx.run_until_parked();
    let (window, prefs) = shell.read_with(cx, |s, _| match &s.addons {
        Pane::Window { window, view, .. } => (*window, view.upgrade().unwrap()),
        _ => panic!("test add-ons"),
    });
    image::RgbImage::new(41, 26).save(&file.0).unwrap();
    let path = file.0.clone();
    cx.update(|_, cx| {
        window
            .update(cx, |_, window, cx| {
                prefs.update(cx, |p, cx| {
                    p.set_image_picker(Rc::new(move |_| Some(path.clone())));
                    p.browse_background(window, cx);
                });
            })
            .unwrap();
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.wallpaper_size().is_none()));
    assert!(prefs.update(cx, |p, cx| p.apply(cx)));
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert_eq!(s.wallpaper_size(), Some((41, 26)));
        assert_eq!(s.status.read(cx).notice(), None);
        assert!(theme(cx).has_wallpaper());
    });
}

#[gpui::test]
fn background_failure_falls_back_once_and_never_retries_on_redraw(cx: &mut TestAppContext) {
    let file = BackgroundFile::new("bad");
    std::fs::write(&file.0, b"broken").unwrap();
    let (shell, store, cx) = open(file.settings(), cx);
    shell.read_with(cx, |s, cx| {
        assert_eq!(s.status.read(cx).notice(), Some("Couldn’t load background"));
        assert!(s.wallpaper_size().is_none());
        assert_eq!(
            theme(cx).colors,
            theme::Colors::new(theme::Palette::Relay, false)
        );
    });
    // Repair the file without changing its name. An unrelated edit, draw or
    // resize must neither retry the file nor replace a later status notice.
    image::RgbImage::new(40, 32).save(&file.0).unwrap();
    shell.update(cx, |s, cx| s.tell("New notice", cx));
    store.update(cx, |s, cx| s.configure(cx, |s| s.light = true));
    cx.update(|window, cx| {
        window.resize(gpui::size(px(1100.), px(700.)));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    shell.read_with(cx, |s, cx| {
        assert_eq!(s.status.read(cx).notice(), Some("New notice"));
        assert!(s.wallpaper_size().is_none());
    });
    for enabled in [false, true] {
        store.update(cx, |s, cx| {
            s.configure(cx, |s| s.background.enabled = enabled)
        });
        cx.run_until_parked();
    }
    assert_eq!(
        shell.read_with(cx, |s, _| s.wallpaper_size()),
        Some((40, 32))
    );
}

#[gpui::test]
fn opt11_idle_live_session_runs_no_timers_and_clears_transient_timers(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, guard, cx) = open_live(http.clone(), sockets, cx);

    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .expect("injected connect");
    });
    ws.send_json(synthetic_hello_with_interval(150_000));
    ws.send_json(synthetic_ready());
    ws.send_json(synthetic_ready_supplemental());

    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);

    // Let the initial guild roster subscription debounce flush, then advance past the 5 s
    // caret blink idle timeout and verify no session timer stays armed.
    wait_until(&store, cx, |cx| {
        !store.read_with(cx, |s, _| s.bridge().has_active_timer())
    });
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(6));
    cx.run_until_parked();
    assert!(
        !store.read_with(cx, |s, _| s.bridge().has_active_timer()),
        "settled live session must not arm roster/typing timers"
    );

    let sidebar = shell.read_with(cx, |s, _| s.sidebar.clone());
    let (conversation, composer) = shell.read_with(cx, |s, _| {
        let views = s.rooms.get(TEST_CHAN_GENERAL).expect("open room views");
        (views.conversation.clone(), views.composer.clone())
    });
    let shell_draws = Rc::new(Cell::new(0usize));
    let side_draws = Rc::new(Cell::new(0usize));
    let conv_draws = Rc::new(Cell::new(0usize));
    let comp_draws = Rc::new(Cell::new(0usize));
    let store_events = Rc::new(Cell::new(0usize));
    let http_before = http.requests().len();
    let ws_before = ws.outbound_count();
    let _watchers = cx.update(|_, cx| {
        let (a, b, c, d, e) = (
            shell_draws.clone(),
            side_draws.clone(),
            conv_draws.clone(),
            comp_draws.clone(),
            store_events.clone(),
        );
        (
            cx.observe(&shell, move |_, _| a.set(a.get() + 1)),
            cx.observe(&sidebar, move |_, _| b.set(b.get() + 1)),
            cx.observe(&conversation, move |_, _| c.set(c.get() + 1)),
            cx.observe(&composer, move |_, _| d.set(d.get() + 1)),
            cx.subscribe(&store, move |_, _: &StoreEvent, _| e.set(e.get() + 1)),
        )
    });

    cx.executor()
        .advance_clock(std::time::Duration::from_secs(5));
    cx.run_until_parked();
    store.update(cx, |s, cx| s.drain_bridge_events(cx));
    cx.run_until_parked();

    assert_eq!(shell_draws.get(), 0, "idle live Shell must not redraw");
    assert_eq!(side_draws.get(), 0, "idle live Sidebar must not redraw");
    assert_eq!(
        conv_draws.get(),
        0,
        "idle live Conversation must not redraw"
    );
    assert_eq!(comp_draws.get(), 0, "idle live Composer must not redraw");
    assert_eq!(store_events.get(), 0, "idle live Store must not emit");
    assert_eq!(http.requests().len(), http_before, "idle live HTTP count");
    assert_eq!(ws.outbound_count(), ws_before, "idle live WS count");
    assert!(!store.read_with(cx, |s, _| s.bridge().has_active_timer()));
    assert!(!store.read_with(cx, |s, _| s.has_pending_save()));

    // A transient TYPING_START arms the session timer, and MESSAGE_CREATE clears it.
    let ts = chrono::Utc::now().timestamp();
    ws.send_json(format!(
        r#"{{"op":0,"s":3,"t":"TYPING_START","d":{{"channel_id":"{TEST_CHAN_GENERAL}","guild_id":"{TEST_GUILD_ID}","user_id":"{TEST_OTHER_ID}","timestamp":{ts}}}}}"#
    ));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.bridge().has_active_timer())
    });

    ws.send_json(format!(
        r#"{{"op":0,"s":4,"t":"MESSAGE_CREATE","d":{{"id":"{TEST_MSG_1}","channel_id":"{TEST_CHAN_GENERAL}","guild_id":"{TEST_GUILD_ID}","author":{{"id":"{TEST_OTHER_ID}","username":"mika","global_name":"Mika"}},"content":"done typing","timestamp":"2026-12-29T01:00:00+00:00"}}}}"#
    ));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| !s.bridge().has_active_timer())
    });
    assert!(!guard.real_attempted());
}

// --- Call placement tests (recording sink only; zero real devices/network) ---

fn attach_recording_sink(
    shell: &Entity<Shell>,
    cx: &mut VisualTestContext,
) -> (
    Entity<crate::calls::CallCenter>,
    Rc<RefCell<Vec<aaacord_session::calls::contract::CallCmd>>>,
) {
    let sent = Rc::new(RefCell::new(Vec::new()));
    let log = sent.clone();
    let center = shell.read_with(cx, |s, _| s.voice.center.clone());
    center.update(cx, |c, cx| {
        c.connect(
            "demo".into(),
            Some(Box::new(move |cmd| log.borrow_mut().push(cmd))),
            cx,
        );
    });
    cx.run_until_parked();
    (center, sent)
}

fn add_voice_channel(store: &Entity<Store>, cx: &mut VisualTestContext) -> Id {
    let id = Id::from("studio/lounge");
    store.update(cx, |store, cx| {
        store.edit([StoreEvent::Sidebar], cx, |space, _| {
            let mut ch = aaacord_types::Channel::new(id.clone(), "Lounge", RoomKind::Voice);
            ch.guild_id = Some("studio".into());
            ch.access.join = true;
            ch.access.speak = true;
            ch.access.stream = true;
            space.add_channel("studio", ch);
            if let Some(room) = space.room_mut(&id) {
                room.listeners.clear();
                room.listeners.insert(
                    "demo".into(),
                    aaacord_types::VoiceMember {
                        id: "demo".into(),
                        name: "Local demo".into(),
                        avatar: None,
                        guild_id: Some("studio".into()),
                        guild_avatar: None,
                        muted: false,
                        deafened: false,
                        streaming: false,
                    },
                );
                room.listeners.insert(
                    "u-mika".into(),
                    aaacord_types::VoiceMember {
                        id: "u-mika".into(),
                        name: "Mika".into(),
                        avatar: None,
                        guild_id: Some("studio".into()),
                        guild_avatar: None,
                        muted: false,
                        deafened: false,
                        streaming: true,
                    },
                );
            }
        });
    });
    cx.run_until_parked();
    id
}

fn sample_call_state(
    target: aaacord_session::calls::contract::CallTarget,
    phase: aaacord_session::calls::contract::Phase,
) -> aaacord_session::calls::contract::CallState {
    aaacord_session::calls::contract::CallState {
        target,
        phase,
        started_at: Some(std::time::Instant::now()),
        latency_ms: Some(28),
        muted: false,
        deafened: false,
        server_muted: false,
        server_deafened: false,
        can_toggle_mic: true,
        can_toggle_deafen: true,
        speaking: false,
        ringing_out: false,
        participants: vec![
            aaacord_session::calls::contract::Participant {
                id: "demo".into(),
                speaking: true,
                muted: false,
                deafened: false,
                streaming: false,
                volume: 100,
            },
            aaacord_session::calls::contract::Participant {
                id: "u-mika".into(),
                speaking: false,
                muted: true,
                deafened: false,
                streaming: true,
                volume: 100,
            },
        ],
    }
}

fn sample_source(handle: isize, title: &str) -> aaacord_types::media::CaptureSource {
    aaacord_types::media::CaptureSource {
        kind: aaacord_types::media::CaptureKind::Window,
        handle,
        process: 1,
        title: title.into(),
        detail: "App".into(),
    }
}

#[gpui::test]
fn sidebar_mute_deafen_participants_and_direct_voice_join(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::{CallCmd, CallSnapshot, CallTarget, CallUpdate, Phase};
    use aaacord_state::sidebar::RowKind;

    let (shell, store, cx) = open(Settings::default(), cx);
    let voice_id = add_voice_channel(&store, cx);
    let (center, sent) = attach_recording_sink(&shell, cx);

    // Before a call: bottom-left mute/deafen toggle join_muted / join_deafened.
    cx.update(|_, cx| {
        call_actions::self_mute(&store, &center, cx);
    });
    assert!(store.read_with(cx, |s, _| s.settings().join_muted));
    cx.update(|_, cx| {
        call_actions::self_deafen(&store, &center, cx);
    });
    assert!(store.read_with(cx, |s, _| s.settings().join_deafened
        && s.settings().join_muted));
    assert!(
        sent.borrow().iter().all(|c| matches!(c, CallCmd::Cue(_))),
        "pre-call toggles only ask for their sound"
    );
    assert_eq!(sent.borrow().len(), 2);
    sent.borrow_mut().clear();

    // Clicking a voice channel row produces one direct JoinVoice command.
    let sidebar = shell.read_with(cx, |s, _| s.sidebar.clone());
    let voice_row = sidebar.read_with(cx, |s, _| {
        s.rows()
            .iter()
            .find(|r| r.id == voice_id)
            .cloned()
            .expect("voice channel row")
    });
    assert_eq!(
        sidebar::activation(&voice_row),
        Some(Cmd::JoinVoice(voice_id.clone()))
    );

    // Running JoinVoice sends CallCmd::Join with saved join_muted/join_deafened.
    run(&shell, Cmd::JoinVoice(voice_id.clone()), cx);
    assert!(sent.borrow().iter().any(|cmd| matches!(
        cmd,
        CallCmd::Join {
            target: CallTarget::Guild { channel, .. },
            options,
        } if channel == &voice_id && options.muted && options.deafened
    )));
    sent.borrow_mut().clear();

    // Once joined, sidebar participants reflect CallState without "(you)".
    let mut call = sample_call_state(
        CallTarget::Guild {
            guild: "studio".into(),
            channel: voice_id.clone(),
        },
        Phase::Ready,
    );
    call.muted = true;
    center.update(cx, |c, cx| {
        c.apply(
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call: Some(call),
                ..CallSnapshot::default()
            })),
            cx,
        );
    });
    cx.run_until_parked();

    let participants: Vec<_> = sidebar.read_with(cx, |s, _| {
        s.rows()
            .iter()
            .filter(|r| matches!(r.kind, RowKind::Participant { .. }))
            .cloned()
            .collect()
    });
    assert_eq!(participants.len(), 2);
    for p in &participants {
        assert!(!p.label.contains("(you)"), "no (you) label in sidebar");
    }
    let self_row = participants.iter().find(|p| &*p.id == "demo").unwrap();
    assert!(matches!(
        self_row.kind,
        RowKind::Participant {
            muted: true,
            speaking: false,
            ..
        }
    ));

    // During a call, self_mute / self_deafen send CallCmd instead of changing settings.
    cx.update(|_, cx| {
        call_actions::self_mute(&store, &center, cx);
        call_actions::self_deafen(&store, &center, cx);
    });
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Mute(false)))
    );
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Deafen(true)))
    );
}

#[gpui::test]
fn demo_mode_disables_call_controls_and_installs_empty_media_services(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let voice_id = add_voice_channel(&store, cx);
    let center = shell.read_with(cx, |s, _| s.voice.center.clone());
    assert!(!center.read_with(cx, |c, _| c.available()));
    assert!(cx.update(|_, cx| MediaServices::of(cx).loader.is_none()));
    assert!(cx.update(|_, cx| MediaServices::of(cx).engine.is_none()));

    // DM call button exists in demo mode and is disabled with a clear reason.
    run(&shell, Cmd::Open("dm/Mika".into()), cx);
    let has_dm_button = cx
        .update(|_, cx| crate::calls::start_call_button(&store, &center, "dm/Mika", cx).is_some());
    assert!(has_dm_button);
    let blocked = store.read_with(cx, |s, cx| {
        crate::calls::model::unavailable_reason(s, center.read(cx))
    });
    assert!(blocked.is_some());

    // Joining in demo mode never touches real transports.
    run(&shell, Cmd::JoinVoice(voice_id), cx);
    assert!(!store.read_with(cx, |s, _| s.guard().real_attempted()));
}

#[gpui::test]
fn locked_voice_channel_shows_locked_state_and_reports_when_joining(cx: &mut TestAppContext) {
    use crate::calls::actions::LOCKED_REASON;
    use aaacord_session::calls::contract::{CallCmd, CallSnapshot, CallTarget, CallUpdate, Phase};

    let (shell, store, cx) = open(Settings::default(), cx);
    let locked_id = Id::from("studio/locked-voice");
    store.update(cx, |store, cx| {
        store.edit([StoreEvent::Sidebar], cx, |space, _| {
            let mut channel = aaacord_types::Channel::new(
                locked_id.clone(),
                "Locked Voice",
                aaacord_types::RoomKind::Voice,
            );
            channel.guild_id = Some("studio".into());
            channel.access.join = false;
            space.add_channel("studio", channel);
        });
    });
    cx.run_until_parked();
    let (center, sent) = attach_recording_sink(&shell, cx);

    let (label, enabled) = shell.read_with(cx, |s, cx| {
        let store = s.store.read(cx);
        let rows: Vec<_> = s.sidebar.read(cx).rows().to_vec();
        let row = rows
            .iter()
            .find(|r| r.id == locked_id)
            .cloned()
            .expect("locked voice row");
        assert!(row.locked);
        let mut table = Table::default();
        let joinable = store
            .room(&locked_id)
            .is_some_and(|room| call_actions::can_switch(s.voice.center.read(cx), room));
        let entries = commands::row_menu(
            &row,
            &rows,
            store.settings(),
            store.workspace(),
            store.layout(),
            joinable,
            &mut table,
        );
        entries
            .into_iter()
            .find_map(|entry| match entry {
                crate::ui::MenuEntry::Item(item) if item.label == "Join voice (Locked)" => {
                    Some((item.label.to_string(), item.enabled))
                }
                _ => None,
            })
            .expect("locked join entry")
    });
    assert_eq!(label, "Join voice (Locked)");
    assert!(!enabled);

    // Out of a call: no Join is sent and the status bar explains why.
    run(&shell, Cmd::JoinVoice(locked_id.clone()), cx);
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Join { .. }))
    );
    assert_eq!(
        shell.read_with(cx, |s, cx| s.status.read(cx).notice().map(str::to_owned)),
        Some(LOCKED_REASON.to_owned())
    );

    // While connected to another call: still locked, still no Join.
    let call = sample_call_state(
        CallTarget::Guild {
            guild: "studio".into(),
            channel: Id::from("studio/lounge"),
        },
        Phase::Ready,
    );
    center.update(cx, |c, cx| {
        c.apply(
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call: Some(call),
                ..CallSnapshot::default()
            })),
            cx,
        );
    });
    cx.run_until_parked();
    sent.borrow_mut().clear();
    run(&shell, Cmd::JoinVoice(locked_id.clone()), cx);
    assert!(
        !sent
            .borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Join { .. }))
    );
    assert_eq!(
        shell.read_with(cx, |s, cx| s.status.read(cx).notice().map(str::to_owned)),
        Some(LOCKED_REASON.to_owned())
    );
}

#[gpui::test]
fn dm_header_call_button_starts_private_call(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::{CallCmd, CallTarget};

    let (shell, store, cx) = open(Settings::default(), cx);
    let (center, sent) = attach_recording_sink(&shell, cx);
    run(&shell, Cmd::Open("dm/Mika".into()), cx);
    assert!(cx.update(|_, cx| {
        crate::calls::start_call_button(&store, &center, "dm/Mika", cx).is_some()
    }));
    cx.update(|_, cx| {
        assert!(call_actions::join(&store, &center, "dm/Mika", cx));
    });
    assert!(sent.borrow().iter().any(|cmd| matches!(
        cmd,
        CallCmd::Join {
            target: CallTarget::Private { channel },
            ..
        } if &**channel == "dm/Mika"
    )));
}

#[gpui::test]
fn mixer_golive_viewer_lifecycle_and_stop_commands(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::{
        CallCmd, CallSnapshot, CallTarget, CallUpdate, Phase, StreamPhase, StreamState,
    };

    let settings = Settings {
        open_mixer: true,
        ..Settings::default()
    };
    let (shell, store, cx) = open(settings, cx);
    let voice_id = add_voice_channel(&store, cx);
    let (center, sent) = attach_recording_sink(&shell, cx);

    // Dock mixer as Tab, Right, Below; verify single instance.
    store.update(cx, |s, cx| {
        s.edit([], cx, |_, l| l.mixer_placement = "Tab".into());
    });
    let call = sample_call_state(
        CallTarget::Guild {
            guild: "studio".into(),
            channel: voice_id.clone(),
        },
        Phase::Ready,
    );
    center.update(cx, |c, cx| {
        c.apply(
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call: Some(call.clone()),
                ..CallSnapshot::default()
            })),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.voice.mixer.is_open()
        && s.voice.tab == Some(voice::Kind::Mixer)));

    // Calling open_mixer again keeps the same instance.
    let first_mixer = shell.read_with(cx, |s, _| s.voice.mixer.view());
    cx.update(|_, cx| shell.update(cx, |s, cx| s.open_mixer(cx)));
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s.voice.mixer.view()),
        first_mixer
    );

    // Move mixer to Right and Below.
    for placement in ["Right", "Below"] {
        cx.update(|_, cx| {
            shell.update(cx, |s, cx| {
                s.close_mixer(cx);
                s.store.update(cx, |st, cx| {
                    st.edit([], cx, |_, l| l.mixer_placement = placement.into());
                });
                s.open_mixer(cx);
            });
        });
        cx.run_until_parked();
        assert!(shell.read_with(cx, |s, _| s.voice.mixer.is_open()));
    }

    // Viewer docked as Tab sends StopWatching on close.
    store.update(cx, |s, cx| {
        s.edit([], cx, |_, l| l.stream_placement = "Tab".into());
    });
    cx.update(|_, cx| {
        shell.update(cx, |s, cx| s.watch_stream("u-mika".into(), cx));
    });
    cx.run_until_parked();
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Watch { owner } if &**owner == "u-mika"))
    );
    assert!(shell.read_with(cx, |s, _| s.voice.viewer.is_open()));
    sent.borrow_mut().clear();
    cx.update(|_, cx| {
        shell.update(cx, |s, cx| s.close_viewer(false, cx));
    });
    cx.run_until_parked();
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::StopWatching { owner: None }))
    );

    // Go Live preview sends Preview on choose and StopPreview on shutdown.
    let src = sample_source(42, "Editor");
    let golive = cx.update(|window, cx| {
        let s = store.read(cx).settings().clone();
        cx.new(|cx| crate::video::GoLiveView::new(center.clone(), &s, window, cx))
    });
    sent.borrow_mut().clear();
    cx.update(|window, cx| {
        golive.update(cx, |v, cx| v.chosen(src.clone(), window, cx));
    });
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Preview { source, .. } if source.handle == 42))
    );
    sent.borrow_mut().clear();
    cx.update(|_, cx| {
        golive.update(cx, |v, cx| v.shutdown(cx));
    });
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::StopPreview))
    );

    // Reopening Go Live while sharing adopts StreamState::source name.
    center.update(cx, |c, cx| {
        c.apply(
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call: Some(call),
                sharing: Some(StreamState {
                    owner: "demo".into(),
                    phase: StreamPhase::Live,
                    source: Some(src.clone()),
                    sound: false,
                    viewers: vec![],
                    size: Some((1280, 720)),
                }),
                ..CallSnapshot::default()
            })),
            cx,
        );
    });
    let reopened = cx.update(|window, cx| {
        let s = store.read(cx).settings().clone();
        cx.new(|cx| crate::video::GoLiveView::new(center.clone(), &s, window, cx))
    });
    assert_eq!(
        reopened.read_with(cx, |v, _| v.source().map(|s| s.title.to_string())),
        Some("Editor".into())
    );
}

#[gpui::test]
fn ptt_key_down_up_blur_repeat_typing_and_focus_reporting(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::{CallCmd, CallSnapshot, CallTarget, CallUpdate, Phase};
    use aaacord_state::{settings::MicMode, shortcuts::Key};

    let mut settings = Settings::default();
    settings.audio.mode = MicMode::PushToTalk;
    settings.audio.talk_key = Key::F8;
    let (shell, store, cx) = open(settings, cx);
    let voice_id = add_voice_channel(&store, cx);
    let (center, sent) = attach_recording_sink(&shell, cx);
    center.update(cx, |c, cx| {
        c.apply(
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call: Some(sample_call_state(
                    CallTarget::Guild {
                        guild: "studio".into(),
                        channel: voice_id,
                    },
                    Phase::Ready,
                )),
                ..CallSnapshot::default()
            })),
            cx,
        );
    });
    cx.run_until_parked();

    let held = Rc::new(RefCell::new(Vec::<Key>::new()));
    let probe_keys = held.clone();
    shell.update(cx, |s, _| {
        s.set_talk_probe(Rc::new(move || probe_keys.borrow().clone()));
    });
    sent.borrow_mut().clear();

    // Normal typing key never triggers Talk.
    let letter = KeyDownEvent {
        keystroke: Keystroke::parse("b").unwrap(),
        is_held: false,
        prefer_character_input: true,
    };
    assert!(!cx.update(|_, cx| shell.update(cx, |s, cx| s.talk_down(&letter, cx))));
    assert!(sent.borrow().is_empty());

    // F8 down sends Talk(true); auto-repeat sends nothing; release sends Talk(false).
    *held.borrow_mut() = vec![Key::F8];
    let down = KeyDownEvent {
        keystroke: Keystroke::parse("f8").unwrap(),
        is_held: false,
        prefer_character_input: false,
    };
    let repeat = KeyDownEvent {
        keystroke: Keystroke::parse("f8").unwrap(),
        is_held: true,
        prefer_character_input: false,
    };
    assert!(cx.update(|_, cx| shell.update(cx, |s, cx| s.talk_down(&down, cx))));
    assert!(cx.update(|_, cx| shell.update(cx, |s, cx| s.talk_down(&repeat, cx))));
    assert_eq!(
        sent.borrow()
            .iter()
            .filter(|c| matches!(c, CallCmd::Talk(true)))
            .count(),
        1
    );
    held.borrow_mut().clear();
    cx.update(|_, cx| shell.update(cx, |s, cx| s.talk_up("f8", cx)));
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Talk(false)))
    );

    // Losing focus stops talking and updates Shell focus tracking / Store call_focus.
    sent.borrow_mut().clear();
    *held.borrow_mut() = vec![Key::F8];
    assert!(cx.update(|_, cx| shell.update(cx, |s, cx| s.talk_down(&down, cx))));
    let wid = cx.update(|window, _| window.window_handle().window_id());
    cx.update(|_, cx| shell.update(cx, |s, cx| s.window_focus(wid, true, cx)));
    assert!(shell.read_with(cx, |s, _| s.has_focus()));
    cx.update(|_, cx| shell.update(cx, |s, cx| s.window_focus(wid, false, cx)));
    assert!(!shell.read_with(cx, |s, _| s.has_focus()));
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::Talk(false)))
    );
    assert!(Key::F8.talk_virtual_key().is_some());
}

#[gpui::test]
fn preferences_voice_page_apply_and_cancel_semantics(cx: &mut TestAppContext) {
    init(cx);
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let center = cx.new(|_| crate::calls::CallCenter::default());
    center.update(cx, |c, cx| {
        c.connect("demo".into(), Some(Box::new(|_| {})), cx);
    });
    store.update(cx, |s, cx| s.attach_calls(center, cx));
    let given = store.clone();
    let (prefs, cx) = cx.add_window_view(|window, cx| Preferences::new(given, window, cx));

    cx.update(|window, cx| {
        prefs.update(cx, |p, cx| p.show_page(PreferencesPage::Voice, window, cx));
    });
    let voice = prefs.read_with(cx, |p, _| p.voice_page().cloned().expect("voice page"));

    // Edit both shell and voice drafts; neither hits store until Apply.
    let initial_gain = store.read_with(cx, |s, _| s.settings().audio.gain);
    let initial_compact = store.read_with(cx, |s, _| s.settings().compact);
    prefs.update(cx, |p, cx| p.edit(cx, |d| d.compact = !initial_compact));
    voice.update(cx, |v, cx| v.edit(cx, |d| d.audio.gain = 150));
    assert_eq!(
        store.read_with(cx, |s, _| s.settings().audio.gain),
        initial_gain
    );
    assert_eq!(
        store.read_with(cx, |s, _| s.settings().compact),
        initial_compact
    );

    // Reset (Cancel) drops voice draft changes.
    assert!(voice.read_with(cx, |v, cx| v.dirty(cx)));
    voice.update(cx, |v, cx| v.reset(cx));
    assert!(!voice.read_with(cx, |v, cx| v.dirty(cx)));

    // Edit both again, mutate sidebar externally, then Apply: shell applies first, voice second,
    // and unrelated live fields stay intact.
    voice.update(cx, |v, cx| v.edit(cx, |d| d.audio.gain = 140));
    store.update(cx, |s, cx| s.configure(cx, |st| st.sidebar = 311.));
    assert!(prefs.update(cx, |p, cx| p.apply(cx)));
    store.read_with(cx, |s, _| {
        assert_eq!(s.settings().compact, !initial_compact);
        assert_eq!(s.settings().audio.gain, 140);
        assert_eq!(s.settings().sidebar, 311.);
    });
}

#[gpui::test]
fn composer_memo_button_and_panel_play_stop_and_attach_stage_only(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::{CallCmd, CallUpdate};
    use aaacord_state::workspace::UploadSource;

    let (shell, store, cx) = open(Settings::default(), cx);
    let room_id = Id::from("studio/general");
    run(&shell, Cmd::Open(room_id.clone()), cx);
    let (center, sent) = attach_recording_sink(&shell, cx);
    let composer = shell.read_with(cx, |s, _| {
        s.rooms.get(&room_id).expect("room views").composer.clone()
    });
    store.update(cx, |s, cx| {
        s.edit([StoreEvent::Composer(room_id.clone())], cx, |space, _| {
            if let Some(r) = space.room_mut(&room_id) {
                r.channel.access.memo = true;
                r.draft.clear();
                r.uploads.clear();
            }
        });
    });

    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_memo(window, cx)));
    let panel = composer.read_with(cx, |c, _| c.memo_panel().expect("memo panel"));

    // Record -> Ready -> PlayMemo -> StopMemo -> PlayMemo -> Attach (stops playback, stages only).
    panel.update(cx, |p, cx| p.record(cx));
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::RecordMemo))
    );
    let data: Arc<[u8]> = Arc::from(vec![1u8, 2, 3, 4]);
    let waveform: Arc<[u8]> = Arc::from(vec![10u8; 16]);
    center.update(cx, |c, cx| {
        c.apply(
            CallUpdate::Memo {
                data: data.clone(),
                seconds: 1.5,
                waveform,
            },
            cx,
        );
    });
    cx.run_until_parked();
    assert!(matches!(
        panel.read_with(cx, |p, _| p.state().clone()),
        crate::calls::memo::MemoState::Ready(_)
    ));

    sent.borrow_mut().clear();
    panel.update(cx, |p, cx| p.toggle_play(cx));
    assert!(
        sent.borrow()
            .iter()
            .any(|c| matches!(c, CallCmd::PlayMemo(_)))
    );
    sent.borrow_mut().clear();
    panel.update(cx, |p, cx| p.toggle_play(cx));
    assert!(sent.borrow().iter().any(|c| matches!(c, CallCmd::StopMemo)));

    let before_messages = store.read_with(cx, |s, _| s.room(&room_id).unwrap().messages.len());
    sent.borrow_mut().clear();
    panel.update(cx, |p, cx| p.toggle_play(cx));
    panel.update(cx, |p, cx| p.attach(cx));
    assert!(sent.borrow().iter().any(|c| matches!(c, CallCmd::StopMemo)));
    store.read_with(cx, |s, _| {
        let r = s.room(&room_id).unwrap();
        assert_eq!(
            r.messages.len(),
            before_messages,
            "memo must never auto-send"
        );
        assert!(r.send_queue.is_empty());
        assert_eq!(r.uploads.len(), 1);
        assert!(matches!(r.uploads[0].source, UploadSource::Memo { .. }));
    });
}

#[gpui::test]
fn lightbox_favorite_gif_and_media_library_events_work_in_shell(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let item = crate::video::MediaItem::new(
        "pic-1",
        "Sample",
        crate::messages::parts::MediaKind::Picture,
        crate::video::Location::Missing,
    );
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_lightbox(vec![item], 0, std::collections::HashSet::new(), window, cx);
        });
    });
    assert!(shell.read_with(cx, |s, _| s.lightbox_view().is_some()));

    let gif = aaacord_content::links::MessageGif {
        url: "https://media.tenor.example/wave.gif".into(),
        preview_url: "https://media.tenor.example/wave.webp".into(),
        title: "Wave".into(),
        tags: ["wave", "hi"],
        width: 200,
        height: 200,
    };
    cx.update(|_, cx| shell.update(cx, |s, cx| s.favorite_gif(&gif, cx)));
    let favs = store.read_with(cx, |s, _| {
        crate::live::models::load_gif_favorites(s.settings())
    });
    assert_eq!(favs, vec![gif.url.clone()]);

    cx.update(|window, cx| shell.update(cx, |s, cx| s.open_media_library(window, cx)));
    assert!(shell.read_with(cx, |s, _| s.media_library_view().is_some()));

    cx.update(|_, cx| shell.update(cx, |s, cx| s.favorite_gif(&gif, cx)));
    let favs = store.read_with(cx, |s, _| {
        crate::live::models::load_gif_favorites(s.settings())
    });
    assert!(favs.is_empty());
}

#[gpui::test]
fn pinned_messages_popout_opens_retargets_jumps_and_unpins_offline(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let room_a = Id::from("studio/general");
    let room_b = Id::from("studio/announcements");
    assert_eq!(header::HEIGHT, 31.);

    store.update(cx, |s, cx| {
        s.edit([StoreEvent::Sidebar], cx, |space, _| {
            if let Some(r) = space.room_mut(&room_a) {
                let mut p = aaacord_types::Post::new(
                    "pin-a",
                    "mika",
                    "Mika",
                    "Pinned in general",
                    chrono::Utc::now(),
                );
                p.pinned = true;
                r.messages.push(Arc::new(p));
            }
            if let Some(r) = space.room_mut(&room_b) {
                let mut p = aaacord_types::Post::new(
                    "pin-b",
                    "nico",
                    "nico",
                    "Pinned in announcements",
                    chrono::Utc::now(),
                );
                p.pinned = true;
                r.messages.push(Arc::new(p));
            }
        });
    });

    // Open in room_a.
    run(&shell, Cmd::Open(room_a.clone()), cx);
    run(&shell, Cmd::Pins, cx);
    cx.run_until_parked();
    let pinned_view = shell
        .read_with(cx, |s, _| s.pinned.view())
        .expect("pinned pop-out window open");
    assert_eq!(
        pinned_view.read_with(cx, |v, _| v.room().clone()),
        room_a,
        "pop-out targets active channel"
    );

    // Switch channel and run Cmd::Pins again -> retargets existing single window.
    run(&shell, Cmd::Open(room_b.clone()), cx);
    run(&shell, Cmd::Pins, cx);
    cx.run_until_parked();
    let same_view = shell
        .read_with(cx, |s, _| s.pinned.view())
        .expect("pinned pop-out stays open");
    assert_eq!(same_view.entity_id(), pinned_view.entity_id());
    assert_eq!(same_view.read_with(cx, |v, _| v.room().clone()), room_b);

    // Jump emits StoreEvent::Reveal and switches back to room_a.
    let reveals = Rc::new(RefCell::new(Vec::new()));
    let log = reveals.clone();
    cx.update(|_, cx| {
        cx.subscribe(&store, move |_, event: &StoreEvent, _| {
            if let StoreEvent::Reveal { room, message } = event {
                log.borrow_mut().push((room.clone(), message.clone()));
            }
        })
        .detach();
    });
    pinned_view.update(cx, |_, cx| {
        cx.emit(crate::shell::pinned::PinnedEvent::Jump {
            room: room_a.clone(),
            message: Id::from("pin-a"),
        });
    });
    cx.run_until_parked();
    assert_eq!(
        store.read_with(cx, |s, _| s.workspace().current_id().cloned()),
        Some(room_a.clone())
    );
    assert_eq!(*reveals.borrow(), vec![(room_a.clone(), Id::from("pin-a"))]);

    // Unpin in demo mutates local post without touching any network transport.
    pinned_view.update(cx, |_, cx| {
        cx.emit(crate::shell::pinned::PinnedEvent::Unpin {
            room: room_a.clone(),
            message: Id::from("pin-a"),
        });
    });
    cx.run_until_parked();
    assert!(store.read_with(cx, |s, _| {
        s.room(&room_a)
            .unwrap()
            .messages
            .iter()
            .find(|p| &*p.id == "pin-a")
            .is_some_and(|p| !p.pinned)
    }));
}

#[gpui::test]
fn preferences_addons_tab_draft_apply_defaults_and_open_cmd(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    run(&shell, Cmd::OpenAddons, cx);
    cx.run_until_parked();
    let addons = shell
        .read_with(cx, |s, _| s.addons.view())
        .expect("add-ons window opened by Cmd::OpenAddons");
    // Preferences is a different window and was not opened.
    assert!(shell.read_with(cx, |s, _| s.preferences.view().is_none()));
    assert_eq!(addons.read_with(cx, |a, _| a.open_addon()), None);

    // Edit all 6 add-ons + logger filters; nothing changes until Apply.
    addons.update(cx, |p, cx| {
        p.edit(cx, |d| {
            d.message_log = true;
            d.log_edits = false;
            d.log_deletes = false;
            d.log_bots = true;
            d.log_own_messages = false;
            d.silent_messages = true;
            d.anonymise_uploads = true;
            d.reveal_all_spoilers = true;
            d.view_raw = true;
            d.call_timer = true;
        });
    });
    store.read_with(cx, |s, _| {
        assert!(!s.settings().message_log);
        assert!(!s.settings().call_timer);
    });

    // Apply writes all 6 add-ons including call_timer (not clobbered by copy_voice_settings).
    assert!(addons.update(cx, |p, cx| p.apply(cx)));
    store.read_with(cx, |s, _| {
        let st = s.settings();
        assert!(st.message_log);
        assert!(!st.log_edits);
        assert!(!st.log_deletes);
        assert!(st.log_bots);
        assert!(!st.log_own_messages);
        assert!(st.silent_messages);
        assert!(st.anonymise_uploads);
        assert!(st.reveal_all_spoilers);
        assert!(st.view_raw);
        assert!(st.call_timer);
    });

    // Voice & video opens Preferences beside it, on that page.
    run(&shell, Cmd::VoiceSettings, cx);
    cx.run_until_parked();
    let prefs = shell
        .read_with(cx, |s, _| s.preferences.view())
        .expect("preferences window");
    assert_eq!(prefs.read_with(cx, |p, _| p.page()), PreferencesPage::Voice);
    // Asking for the add-ons again brings the same window forward, draft and all.
    run(&shell, Cmd::OpenAddons, cx);
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s.addons.view().map(|view| view.entity_id())),
        Some(addons.entity_id())
    );

    // Restore defaults clears all add-on toggles and resets logger filters in the draft.
    addons.update(cx, |p, cx| p.restore_defaults(cx));
    addons.read_with(cx, |p, _| {
        let d = p.draft();
        assert!(!d.message_log);
        assert!(d.log_edits && d.log_deletes && !d.log_bots && d.log_own_messages);
        assert!(!d.silent_messages);
        assert!(!d.anonymise_uploads);
        assert!(!d.reveal_all_spoilers);
        assert!(!d.view_raw);
        assert!(!d.call_timer);
    });
}

#[gpui::test]
fn opt11_away_after_idle_timer_matches_perf_checks(cx: &mut TestAppContext) {
    struct FakeIdle(Arc<std::sync::atomic::AtomicU64>);
    impl crate::shell::idle::IdleProbe for FakeIdle {
        fn idle_duration(&self) -> Option<std::time::Duration> {
            Some(std::time::Duration::from_secs(
                self.0.load(std::sync::atomic::Ordering::Relaxed),
            ))
        }
    }

    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, guard, cx) = open_live(http, sockets, cx);
    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .expect("injected connect");
    });
    ws.send_json(synthetic_hello_with_interval(150_000));
    ws.send_json(synthetic_ready());
    ws.send_json(synthetic_ready_supplemental());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            s.controller_state() == aaacord_session::ControllerState::Live
        })
    });

    let idle_secs = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let watcher = crate::shell::idle::IdleWatcher::with_interval(
        Arc::new(FakeIdle(idle_secs.clone())),
        std::time::Duration::from_secs(15),
    );
    shell.update(cx, |s, cx| {
        s.set_idle_watcher_for_test(watcher, true, cx);
    });
    cx.run_until_parked();

    // Online + away_after == 0 -> zero idle timer.
    assert!(
        !shell.read_with(cx, |s, _| s.has_active_idle_timer()),
        "online status without away timer must run zero idle timers"
    );

    // Enable away_after = 15 -> timer arms, crossing threshold emits effective Idle while
    // keeping settings.presence == Online.
    store.update(cx, |s, cx| {
        s.configure(cx, |st| {
            st.presence = aaacord_types::UserStatus::Online;
            st.away_after = 15;
        });
    });
    cx.run_until_parked();
    assert!(
        shell.read_with(cx, |s, _| s.has_active_idle_timer()),
        "away_after = 15 must arm the idle watcher timer"
    );

    idle_secs.store(15 * 60, std::sync::atomic::Ordering::Relaxed);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(15));
    cx.run_until_parked();
    assert_eq!(
        store.read_with(cx, |s, _| s.settings().presence),
        aaacord_types::UserStatus::Online,
        "auto-away must never mutate settings.presence"
    );
    assert_eq!(
        shell.read_with(cx, |s, _| s.idle.last_emitted()),
        Some(aaacord_types::UserStatus::Idle)
    );

    // Activity drops idle duration -> effective status returns to Online.
    idle_secs.store(5, std::sync::atomic::Ordering::Relaxed);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(15));
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s.idle.last_emitted()),
        Some(aaacord_types::UserStatus::Online)
    );

    // Settled status + away_after == 0 -> timer stops immediately.
    store.update(cx, |s, cx| {
        s.configure(cx, |st| {
            st.away_after = 0;
            st.presence = aaacord_types::UserStatus::DoNotDisturb;
        });
    });
    cx.run_until_parked();
    assert!(
        !shell.read_with(cx, |s, _| s.has_active_idle_timer()),
        "idle timer must stop for settled status with away_after = 0"
    );
    let _ = guard;
}

#[gpui::test]
fn tiling_split_swap_tools_dock_and_restore(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let room_a = Id::from("studio/general");
    let room_b = Id::from("studio/announcements");
    let room_c = Id::from("studio/gameplay");

    run(&shell, Cmd::Open(room_a.clone()), cx);
    run(&shell, Cmd::SplitRight(Some(room_b.clone())), cx);
    assert!(shell.read_with(cx, |s, _| s.tiling.is_split()));
    assert_eq!(
        shell.read_with(cx, |s, _| s.tiling.arrangement()),
        crate::shell::tiling::Arrangement::SplitRight
    );

    run(&shell, Cmd::SplitBelow(Some(room_c.clone())), cx);
    assert_eq!(
        shell.read_with(cx, |s, _| s.tiling.arrangement()),
        crate::shell::tiling::Arrangement::RightThenBelow
    );

    // Swap secondary split room with primary.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.swap_split_pane(false, window, cx));
    });
    assert_eq!(
        store.read_with(cx, |s, _| s.workspace().current_id().cloned()),
        Some(room_b.clone())
    );

    // Dock tools and close splits cleanly.
    run(&shell, Cmd::DockTools { below: false }, cx);
    assert!(shell.read_with(cx, |s, _| s.tiling.contains_tools()));
    assert_eq!(
        store.read_with(cx, |s, _| s
            .layout()
            .split_room_id
            .as_deref()
            .map(str::to_owned)),
        Some(crate::shell::tiling::TOOLS_ID.to_owned())
    );

    // Restore a fresh Shell from the saved layout.
    let saved_settings = store.read_with(cx, |s, _| s.settings().clone());
    let (restored, _, _) = open(saved_settings, cx);
    assert!(restored.read_with(cx, |s, _| s.tiling.contains_tools()));

    run(&shell, Cmd::CloseSplit, cx);
    run(&shell, Cmd::CloseSplit, cx);
    assert!(!shell.read_with(cx, |s, _| s.tiling.is_split()));
}

#[gpui::test]
fn message_log_window_records_clears_and_redirects_when_disabled(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    // Disabled -> redirects to the logger in the Add-ons window.
    run(&shell, Cmd::OpenMessageLog, cx);
    cx.run_until_parked();
    let addons = shell
        .read_with(cx, |s, _| s.addons.view())
        .expect("add-ons opened");
    assert_eq!(
        addons.read_with(cx, |a, _| a.open_addon()),
        Some("message-logger")
    );

    // Enable message logger and record edit/delete.
    store.update(cx, |s, cx| s.configure(cx, |st| st.message_log = true));
    let before = aaacord_types::Post::new("m1", "u2", "Mika", "old text", chrono::Utc::now());
    store.update(cx, |s, cx| {
        s.record_message_change("#general", &before, Some("new text"), false, cx);
        s.record_message_change("#general", &before, None, false, cx);
    });
    assert_eq!(store.read_with(cx, |s, _| s.message_log().len()), 2);

    run(&shell, Cmd::OpenMessageLog, cx);
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.message_log.view().is_some()));

    store.update(cx, |s, cx| s.clear_message_log(cx));
    assert!(store.read_with(cx, |s, _| s.message_log().is_empty()));

    // Turning off message_log clears recorded entries automatically.
    store.update(cx, |s, cx| {
        s.record_message_change("#general", &before, None, false, cx);
        assert_eq!(s.message_log().len(), 1);
        s.configure(cx, |st| st.message_log = false);
        assert!(s.message_log().is_empty());
    });
}

#[gpui::test]
fn message_log_retention_persists_or_clears_on_close(cx: &mut TestAppContext) {
    use aaacord_state::settings::MessageLogRetention;

    struct TempDir(std::path::PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicUsize = AtomicUsize::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "houki-shell-message-log-test-{}-{id}",
                std::process::id()
            ));
            std::fs::create_dir_all(&dir).expect("temp test directory");
            Self(dir)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    let before = aaacord_types::Post::new("m1", "u2", "Mika", "old text", chrono::Utc::now());
    let persisted = Settings {
        message_log: true,
        message_log_retention: MessageLogRetention::Days7,
        ..Settings::default()
    };

    // Persistent retention writes the log beside settings and reloads it.
    let dir = TempDir::new();
    let settings_path = dir.0.join("workspace.json");
    let log_path = settings_path.with_file_name("message_log.json");
    let store = cx.new(|_| Store::demo(persisted.clone(), Some(settings_path.clone())));
    store.update(cx, |s, cx| {
        s.record_message_change("#general", &before, Some("new text"), false, cx);
        assert_eq!(s.message_log().len(), 1);
        s.save_now().expect("save settings and log");
    });
    assert!(log_path.exists());
    let fresh = cx.new(|_| Store::demo(persisted, Some(settings_path.clone())));
    fresh.read_with(cx, |s, _| {
        assert_eq!(s.message_log().len(), 1);
        assert!(s.message_log()[0].contains("old text"));
        assert!(s.message_log()[0].contains("new text"));
    });

    // Session-only retention leaves no file and starts empty next time.
    let session = Settings {
        message_log: true,
        message_log_retention: MessageLogRetention::OnClose,
        ..Settings::default()
    };
    let dir = TempDir::new();
    let settings_path = dir.0.join("workspace.json");
    let log_path = settings_path.with_file_name("message_log.json");
    let store = cx.new(|_| Store::demo(session.clone(), Some(settings_path.clone())));
    store.update(cx, |s, cx| {
        s.record_message_change("#general", &before, Some("new text"), false, cx);
        assert_eq!(s.message_log().len(), 1);
        s.save_now().expect("save settings");
    });
    assert!(!log_path.exists());
    let fresh = cx.new(|_| Store::demo(session, Some(settings_path)));
    fresh.read_with(cx, |s, _| assert!(s.message_log().is_empty()));
}

#[gpui::test]
fn non_interactive_shell_suppresses_tray_and_alerts(cx: &mut TestAppContext) {
    let settings = Settings {
        minimize_to_tray: true,
        close_to_tray: true,
        popup: true,
        flash: true,
        tray_notify: true,
        notify_sound: true,
        ..Settings::default()
    };
    let (shell, _, cx) = open(settings.clone(), cx);
    assert!(!shell.read_with(cx, |s, _| s.interactive));
    assert!(!shell.read_with(cx, |s, _| s.tray.is_active()));
    assert!(!shell.read_with(cx, |s, cx| s.should_hide_on_close(cx)));

    shell.update(cx, |s, cx| {
        let payload = crate::shell::alerts::format_alert(
            &settings,
            "Houki",
            None,
            "Houki",
            "Test notification",
            false,
        );
        s.dispatch_alert(&settings, false, payload, cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.toast.view().is_none()));
}

#[gpui::test]
fn single_pane_conversation_has_full_viewport_height(cx: &mut TestAppContext) {
    let (shell, _store, cx) = open(Settings::default(), cx);
    cx.update(|window, cx| {
        window.resize(gpui::size(px(1024.), px(754.)));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    let bounds = shell
        .read_with(cx, |s, cx| {
            s.conversation().map(|c| c.read(cx).viewport_bounds(cx))
        })
        .expect("open conversation");
    assert!(
        bounds.size.height > px(400.) && bounds.size.width > px(500.),
        "single-pane conversation collapsed: {bounds:?}"
    );
}

#[gpui::test]
fn threads_are_disabled_and_blocked_in_direct_messages(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let guild_room_allows = store.read_with(cx, |s, _| {
        s.room("studio/pixel-art").is_some_and(header::has_threads)
    });
    assert!(guild_room_allows);

    run(&shell, Cmd::Open("dm/Mika".into()), cx);
    assert_eq!(current(&store, cx), "dm/Mika");
    let dm_allows = store.read_with(cx, |s, _| {
        s.room("dm/Mika").is_some_and(header::has_threads)
    });
    assert!(!dm_allows);

    let threads_menu_enabled = store.read_with(cx, |s, _| {
        let mut table = Table::default();
        let entries = commands::menu(
            2,
            s.settings(),
            s.workspace(),
            &commands::VoiceMenu::default(),
            false,
            &mut table,
        );
        entries.into_iter().find_map(|entry| match entry {
            crate::ui::MenuEntry::Item(item) if item.label == "Threads…" => Some(item.enabled),
            _ => None,
        })
    });
    assert_eq!(threads_menu_enabled, Some(false));

    run(&shell, Cmd::ToggleThreads, cx);
    assert!(
        !shell.read_with(cx, |s, _| matches!(
            s.modal,
            Some(overlays::ModalOverlay::ThreadDrawer(..))
        )),
        "ThreadDrawer must not open in a DM"
    );
    run(&shell, Cmd::OpenCreateThread, cx);
    assert!(
        !shell.read_with(cx, |s, _| matches!(
            s.modal,
            Some(overlays::ModalOverlay::CreateThread(..))
        )),
        "CreateThreadDialog must not open in a DM"
    );

    let dock = cx.update(|_, cx| cx.new(|_| tiling::ToolsDock::new()));
    dock.update(cx, |d, cx| {
        d.set_context(true, false, commands::VoiceMenu::default(), cx);
    });
    assert_eq!(
        dock.read_with(cx, |d, _| d.is_tool_enabled("tool-threads")),
        Some(false)
    );
}

struct DropCounter(Arc<AtomicUsize>);

impl Drop for DropCounter {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

struct BlockingQrRunner {
    started: Arc<AtomicUsize>,
    dropped: Arc<AtomicUsize>,
}

impl QrRunner for BlockingQrRunner {
    fn run<'a>(
        &'a self,
        update: &'a (dyn Fn(RemoteAuthUpdate) + Send + Sync),
        mut cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<Secret, RemoteAuthError>> {
        self.started.fetch_add(1, Ordering::SeqCst);
        update(RemoteAuthUpdate::WaitingForScan {
            fingerprint: "fp-test".into(),
            url: "https://discord.com/ra/test".into(),
        });
        let dropped = self.dropped.clone();
        Box::pin(async move {
            let _guard = DropCounter(dropped);
            while cancel.changed().await.is_ok() {
                if *cancel.borrow() {
                    break;
                }
            }
            Err(RemoteAuthError {
                stage: RemoteAuthStage::Canceled,
                message: "Canceled.".into(),
                rate_limited: false,
                challenge: false,
                retry_after: None,
            })
        })
    }
}

#[gpui::test]
fn live_interactive_seeds_demo_without_timers_and_supports_mfa_and_qr_signin(
    cx: &mut TestAppContext,
) {
    let temp = std::env::temp_dir().join(format!(
        "aaacord-live-auth-test-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    std::fs::create_dir_all(&temp).expect("temp dir");
    let accounts_path = temp.join("workspace.json.accounts");
    // Never the real keyring.
    #[cfg(target_os = "linux")]
    aaacord_net::accounts::set_key_source(Arc::new(aaacord_net::accounts::MemoryKeys::default()));

    let http = Arc::new(FakeHttp::new(|req| {
        if req.url.contains("/auth/login") {
            (
                200,
                r#"{"mfa":true,"ticket":"tkt-secret-123","login_instance_id":"inst-1","totp":true,"backup":false,"sms":false}"#.into(),
            )
        } else if req.url.contains("/auth/mfa/totp") {
            (200, r#"{"token":"fake-token-mfa"}"#.into())
        } else {
            (200, "{}".into())
        }
    }));
    let (sockets, ws) = FakeSockets::pair();
    init(cx);
    let guard = Arc::new(TransportGuard::injected(Transports { http, sockets }));
    let g = guard.clone();
    let acc = accounts_path.clone();
    let store = cx.new(|_| Store::live_interactive(Settings::default(), None, g, Some(acc)));
    let given = store.clone();
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::new(given, window, cx));
    cx.run_until_parked();

    assert!(store.read_with(cx, |s, _| s.workspace().is_demo()));
    assert!(!store.read_with(cx, |s, _| s.bridge().has_active_timer()));
    assert_eq!(guard.refused_attempts(), 0);
    assert!(!guard.real_attempted());

    // Email -> MFA (ticket preserved!) -> token -> auto-connect -> READY -> persisted account.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_signin(crate::signin::SignInMode::Startup, window, cx);
        });
    });
    cx.run_until_parked();
    let signin = shell
        .read_with(cx, |s, _| s.signin_view().cloned())
        .expect("signin view");
    cx.update(|window, cx| {
        signin.update(cx, |v, cx| {
            v.set_email("user@example.invalid", window, cx);
            v.set_password("password123", window, cx);
            v.submit_email(cx);
        });
    });
    wait_until(&store, cx, |cx| {
        signin.read_with(cx, |v, _| v.model().mfa.is_some())
    });
    let ticket = signin.read_with(cx, |v, _| {
        v.model().mfa.as_ref().expect("mfa").ticket.clone()
    });
    assert_eq!(ticket, "tkt-secret-123");

    cx.update(|window, cx| {
        signin.update(cx, |v, cx| {
            v.set_mfa_code("123456", window, cx);
            v.submit_mfa(cx);
        });
    });
    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    wait_until(&store, cx, |cx| {
        shell.read_with(cx, |s, _| s.signin_view().is_none())
    });
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            !s.workspace().is_demo() && s.workspace().group(TEST_GUILD_ID).is_some()
        })
    });
    // Linux saves off the actor.
    wait_until(&store, cx, |_| accounts_path.exists());
    {
        let raw = std::fs::read(&accounts_path).expect("accounts file");
        assert!(
            !raw.windows(14).any(|w| w == b"fake-token-mfa"),
            "no plaintext account fallback"
        );
        let saved = aaacord_net::accounts::AccountStore::new(&accounts_path)
            .load()
            .expect("load saved accounts");
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, TEST_SELF_ID);
        assert_eq!(saved[0].session_key.expose(), "fake-token-mfa");
    }

    // Non-blocking QR flow: displays matrix and cancels cleanly without stalling actor.
    let qr_started = Arc::new(AtomicUsize::new(0));
    let qr_dropped = Arc::new(AtomicUsize::new(0));
    let runner: Arc<dyn QrRunner> = Arc::new(BlockingQrRunner {
        started: qr_started.clone(),
        dropped: qr_dropped.clone(),
    });
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.set_qr_runner(runner);
            shell.open_signin(crate::signin::SignInMode::AddAccount, window, cx);
        });
    });
    cx.run_until_parked();
    let signin2 = shell
        .read_with(cx, |s, _| s.signin_view().cloned())
        .expect("add-account signin view");
    signin2.update(cx, |v, cx| v.request_qr(cx));
    wait_until(&store, cx, |cx| {
        signin2.read_with(cx, |v, _| v.model().qr_grid.is_some())
    });
    assert_eq!(qr_started.load(Ordering::SeqCst), 1);

    signin2.update(cx, |v, cx| v.cancel(cx));
    wait_until(&store, cx, |_| qr_dropped.load(Ordering::SeqCst) == 1);

    let _ = std::fs::remove_dir_all(&temp);
}

#[gpui::test]
fn account_menu_and_modals_dismiss_on_outside_click(cx: &mut TestAppContext) {
    let (shell, _store, cx) = open(Settings::default(), cx);
    cx.update(|window, cx| {
        window.resize(gpui::size(px(1024.), px(754.)));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();

    // Opening account menu and clicking outside dismisses it, and immediate re-toggle is debounced.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.toggle_account_menu(window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.account_menu_open()));

    cx.simulate_click(gpui::point(px(200.), px(200.)), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        !shell.read_with(cx, |s, _| s.account_menu_open()),
        "clicking outside must close account menu"
    );
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.toggle_account_menu(window, cx));
    });
    assert!(
        !shell.read_with(cx, |s, _| s.account_menu_open()),
        "toggle within 250 ms of outside-click dismiss must not reopen immediately"
    );

    // Profile popout dismisses on outside click.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_profile("mika".into(), window, cx)
        });
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.profile_view().is_some()));
    cx.simulate_click(gpui::point(px(200.), px(200.)), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        shell.read_with(cx, |s, _| s.profile_view().is_none()),
        "clicking outside must close profile popout"
    );

    // Accounts modal backdrop is dismissible; clicking outside closes it.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.open_accounts(window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.modal.is_some()));
    cx.simulate_click(gpui::point(px(60.), px(300.)), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        shell.read_with(cx, |s, _| s.modal.is_none()),
        "clicking Accounts backdrop must close modal"
    );

    // AddAccount sign-in modal backdrop is dismissible, Startup sign-in backdrop is not.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_signin(crate::signin::SignInMode::AddAccount, window, cx);
        });
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, cx| {
        s.modal.as_ref().is_some_and(|m| m.can_dismiss_backdrop(cx))
    }));
    // A click inside the dialog keeps it.
    let middle = cx.update(|window, _| {
        let size = window.viewport_size();
        gpui::point(size.width / 2., size.height / 2.)
    });
    cx.simulate_mouse_down(middle, gpui::MouseButton::Left, gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.modal.is_some()));
    // The sidebar, tabs, header and message field around it all close it.
    for (x, y) in [(60., 300.), (400., 76.), (900., 106.), (500., 710.)] {
        cx.update(|window, cx| {
            shell.update(cx, |shell, cx| {
                shell.open_signin(crate::signin::SignInMode::AddAccount, window, cx);
            });
            window.draw(cx).clear(cx);
        });
        cx.simulate_click(gpui::point(px(x), px(y)), gpui::Modifiers::none());
        cx.run_until_parked();
        assert!(
            shell.read_with(cx, |s, _| s.modal.is_none()),
            "a click at {x},{y} must close Add account"
        );
    }
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_signin(crate::signin::SignInMode::AddAccount, window, cx);
        });
        window.draw(cx).clear(cx);
    });
    cx.simulate_click(gpui::point(px(60.), px(300.)), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.modal.is_none()));

    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_signin(crate::signin::SignInMode::Startup, window, cx);
        });
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, cx| {
        s.modal
            .as_ref()
            .is_some_and(|m| !m.can_dismiss_backdrop(cx))
    }));
    cx.simulate_click(gpui::point(px(60.), px(300.)), gpui::Modifiers::none());
    cx.run_until_parked();
    assert!(
        shell.read_with(cx, |s, _| s.modal.is_some()),
        "clicking Startup sign-in backdrop must not dismiss it"
    );
}

#[gpui::test]
fn tiling_never_opens_same_room_twice(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let room_a = Id::from("studio/general");
    let room_b = Id::from("studio/announcements");
    let room_c = Id::from("studio/gameplay");
    let split_ids = |shell: &Entity<Shell>, cx: &mut VisualTestContext| {
        shell.read_with(cx, |s, _| {
            let id = |slot: &Option<tiling::TileSlot>| match slot {
                Some(tiling::TileSlot {
                    content: tiling::TileContent::Room(id),
                    ..
                }) => Some(id.to_string()),
                _ => None,
            };
            (id(&s.tiling.secondary), id(&s.tiling.tertiary))
        })
    };

    // With a single tab there is no other channel to split.
    run(&shell, Cmd::Open(room_a.clone()), cx);
    run(&shell, Cmd::CloseOthers(room_a.clone()), cx);
    assert_eq!(tabs(&store, cx), 1);
    let notice = "Open another channel before splitting this one.";
    for command in [Cmd::SplitRight(None), Cmd::SplitRight(Some(room_a.clone()))] {
        run(&shell, command, cx);
        assert!(!shell.read_with(cx, |s, _| s.tiling.is_split()));
        assert_eq!(
            shell.read_with(cx, |s, cx| s.status.read(cx).notice().map(str::to_owned)),
            Some(notice.to_owned())
        );
    }

    // Opening a room already split into a slot swaps it with the previous primary.
    run(&shell, Cmd::Open(room_b.clone()), cx);
    run(&shell, Cmd::Open(room_a.clone()), cx);
    run(&shell, Cmd::SplitRight(Some(room_b.clone())), cx);
    assert_eq!(current(&store, cx), &*room_a);
    assert_eq!(split_ids(&shell, cx), (Some(room_b.to_string()), None));
    run(&shell, Cmd::Open(room_b.clone()), cx);
    assert_eq!(current(&store, cx), &*room_b);
    assert_eq!(split_ids(&shell, cx), (Some(room_a.to_string()), None));
    assert_eq!(
        store.read_with(cx, |s, _| s
            .layout()
            .split_room_id
            .as_ref()
            .map(ToString::to_string)),
        Some(room_a.to_string())
    );

    // Splitting the current primary moves it into a slot and switches primary to another tab.
    run(&shell, Cmd::CloseSplit, cx);
    run(&shell, Cmd::Open(room_c.clone()), cx);
    run(&shell, Cmd::Open(room_a.clone()), cx);
    run(&shell, Cmd::SplitRight(None), cx);
    assert_eq!(current(&store, cx), &*room_b);
    assert_eq!(split_ids(&shell, cx), (Some(room_a.to_string()), None));

    // Restoring a layout whose split names the current room skips the duplicate.
    let mut settings = Settings::default();
    let layout = settings.profile_mut(aaacord_types::DEMO_ID);
    layout.tabs = vec![room_a.clone(), room_b.clone()];
    layout.current = Some(room_a.clone());
    layout.split_room_id = Some(room_a.clone());
    layout.split_below = false;
    let (restored, restored_store, _) = open(settings, cx);
    assert_eq!(current(&restored_store, cx), &*room_a);
    assert!(!restored.read_with(cx, |s, _| s.tiling.is_split()));
    assert!(!restored.read_with(cx, |s, _| s.tiling.contains_room(&room_a)));
}

#[gpui::test]
fn friends_and_notifications_support_tiling_and_axis_toggle(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    run(&shell, Cmd::Open(aaacord_types::FRIENDS_ID.into()), cx);
    assert_eq!(current(&store, cx), aaacord_types::FRIENDS_ID);

    // Workspace menu enables both Split right and Split below for Friends.
    let split_enabled = store.read_with(cx, |s, _| {
        let mut table = Table::default();
        let entries = commands::menu(
            1,
            s.settings(),
            s.workspace(),
            &commands::VoiceMenu::default(),
            false,
            &mut table,
        );
        let right = entries.iter().find_map(|e| match e {
            crate::ui::MenuEntry::Item(i) if i.label == "Split current channel right" => {
                Some(i.enabled)
            }
            _ => None,
        });
        let below = entries.iter().find_map(|e| match e {
            crate::ui::MenuEntry::Item(i) if i.label == "Split current channel below" => {
                Some(i.enabled)
            }
            _ => None,
        });
        (right, below)
    });
    assert_eq!(split_enabled, (Some(true), Some(true)));

    // Splitting Friends right mounts SplitView::Friends independently from primary.
    run(&shell, Cmd::SplitRight(None), cx);
    assert!(shell.read_with(cx, |s, _| {
        s.tiling.arrangement() == tiling::Arrangement::SplitRight
            && matches!(
                s.split_rooms[0].as_ref().map(|(id, v)| (&**id, v)),
                Some((aaacord_types::FRIENDS_ID, SplitView::Friends(..)))
            )
    }));
    assert_ne!(current(&store, cx), aaacord_types::FRIENDS_ID);

    // Toggling split axis flips SplitRight <-> SplitBelow and persists layout.split_below.
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.toggle_split_axis(false, window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, _| s.tiling.arrangement()),
        tiling::Arrangement::SplitBelow
    );
    assert!(store.read_with(cx, |s, _| s.layout().split_below));

    // Notifications can also be split below and toggled back right.
    run(
        &shell,
        Cmd::Open(aaacord_types::NOTIFICATIONS_ID.into()),
        cx,
    );
    run(&shell, Cmd::SplitBelow(None), cx);
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| {
        matches!(
            s.split_rooms[1].as_ref().map(|(id, v)| (&**id, v)),
            Some((
                aaacord_types::NOTIFICATIONS_ID,
                SplitView::Notifications(..)
            ))
        )
    }));
    let primary = current(&store, cx);
    assert_ne!(primary, aaacord_types::FRIENDS_ID);
    assert_ne!(primary, aaacord_types::NOTIFICATIONS_ID);
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| shell.toggle_split_axis(true, window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| {
        s.tiling.tertiary.as_ref().is_some_and(|slot| !slot.below)
    }));
}

fn history_requests(http: &FakeHttp, room: &str) -> usize {
    http.requests()
        .iter()
        .filter(|r| r.method == Method::Get && r.url.contains(&format!("channels/{room}/messages")))
        .count()
}

/// Signs in as the QR code or the form does: with a token and no account name or id yet.
fn sign_in_first_time(shell: &Entity<Shell>, store: &Entity<Store>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.open_signin(crate::signin::SignInMode::Startup, window, cx);
        });
    });
    store.update(cx, |s, cx| {
        s.live_mut().auth.signed_in_token = Some(Secret::new("fake-token"));
        cx.emit(StoreEvent::AuthUpdated);
    });
    cx.run_until_parked();
    assert_eq!(
        shell.read_with(cx, |s, cx| s.status.read(cx).notice().map(str::to_owned)),
        Some("Signing in…".into())
    );
}

#[gpui::test]
fn a_first_sign_in_loads_messages_closes_servers_and_can_sign_out(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        if req
            .url
            .contains(&format!("channels/{TEST_CHAN_GENERAL}/messages"))
        {
            let body = format!(
                r#"[{{"id":"{TEST_MSG_2}","channel_id":"{TEST_CHAN_GENERAL}","content":"second","timestamp":"2026-12-29T10:01:00Z","type":0,"author":{{"id":"{TEST_OTHER_ID}","username":"mika"}}}},
                {{"id":"{TEST_MSG_1}","channel_id":"{TEST_CHAN_GENERAL}","content":"first","timestamp":"2026-12-29T10:00:00Z","type":0,"author":{{"id":"{TEST_OTHER_ID}","username":"mika"}}}}]"#
            );
            (200, body)
        } else {
            (200, "{}".into())
        }
    }));
    let (sockets, ws) = FakeSockets::pair();
    init(cx);
    let guard = Arc::new(TransportGuard::injected(Transports {
        http: http.clone(),
        sockets,
    }));
    // As the real app starts: the demo on screen, no saved account.
    let store = cx.new(|_| Store::live_interactive(Settings::default(), None, guard, None));
    let given = store.clone();
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::new(given, window, cx));
    cx.run_until_parked();
    sign_in_first_time(&shell, &store, cx);
    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });

    assert_eq!(
        shell.read_with(cx, |s, cx| s.status.read(cx).notice().map(str::to_owned)),
        None,
        "the sign-in message must not outlive the sign-in"
    );
    store.read_with(cx, |s, _| {
        assert_eq!(&**s.workspace().id(), TEST_SELF_ID);
        assert!(s.layout().folded.contains(TEST_GUILD_ID));
        assert!(
            !s.layout()
                .folded
                .contains(aaacord_state::workspace::DM_GROUP_ID)
        );
    });

    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).unwrap().loaded)
    });
    store.read_with(cx, |s, _| {
        let room = s.room(TEST_CHAN_GENERAL).unwrap();
        let texts: Vec<&str> = room.messages.iter().map(|m| &*m.text).collect();
        assert_eq!(texts, ["first", "second"]);
        assert!(!room.loading);
    });

    // A server opened by hand stays open through the next `READY`.
    run(&shell, Cmd::ToggleFold(TEST_GUILD_ID.into()), cx);
    ws.send_json(synthetic_ready().replace(r#""s":1"#, r#""s":2"#));
    std::thread::sleep(std::time::Duration::from_millis(100));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });
    store.read_with(cx, |s, _| {
        assert!(!s.layout().folded.contains(TEST_GUILD_ID));
        assert!(s.layout().servers.contains(TEST_GUILD_ID));
    });

    // The session knows whose account this is, so signing out ends it.
    store.update(cx, |s, cx| {
        s.live_send_cmd(
            crate::live::BridgeCmd::SignOutAccount(TEST_SELF_ID.into()),
            cx,
        )
        .unwrap();
    });
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            s.controller_state() == aaacord_session::ControllerState::Offline
        })
    });
}

#[gpui::test]
fn a_channel_that_fails_to_load_says_so_and_waits_to_be_opened_again(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        if req.url.contains("/messages") {
            (404, r#"{"code":10003,"message":"Unknown Channel"}"#.into())
        } else {
            (200, "{}".into())
        }
    }));
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, _guard, cx) = open_live(http.clone(), sockets, cx);
    sign_in_first_time(&shell, &store, cx);
    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            s.live()
                .last_notice
                .as_ref()
                .is_some_and(|(text, error)| *error && text.starts_with("Couldn’t load messages"))
        })
    });
    let asked = history_requests(&http, TEST_CHAN_GENERAL);
    assert_eq!(asked, 1);
    assert!(!store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).unwrap().loading));
    // Other news must not ask again.
    for _ in 0..3 {
        store.update(cx, |_, cx| {
            cx.emit(StoreEvent::Sidebar);
            cx.emit(StoreEvent::LiveStatus);
        });
        cx.run_until_parked();
    }
    std::thread::sleep(std::time::Duration::from_millis(50));
    assert_eq!(history_requests(&http, TEST_CHAN_GENERAL), asked);
    run(&shell, Cmd::OpenFriends, cx);
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    wait_until(&store, cx, |_| {
        history_requests(&http, TEST_CHAN_GENERAL) == asked + 1
    });
}

// --- Leaving voice with the call's own windows open ---

type SentCalls = Rc<RefCell<Vec<aaacord_session::calls::contract::CallCmd>>>;

/// Joins with the mixer, Go Live and a watched stream each in a window, sharing.
fn call_with_windows(
    shell: &Entity<Shell>,
    store: &Entity<Store>,
    cx: &mut VisualTestContext,
) -> (Entity<crate::calls::CallCenter>, SentCalls) {
    use aaacord_session::calls::contract::{CallTarget, Phase, StreamPhase, StreamState};

    let voice_id = add_voice_channel(store, cx);
    let (center, sent) = attach_recording_sink(shell, cx);
    let call = sample_call_state(
        CallTarget::Guild {
            guild: "studio".into(),
            channel: voice_id,
        },
        Phase::Ready,
    );
    apply_call(&center, Some(call.clone()), None, cx);
    cx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.go_live(cx);
            s.watch_stream("u-mika".into(), cx);
        });
    });
    cx.run_until_parked();
    let sharing = StreamState {
        owner: "demo".into(),
        phase: StreamPhase::Live,
        source: Some(sample_source(42, "Editor")),
        sound: false,
        viewers: vec![],
        size: Some((1280, 720)),
    };
    apply_call(&center, Some(call), Some(sharing), cx);
    assert!(shell.read_with(cx, |s, _| {
        s.voice.mixer.view().is_some()
            && s.voice.golive.view().is_some()
            && s.voice.viewer.view().is_some()
    }));
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 4);
    (center, sent)
}

fn apply_call(
    center: &Entity<crate::calls::CallCenter>,
    call: Option<aaacord_session::calls::contract::CallState>,
    sharing: Option<aaacord_session::calls::contract::StreamState>,
    cx: &mut VisualTestContext,
) {
    use aaacord_session::calls::contract::{CallSnapshot, CallUpdate};

    center.update(cx, |c, cx| {
        c.apply(
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call,
                sharing,
                ..CallSnapshot::default()
            })),
            cx,
        );
    });
    cx.run_until_parked();
}

fn mixer_in_a_window() -> Settings {
    Settings {
        open_mixer: true,
        ..Settings::default()
    }
}

fn only_the_main_window_is_left(shell: &Entity<Shell>, cx: &mut VisualTestContext) {
    assert!(shell.read_with(cx, |s, _| {
        !s.voice.mixer.is_open() && !s.voice.golive.is_open() && !s.voice.viewer.is_open()
    }));
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 1);
}

#[gpui::test]
fn leaving_voice_closes_the_call_windows_and_keeps_the_client(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(mixer_in_a_window(), cx);
    let (center, _) = call_with_windows(&shell, &store, cx);
    apply_call(&center, None, None, cx);
    only_the_main_window_is_left(&shell, cx);
}

/// Stop watching and Stop sharing close their windows through the shell as well.
#[gpui::test]
fn closing_a_stream_window_from_its_button_keeps_the_client(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(mixer_in_a_window(), cx);
    call_with_windows(&shell, &store, cx);
    let (viewer, golive) = shell.read_with(cx, |s, _| {
        (
            s.voice.viewer.view().unwrap(),
            s.voice.golive.view().unwrap(),
        )
    });
    viewer.update(cx, |view, cx| view.stop("u-mika", cx));
    cx.run_until_parked();
    golive.update(cx, |view, cx| view.close(cx));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 2);
}

/// The tray's "Stop voice and sharing" closes windows from inside the shell's update too.
#[gpui::test]
fn stopping_voice_from_the_tray_keeps_the_client(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(mixer_in_a_window(), cx);
    let (center, _) = call_with_windows(&shell, &store, cx);
    cx.update(|_, cx| {
        shell.update(cx, |s, cx| {
            s.handle_tray_command(tray::TrayCommand::StopVoiceAndSharing, cx);
        });
    });
    cx.run_until_parked();
    apply_call(&center, None, None, cx);
    only_the_main_window_is_left(&shell, cx);
}

#[gpui::test]
fn preferences_and_addons_side_by_side_do_not_revert_each_other(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    run(&shell, Cmd::OpenAddons, cx);
    run(&shell, Cmd::VoiceSettings, cx);
    cx.run_until_parked();
    let (prefs, addons) = shell.read_with(cx, |s, _| {
        (
            s.preferences.view().expect("preferences"),
            s.addons.view().expect("add-ons"),
        )
    });
    prefs.update(cx, |p, cx| p.edit(cx, |d| d.tab_width = 210));
    addons.update(cx, |a, cx| a.edit(cx, |d| d.silent_messages = true));

    assert!(addons.update(cx, |a, cx| a.apply(cx)));
    cx.run_until_parked();
    store.read_with(cx, |s, _| {
        assert!(s.settings().silent_messages);
        assert_eq!(s.settings().tab_width, 163, "a pending edit stays pending");
    });
    assert!(prefs.update(cx, |p, cx| p.apply(cx)));
    cx.run_until_parked();
    store.read_with(cx, |s, _| {
        assert!(s.settings().silent_messages, "Preferences kept the add-on");
        assert_eq!(s.settings().tab_width, 210);
    });

    // A change from outside reaches the fields the user has not touched.
    addons.update(cx, |a, cx| a.edit(cx, |d| d.call_timer = true));
    store.update(cx, |s, cx| s.configure(cx, |st| st.view_raw = true));
    cx.run_until_parked();
    addons.read_with(cx, |a, _| {
        assert!(a.draft().view_raw && a.draft().call_timer);
    });
    // Neither window's Restore defaults touches what the other owns.
    prefs.update(cx, |p, cx| p.restore_defaults(cx));
    assert!(prefs.update(cx, |p, cx| p.apply(cx)));
    cx.run_until_parked();
    store.read_with(cx, |s, _| {
        assert!(s.settings().silent_messages && s.settings().view_raw);
        assert!(!s.settings().call_timer, "still only in the add-ons draft");
        assert_eq!(s.settings().tab_width, 163);
    });
    store.update(cx, |s, cx| s.configure(cx, |st| st.tab_width = 190));
    addons.update(cx, |a, cx| a.restore_defaults(cx));
    addons.update(cx, |a, cx| a.edit(cx, |d| d.call_timer = true));
    assert!(addons.update(cx, |a, cx| a.apply(cx)));
    store.read_with(cx, |s, _| {
        assert!(!s.settings().silent_messages && !s.settings().view_raw);
        assert!(s.settings().call_timer);
        assert_eq!(s.settings().tab_width, 190);
    });
}

// --- Closing a call window from its caption or with Escape ---

/// Closes a window the way its caption's close button does: the window goes by itself and
/// the shell only hears of it afterwards.
fn close_from_caption(window: WindowHandle<Root>, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        window
            .update(cx, |_, window, _| window.remove_window())
            .expect("an open window");
    });
    cx.run_until_parked();
}

fn escape_in(window: WindowHandle<Root>, cx: &mut VisualTestContext) {
    let window = AnyWindowHandle::from(window);
    cx.update(|_, cx| {
        window
            .update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_keystroke(Keystroke::parse("escape").expect("a key"), cx);
            })
            .expect("an open window");
    });
    cx.run_until_parked();
}

fn window_of<V>(pane: &voice::Pane<V>) -> WindowHandle<Root> {
    match pane {
        voice::Pane::Window { window, .. } => *window,
        _ => panic!("not in a window"),
    }
}

type CloseWindow = fn(WindowHandle<Root>, &mut VisualTestContext);

/// Both ways a user can close a window without pressing a button inside it.
const CLOSINGS: [CloseWindow; 2] = [close_from_caption, escape_in];

fn count(
    sent: &SentCalls,
    wanted: fn(&aaacord_session::calls::contract::CallCmd) -> bool,
) -> usize {
    sent.borrow().iter().filter(|c| wanted(c)).count()
}

#[gpui::test]
fn closing_the_go_live_window_stops_the_stream(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::CallCmd;

    let (shell, store, cx) = open(mixer_in_a_window(), cx);
    for close in CLOSINGS {
        let (center, sent) = call_with_windows(&shell, &store, cx);
        let window = shell.read_with(cx, |s, _| window_of(&s.voice.golive));
        close(window, cx);
        // The first Escape is for the source picker the window opens with.
        if cx.update(|_, cx| cx.windows().contains(&window.into())) {
            assert_eq!(count(&sent, |c| matches!(c, CallCmd::StopStream)), 0);
            close(window, cx);
        }
        assert_eq!(count(&sent, |c| matches!(c, CallCmd::StopStream)), 1);
        shell.read_with(cx, |s, _| {
            assert!(matches!(s.voice.golive, voice::Pane::Closed));
            assert!(s.voice.sharing_view.borrow().is_none());
        });
        apply_call(&center, None, None, cx);
        only_the_main_window_is_left(&shell, cx);
    }
}

#[gpui::test]
fn closing_the_stream_window_stops_watching(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::CallCmd;

    let (shell, store, cx) = open(mixer_in_a_window(), cx);
    for close in CLOSINGS {
        let (center, sent) = call_with_windows(&shell, &store, cx);
        let window = shell.read_with(cx, |s, _| window_of(&s.voice.viewer));
        close(window, cx);
        assert_eq!(
            count(&sent, |c| matches!(
                c,
                CallCmd::StopWatching { owner: None }
            )),
            1
        );
        assert_eq!(count(&sent, |c| matches!(c, CallCmd::StopStream)), 0);
        shell.read_with(cx, |s, _| {
            assert!(matches!(s.voice.viewer, voice::Pane::Closed));
        });
        apply_call(&center, None, None, cx);
        only_the_main_window_is_left(&shell, cx);
    }
}

/// The mixer's "Screen share" opens the streams beside the mixer, which stays as it is.
#[gpui::test]
fn the_mixer_and_the_streams_keep_their_own_windows(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::CallCmd;

    let (shell, store, cx) = open(mixer_in_a_window(), cx);
    let (center, sent) = call_with_windows(&shell, &store, cx);
    cx.update(|_, cx| shell.update(cx, |s, cx| s.close_viewer(false, cx)));
    cx.run_until_parked();
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 3);
    sent.borrow_mut().clear();
    let mixer = shell.read_with(cx, |s, _| s.voice.mixer.view().unwrap());
    let ask = |cx: &mut VisualTestContext| {
        mixer.update(cx, |_, cx| {
            cx.emit(crate::calls::MixerEvent::ShowStream("u-mika".into()));
        });
        cx.run_until_parked();
    };
    ask(cx);
    ask(cx);
    assert_eq!(count(&sent, |c| matches!(c, CallCmd::Watch { .. })), 1);
    let (from, viewer) = shell.read_with(cx, |s, _| {
        (window_of(&s.voice.mixer), window_of(&s.voice.viewer))
    });
    assert_ne!(from, viewer);
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 4);

    // Closing the mixer leaves the streams alone.
    close_from_caption(from, cx);
    assert!(shell.read_with(cx, |s, _| s.voice.viewer.view().is_some()));
    assert_eq!(
        count(&sent, |c| matches!(c, CallCmd::StopWatching { .. })),
        0
    );
    apply_call(&center, None, None, cx);
    only_the_main_window_is_left(&shell, cx);
}

/// A second stream joins the first in the view that is already open, wherever that is.
#[gpui::test]
fn a_second_stream_joins_the_first(cx: &mut TestAppContext) {
    use aaacord_session::calls::contract::{
        CallCmd, CallSnapshot, CallTarget, CallUpdate, MAX_WATCHED, Participant, Phase,
        StreamPhase, StreamState,
    };

    let (shell, store, cx) = open(Settings::default(), cx);
    let voice_id = add_voice_channel(&store, cx);
    let (center, sent) = attach_recording_sink(&shell, cx);
    let mut call = sample_call_state(
        CallTarget::Guild {
            guild: "studio".into(),
            channel: voice_id,
        },
        Phase::Ready,
    );
    let everyone: Vec<Id> = (0..=MAX_WATCHED).map(|n| format!("u-{n}").into()).collect();
    call.participants
        .extend(everyone.iter().map(|id| Participant {
            id: id.clone(),
            speaking: false,
            muted: false,
            deafened: false,
            streaming: true,
            volume: 100,
        }));
    let watching = |owners: &[Id], cx: &mut VisualTestContext| {
        let state = |owner: &Id| StreamState {
            owner: owner.clone(),
            phase: StreamPhase::Live,
            source: None,
            sound: false,
            viewers: vec![],
            size: None,
        };
        let snapshot = CallSnapshot {
            call: Some(call.clone()),
            watching: owners.iter().map(state).collect(),
            ..CallSnapshot::default()
        };
        center.update(cx, |c, cx| {
            c.apply(CallUpdate::Snapshot(Arc::new(snapshot)), cx);
        });
        cx.run_until_parked();
    };
    let watch = |n: usize, cx: &mut VisualTestContext| {
        let owner = everyone[n].clone();
        cx.update(|_, cx| shell.update(cx, |s, cx| s.watch_stream(owner, cx)));
        cx.run_until_parked();
    };
    let shown = |cx: &mut VisualTestContext| {
        let view = shell.read_with(cx, |s, _| s.voice.viewer.view().expect("a viewer"));
        view.read_with(cx, |v, _| v.owners().cloned().collect::<Vec<_>>())
    };
    watching(&[], cx);
    watch(0, cx);
    watching(&everyone[..1], cx);
    let first = shell.read_with(cx, |s, _| s.voice.viewer.view());
    watch(1, cx);
    assert_eq!(shown(cx), everyone[..2]);
    assert_eq!(shell.read_with(cx, |s, _| s.voice.viewer.view()), first);
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 2);
    watching(&everyone[..2], cx);

    // Moving it to the main window takes both along and sends nothing.
    sent.borrow_mut().clear();
    let view = first.expect("a viewer");
    for placement in ["Tab", "Right", "Window"] {
        let view = shell.read_with(cx, |s, _| s.voice.viewer.view().unwrap());
        view.update(cx, |v, cx| v.place(placement, cx));
        cx.run_until_parked();
        assert_eq!(shown(cx), everyone[..2], "{placement}");
    }
    drop(view);
    assert!(sent.borrow().is_empty());

    // One more than there may be is refused before it is sent.
    watching(&everyone[..MAX_WATCHED], cx);
    watch(MAX_WATCHED, cx);
    assert!(sent.borrow().is_empty());
    assert_eq!(shown(cx), everyone[..MAX_WATCHED]);
    // Stopping all of them is one command.
    let view = shell.read_with(cx, |s, _| s.voice.viewer.view().unwrap());
    view.update(cx, |v, cx| v.stop_all(cx));
    cx.run_until_parked();
    assert_eq!(count(&sent, |_| true), 1);
    assert_eq!(
        count(&sent, |c| matches!(
            c,
            CallCmd::StopWatching { owner: None }
        )),
        1
    );
    assert_eq!(cx.update(|_, cx| cx.windows().len()), 1);
}

#[gpui::test]
fn privacy_activity_settings_default_off_and_survive_apply(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    store.read_with(cx, |s, _| {
        let st = s.settings();
        assert!(!st.share_rich_presence.0);
        assert!(!st.share_detected_games.0);
        assert!(!st.share_spotify.0);
    });

    run(&shell, Cmd::Run(Action::Preferences), cx);
    cx.run_until_parked();
    let prefs = shell
        .read_with(cx, |s, _| s.preferences.view())
        .expect("preferences window");
    prefs.update(cx, |p, cx| {
        p.edit(cx, |d| {
            d.share_rich_presence.0 = true;
            d.share_detected_games.0 = true;
            d.share_spotify.0 = true;
        });
    });
    assert!(prefs.update(cx, |p, cx| p.apply(cx)));
    store.read_with(cx, |s, _| {
        let st = s.settings();
        assert!(st.share_rich_presence.0);
        assert!(st.share_detected_games.0);
        assert!(st.share_spotify.0);
    });

    prefs.update(cx, |p, cx| p.restore_defaults(cx));
    prefs.read_with(cx, |p, _| {
        let d = p.draft();
        assert!(!d.share_rich_presence.0);
        assert!(!d.share_detected_games.0);
        assert!(!d.share_spotify.0);
    });
}

#[gpui::test]
fn bridge_open_url_asks_confirmation_and_rejects_non_http(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    assert!(!shell.read_with(cx, |s, _| s.open_url_dialog_open()));

    store.update(cx, |s, cx| {
        s.apply_bridge_event_for_test(
            crate::live::BridgeEvent::OpenUrl("javascript:alert(1)".into()),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(!shell.read_with(cx, |s, _| s.open_url_dialog_open()));

    store.update(cx, |s, cx| {
        s.apply_bridge_event_for_test(
            crate::live::BridgeEvent::OpenUrl("https://example.invalid/game".into()),
            cx,
        );
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.open_url_dialog_open()));
}

#[gpui::test]
fn live_activity_invite_respects_first_send_confirmation(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, _guard, cx) = open_live(http, sockets, cx);
    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .expect("injected connect");
    });
    ws.send_json(synthetic_hello());
    ws.send_json(synthetic_ready());
    ws.send_json(synthetic_ready_supplemental());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            s.controller_state() == aaacord_session::ControllerState::Live
        })
    });

    assert!(!shell.read_with(cx, |s, _| s.first_send_dialog_open()));
    let sent = store.update(cx, |s, cx| {
        s.live_invite_to_activity("1001".into(), Some("9001".into()), cx)
    });
    cx.run_until_parked();
    assert!(!sent, "first send must pause for confirmation");
    assert!(shell.read_with(cx, |s, _| s.first_send_dialog_open()));

    store.update(cx, |s, cx| s.live_confirm_first_send(cx));
    cx.run_until_parked();
    assert!(!shell.read_with(cx, |s, _| s.first_send_dialog_open()));

    let sent_after = store.update(cx, |s, cx| {
        s.live_invite_to_activity("1001".into(), Some("9001".into()), cx)
    });
    assert!(sent_after, "confirmed session sends immediately");
}

#[gpui::test]
fn background_voice_shortcuts_yield_to_focused_windows_and_key_capture(cx: &mut TestAppContext) {
    use crate::shell::hotkeys::{
        HotkeyEvent,
        HotkeySource::{self, Intercepted, Passive},
    };
    use aaacord_session::calls::contract::{CallCmd, CallSnapshot, CallTarget, CallUpdate, Phase};

    fn hotkey(
        shell: &Entity<Shell>,
        action: Action,
        source: HotkeySource,
        cx: &mut VisualTestContext,
    ) {
        let event = HotkeyEvent { action, source };
        cx.update(|_, cx| shell.update(cx, |s, cx| s.handle_global_hotkey(event, cx)));
        cx.run_until_parked();
    }
    fn focus(shell: &Entity<Shell>, id: gpui::WindowId, active: bool, cx: &mut VisualTestContext) {
        cx.update(|_, cx| shell.update(cx, |s, cx| s.window_focus(id, active, cx)));
    }

    let (shell, store, cx) = open(Settings::default(), cx);
    let voice_id = add_voice_channel(&store, cx);
    let (center, sent) = attach_recording_sink(&shell, cx);
    let main = cx.update(|window, _| window.window_handle().window_id());
    let joining = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            (s.settings().join_muted, s.settings().join_deafened)
        })
    };
    let toggles = || {
        let toggles: Vec<&str> = sent
            .borrow()
            .iter()
            .filter_map(|cmd| match cmd {
                CallCmd::Mute(_) => Some("mute"),
                CallCmd::Deafen(_) => Some("deafen"),
                _ => None,
            })
            .collect();
        sent.borrow_mut().clear();
        toggles
    };

    // Out of a call, the choice for the next one changes.
    focus(&shell, main, false, cx);
    assert!(!shell.read_with(cx, |s, _| s.has_focus()));
    hotkey(&shell, Action::MuteVoice, Passive, cx);
    assert_eq!(joining(cx), (true, false));
    hotkey(&shell, Action::MuteVoice, Passive, cx);
    assert_eq!(joining(cx), (false, false));
    hotkey(&shell, Action::DeafenVoice, Passive, cx);
    assert!(joining(cx).1);
    hotkey(&shell, Action::DeafenVoice, Passive, cx);
    assert!(!joining(cx).1);

    // A focused window dispatches non-text voice chords from either source.
    // Prior `DeafenVoice` on/off left `join_muted = true, join_deafened = false`.
    focus(&shell, main, true, cx);
    assert_eq!(joining(cx), (true, false));
    hotkey(&shell, Action::MuteVoice, Passive, cx);
    assert_eq!(joining(cx), (false, false));
    hotkey(&shell, Action::DeafenVoice, Passive, cx);
    assert_eq!(joining(cx), (true, true));
    hotkey(&shell, Action::MuteVoice, Intercepted, cx);
    assert_eq!(joining(cx), (false, false));

    center.update(cx, |c, cx| {
        let target = CallTarget::Guild {
            guild: "studio".into(),
            channel: voice_id,
        };
        c.apply(
            CallUpdate::Snapshot(Arc::new(CallSnapshot {
                call: Some(sample_call_state(target, Phase::Ready)),
                ..CallSnapshot::default()
            })),
            cx,
        );
    });
    cx.run_until_parked();
    toggles();

    focus(&shell, main, false, cx);
    hotkey(&shell, Action::MuteVoice, Passive, cx);
    assert_eq!(toggles(), ["mute"]);
    hotkey(&shell, Action::DeafenVoice, Passive, cx);
    assert_eq!(toggles(), ["deafen"]);
    focus(&shell, main, true, cx);
    hotkey(&shell, Action::MuteVoice, Passive, cx);
    assert_eq!(toggles(), ["mute"]);
    hotkey(&shell, Action::DeafenVoice, Passive, cx);
    assert_eq!(toggles(), ["deafen"]);
    hotkey(&shell, Action::MuteVoice, Intercepted, cx);
    assert_eq!(toggles(), ["mute"]);
    hotkey(&shell, Action::DeafenVoice, Intercepted, cx);
    assert_eq!(toggles(), ["deafen"]);

    // Nothing toggles while Preferences waits for a shortcut.
    cx.update(|_, cx| shell.update(cx, |s, cx| s.open_voice_settings(cx)));
    cx.run_until_parked();
    let (preferences, page) = shell.read_with(cx, |s, cx| {
        let voice::Pane::Window { window, view } = &s.preferences else {
            panic!("Preferences has its own window");
        };
        let view = view.upgrade().expect("Preferences");
        (
            *window,
            view.read(cx).voice_page().cloned().expect("voice page"),
        )
    });
    cx.update(|_, cx| {
        preferences
            .update(cx, |_, window, cx| {
                page.update(cx, |page, cx| {
                    page.begin_shortcut_capture(Action::MuteVoice, window, cx);
                });
            })
            .expect("the Preferences window");
    });
    cx.run_until_parked();
    focus(&shell, preferences.window_id(), false, cx);
    focus(&shell, main, true, cx);
    assert!(shell.read_with(cx, |s, cx| s.capturing_key(cx) && s.has_focus()));
    toggles();
    for source in [Passive, Intercepted] {
        hotkey(&shell, Action::MuteVoice, source, cx);
        hotkey(&shell, Action::DeafenVoice, source, cx);
    }
    assert!(toggles().is_empty());

    cx.update(|_, cx| {
        let _ = preferences.update(cx, |_, window, _| window.remove_window());
    });
    cx.run_until_parked();
    focus(&shell, main, false, cx);
    hotkey(&shell, Action::MuteVoice, Passive, cx);
    assert_eq!(toggles(), ["mute"]);

    // `Settings::normalize` rejects bare-letter shortcuts, falling back to Ctrl+Shift+M,
    // which still dispatches while focused over the composer.
    store.update(cx, |s, cx| {
        s.configure(cx, |settings| {
            settings.shortcuts.insert(
                Action::MuteVoice.id().into(),
                aaacord_state::shortcuts::Chord::new(
                    aaacord_state::shortcuts::Key::M,
                    aaacord_state::shortcuts::Mods::NONE,
                ),
            );
        });
    });
    cx.run_until_parked();
    assert_eq!(
        store.read_with(cx, |s, _| Action::MuteVoice.chord(s.settings())),
        Action::MuteVoice.default_chord()
    );
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.focus_room(window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    focus(&shell, main, true, cx);
    toggles();
    hotkey(&shell, Action::MuteVoice, Passive, cx);
    assert_eq!(toggles(), ["mute"]);
}

#[gpui::test]
fn mute_and_deafen_keybinds_work_while_focused_including_composer_and_overlays(
    cx: &mut TestAppContext,
) {
    use aaacord_session::calls::contract::{CallCmd, CallTarget, Phase};
    use aaacord_state::shortcuts::{Chord, Key, Mods};

    fn tap(key: &'static str, cx: &mut VisualTestContext) {
        let stroke = Keystroke::parse(key).expect("a key");
        let down = stroke.clone();
        cx.update(move |window, cx| {
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(down, cx);
        });
        cx.simulate_event(gpui::KeyUpEvent { keystroke: stroke });
        cx.run_until_parked();
    }

    fn bind(action: Action, chord: Chord, store: &Entity<Store>, cx: &mut VisualTestContext) {
        store.update(cx, |s, cx| {
            s.configure(cx, |settings| {
                settings.shortcuts.insert(action.id().into(), chord.clone());
            });
        });
        cx.run_until_parked();
    }

    let (shell, store, cx) = open(Settings::default(), cx);
    let voice_id = add_voice_channel(&store, cx);
    let (center, sent) = attach_recording_sink(&shell, cx);
    apply_call(
        &center,
        Some(sample_call_state(
            CallTarget::Guild {
                guild: "studio".into(),
                channel: voice_id,
            },
            Phase::Ready,
        )),
        None,
        cx,
    );
    let toggles = || {
        let toggles: Vec<&str> = sent
            .borrow()
            .iter()
            .filter_map(|cmd| match cmd {
                CallCmd::Mute(_) => Some("mute"),
                CallCmd::Deafen(_) => Some("deafen"),
                _ => None,
            })
            .collect();
        sent.borrow_mut().clear();
        toggles
    };
    let focus_composer = |cx: &mut VisualTestContext| {
        cx.update(|window, _| window.activate_window());
        cx.run_until_parked();
        cx.update(|window, cx| {
            shell.update(cx, |s, cx| s.focus_room(window, cx));
            window.draw(cx).clear(cx);
        });
        cx.run_until_parked();
    };

    // With the composer focused, default and rebound voice chords still work.
    focus_composer(cx);
    tap("ctrl-shift-m", cx);
    assert_eq!(toggles(), ["mute"]);
    tap("ctrl-shift-d", cx);
    assert_eq!(toggles(), ["deafen"]);

    bind(
        Action::MuteVoice,
        Chord::new(Key::M, Mods::new(true, false, true)),
        &store,
        cx,
    );
    focus_composer(cx);
    tap("ctrl-alt-m", cx);
    assert_eq!(toggles(), ["mute"]);

    bind(
        Action::MuteVoice,
        Chord::new(Key::F9, Mods::NONE),
        &store,
        cx,
    );
    focus_composer(cx);
    tap("f9", cx);
    assert_eq!(toggles(), ["mute"]);

    bind(
        Action::MuteVoice,
        Chord::new(Key::D1, Mods::new(true, true, false)),
        &store,
        cx,
    );
    focus_composer(cx);
    tap("ctrl-!", cx);
    assert_eq!(toggles(), ["mute"]);

    // An open menu or modal does not stop the voice chords.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.toggle_account_menu(window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.account_menu.is_some()));
    tap("ctrl-!", cx);
    assert_eq!(toggles(), ["mute"]);
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.toggle_account_menu(window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();

    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.open_accounts(window, cx));
        window.draw(cx).clear(cx);
    });
    cx.run_until_parked();
    assert!(shell.read_with(cx, |s, _| s.modal.is_some()));
    tap("ctrl-!", cx);
    assert_eq!(toggles(), ["mute"]);
    press("escape", cx);
    assert!(shell.read_with(cx, |s, _| s.modal.is_none()));

    // A focused secondary Hosted window (Preferences, not capturing) dispatches too.
    cx.update(|_, cx| shell.update(cx, |s, cx| s.open_voice_settings(cx)));
    cx.run_until_parked();
    let preferences = shell.read_with(cx, |s, _| match &s.preferences {
        voice::Pane::Window { window, .. } => *window,
        _ => panic!("Preferences has its own window"),
    });
    assert!(!shell.read_with(cx, |s, cx| s.capturing_key(cx)));
    let mut prefs = VisualTestContext::from_window(preferences.into(), cx);
    prefs.update(|window, _| window.activate_window());
    prefs.run_until_parked();
    tap("ctrl-!", &mut prefs);
    assert_eq!(toggles(), ["mute"]);
    tap("ctrl-shift-d", &mut prefs);
    assert_eq!(toggles(), ["deafen"]);
    cx.update(|_, cx| {
        let _ = preferences.update(cx, |_, window, _| window.remove_window());
    });
    cx.run_until_parked();

    // `Settings::normalize` rejects bare-letter shortcuts, falling back to Ctrl+Shift+M,
    // so typing `m` in the composer never mutes while the default chord still does.
    bind(
        Action::MuteVoice,
        Chord::new(Key::M, Mods::NONE),
        &store,
        cx,
    );
    assert_eq!(
        store.read_with(cx, |s, _| Action::MuteVoice.chord(s.settings())),
        Action::MuteVoice.default_chord()
    );
    focus_composer(cx);
    tap("m", cx);
    assert!(
        toggles().is_empty(),
        "typing a bare letter in the composer never toggles mute"
    );
    tap("ctrl-shift-m", cx);
    assert_eq!(toggles(), ["mute"]);
}

// --- The in-app popup ---

/// A shell whose alerts make the popup and nothing else: no sound, tray or system
/// notification.
fn popping(cx: &mut TestAppContext) -> (Entity<Shell>, Entity<Store>, &mut VisualTestContext) {
    let settings = Settings {
        popup: true,
        flash: false,
        tray_notify: false,
        notify_sound: false,
        ..Settings::default()
    };
    let (shell, store, cx) = open(settings, cx);
    shell.update(cx, |shell, _| {
        shell.interactive = true;
        shell.alerts = alerts::AlertManager::new(true);
    });
    (shell, store, cx)
}

fn alert(
    shell: &Entity<Shell>,
    corner: Corner,
    text: &str,
    room: Option<&str>,
    cx: &mut VisualTestContext,
) {
    let settings = shell.read_with(cx, |s, cx| Settings {
        popup_corner: corner,
        ..s.store.read(cx).settings().clone()
    });
    let mut payload = alerts::format_alert(&settings, "Houki", None, "Houki", text, false);
    payload.title = text.into();
    payload.room_id = room.map(Into::into);
    shell.update(cx, |s, cx| s.dispatch_alert(&settings, false, payload, cx));
}

/// The in-window toast's view and what it says.
fn popup(
    shell: &Entity<Shell>,
    cx: &mut VisualTestContext,
) -> Option<(Entity<alerts::ToastView>, String)> {
    let view = shell.read_with(cx, |s, _| s.toast.view())?;
    Some((
        view.clone(),
        view.read_with(cx, |view, _| view.payload().title.clone()),
    ))
}

fn windows(cx: &mut VisualTestContext) -> usize {
    cx.update(|_, cx| cx.windows().len())
}

fn toast_bounds(cx: &mut VisualTestContext) -> Bounds<Pixels> {
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
    cx.debug_bounds("toast-overlay").expect("toast overlay")
}

#[gpui::test]
fn the_popup_takes_no_focus_and_is_reused_until_its_corner_changes(cx: &mut TestAppContext) {
    let (shell, _, cx) = popping(cx);
    alert(&shell, Corner::BottomRight, "one", None, cx);
    cx.run_until_parked();
    let (first, said) = popup(&shell, cx).expect("a toast");
    assert_eq!((said.as_str(), windows(cx)), ("one", 1));
    let viewport = cx.update(|window, _| window.viewport_size());
    let bounds = toast_bounds(cx);
    assert!(bounds.left() > px(0.) && bounds.top() > px(0.));
    assert!(bounds.right() < viewport.width && bounds.bottom() < viewport.height);

    alert(&shell, Corner::BottomRight, "two", None, cx);
    cx.run_until_parked();
    assert_eq!(popup(&shell, cx), Some((first.clone(), "two".into())));

    // Every corner keeps the card strictly inside the client area.
    let viewport = cx.update(|window, _| window.viewport_size());
    for corner in [
        Corner::BottomRight,
        Corner::BottomLeft,
        Corner::TopRight,
        Corner::TopLeft,
    ] {
        alert(&shell, corner, "three", None, cx);
        cx.run_until_parked();
        let (shown, said) = popup(&shell, cx).expect("a toast");
        assert_eq!(shown, first, "{corner:?}");
        assert_eq!((said.as_str(), windows(cx)), ("three", 1));
        let bounds = toast_bounds(cx);
        assert!(
            bounds.left() > px(0.)
                && bounds.top() > px(0.)
                && bounds.right() < viewport.width
                && bounds.bottom() < viewport.height,
            "{corner:?}: {bounds:?} outside {viewport:?}"
        );
        let middle = bounds.center();
        match corner {
            Corner::BottomRight | Corner::BottomLeft => {
                assert!(middle.y > viewport.height / 2., "{corner:?}");
            }
            Corner::TopRight | Corner::TopLeft => {
                assert!(middle.y < viewport.height / 2., "{corner:?}");
            }
        }
        match corner {
            Corner::BottomRight | Corner::TopRight => {
                assert!(middle.x > viewport.width / 2., "{corner:?}");
            }
            Corner::BottomLeft | Corner::TopLeft => {
                assert!(middle.x < viewport.width / 2., "{corner:?}");
            }
        }
    }
    // Showing and updating it never took the focus from the main window.
    assert!(cx.update(|window, _| window.is_window_active()));
}

#[gpui::test]
fn the_popup_goes_after_its_time_and_keeps_the_newest_message(cx: &mut TestAppContext) {
    let (shell, _, cx) = popping(cx);
    alert(&shell, Corner::BottomRight, "one", None, cx);
    alert(&shell, Corner::BottomRight, "two", None, cx);
    cx.run_until_parked();
    assert_eq!(popup(&shell, cx).expect("a toast").1, "two");
    assert_eq!(windows(cx), 1);
    cx.executor().advance_clock(alerts::TOAST_LIFETIME);
    cx.run_until_parked();
    assert_eq!((popup(&shell, cx), windows(cx)), (None, 1));
}

#[gpui::test]
fn clicking_the_popup_opens_its_room_or_only_dismisses_it(cx: &mut TestAppContext) {
    let (shell, store, cx) = popping(cx);
    let before = current(&store, cx);
    let other = store.read_with(cx, |store, _| {
        let workspace = store.workspace();
        workspace
            .groups()
            .iter()
            .flat_map(|group| &group.rooms)
            .find(|id| id.as_ref() != before)
            .expect("a second room")
            .to_string()
    });
    let click = |button: MouseButton, cx: &mut VisualTestContext| {
        alert(&shell, Corner::BottomRight, "hello", Some(&other), cx);
        cx.run_until_parked();
        let bounds = toast_bounds(cx);
        let at = bounds.center();
        cx.simulate_mouse_down(at, button, gpui::Modifiers::none());
        cx.simulate_mouse_up(at, button, gpui::Modifiers::none());
        cx.run_until_parked();
    };
    click(MouseButton::Right, cx);
    assert_eq!((popup(&shell, cx), windows(cx)), (None, 1));
    assert_eq!(current(&store, cx), before);
    click(MouseButton::Left, cx);
    assert_eq!((popup(&shell, cx), windows(cx)), (None, 1));
    assert_eq!(current(&store, cx), other);
}

#[gpui::test]
fn alert_preview_populates_sender_body_and_author_color(cx: &mut TestAppContext) {
    let settings = Settings {
        show_preview: true,
        notify_server_messages: true,
        ..Settings::default()
    };
    let (shell, store, cx) = open(settings, cx);
    let room = Id::from("studio/general");
    let post = aaacord_types::Post::new("m1", "u2", "Mika", "hello preview", chrono::Utc::now());
    let payload = shell
        .read_with(cx, |s, cx| s.alert_for(&room, &post, None, false, cx))
        .expect("an alert");
    assert_eq!(payload.sender.as_deref(), Some("Mika"));
    assert_eq!(payload.body, "hello preview");
    assert_eq!(payload.author_color, Some(crate::art::index("Mika")));

    store.update(cx, |s, cx| s.configure(cx, |st| st.show_preview = false));
    cx.run_until_parked();
    let payload = shell
        .read_with(cx, |s, cx| s.alert_for(&room, &post, None, false, cx))
        .expect("an alert");
    assert_eq!(payload.sender, None);
    assert_eq!(payload.body, "New message");
    assert_eq!(payload.author_color, None);
}

#[gpui::test]
fn closing_the_main_window_takes_the_popup_along(cx: &mut TestAppContext) {
    let (shell, _, cx) = popping(cx);
    alert(&shell, Corner::BottomRight, "one", None, cx);
    cx.run_until_parked();
    assert_eq!(windows(cx), 1);
    let app = cx.cx.clone();
    cx.update(|window, _| window.remove_window());
    app.run_until_parked();
    assert_eq!(app.read(|cx| cx.windows().len()), 0);
}
