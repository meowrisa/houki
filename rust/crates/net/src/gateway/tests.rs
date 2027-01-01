use super::*;
use crate::error::Error;
use crate::identity::BROWSER_USER_AGENT;
use crate::test_support::{FakeHttp, FakeSockets, Peer, Reply, identity, ok, session_with, wire};
use crate::transport::{BoxFuture, SocketReceiver};
use std::collections::VecDeque;
use std::task::Poll;
use std::time::{Duration, SystemTime};
use tokio::task::JoinHandle;

fn hello(interval: u64) -> Value {
    json!({"op": 10, "d": {"heartbeat_interval": interval}})
}

fn dispatch(kind: &str, s: i64, d: Value) -> Value {
    json!({"op": 0, "t": kind, "s": s, "d": d})
}

fn ready(s: i64) -> Value {
    dispatch(
        "READY",
        s,
        json!({"session_id": "s", "resume_gateway_url": "wss://gateway-us-east1-b.discord.gg", "user": {"id": "1"}}),
    )
}

const BEAT: Duration = Duration::from_secs(150);

struct Run {
    session: Arc<Session>,
    sockets: FakeSockets,
    events: EventReceiver,
    task: JoinHandle<Result<(), GatewayError>>,
    peer: Peer,
}

/// One connection driven directly, with a hello already queued.
fn start(capacity: usize) -> Run {
    let sockets = FakeSockets::default();
    let session = session_with(&FakeHttp::always("{}"), &sockets);
    connect(session, sockets, capacity)
}

fn connect(session: Arc<Session>, sockets: FakeSockets, capacity: usize) -> Run {
    let (socket, peer) = wire();
    let (tx, events) = event_channel(capacity);
    peer.feed(hello(175_000));
    let task = tokio::spawn({
        let session = session.clone();
        async move { session.run_gateway(socket, &tx, Some(BEAT)).await }
    });
    Run {
        session,
        sockets,
        events,
        task,
        peer,
    }
}

impl Run {
    async fn event(&mut self) -> GatewayEvent {
        tokio::time::timeout(Duration::from_secs(600), self.events.recv())
            .await
            .expect("no event")
            .expect("stream ended")
    }

    async fn end(self) -> (Arc<Session>, FakeSockets, GatewayError) {
        let error = self.task.await.unwrap().unwrap_err();
        (self.session, self.sockets, error)
    }
}

#[tokio::test(start_paused = true)]
async fn identify_is_the_browser_identity() {
    let mut run = start(8);
    let d = run.peer.expect(2).await;
    assert_eq!(d["token"], "test-session");
    assert_eq!(d["capabilities"], 1_734_653);
    let p = &d["properties"];
    let mut expected = serde_json::to_value(run.session.identity().properties()).unwrap();
    expected["is_fast_connect"] = false.into();
    expected["gateway_connect_reasons"] = "AppSkeleton".into();
    assert_eq!(*p, expected);
    assert_eq!(
        (p["browser"].as_str(), p["browser_user_agent"].as_str()),
        (Some("Chrome"), Some(BROWSER_USER_AGENT))
    );
    assert_eq!(d["compress"], false);
    assert!(d.get("intents").is_none());
    assert_eq!(d["client_state"], json!({"guild_versions": {}}));
    assert_eq!(
        d["presence"],
        json!({"since": null, "activities": [], "status": "online", "afk": false})
    );

    let sockets = FakeSockets::default();
    let session = session_with(&FakeHttp::always("{}"), &sockets);
    session.set_initial_status(UserStatus::Idle);
    let act = json!({"name": "Celeste", "type": 0});
    session.set_initial_activities(vec![act.clone()]);
    let mut run = connect(session.clone(), sockets, 8);
    assert_eq!(
        run.peer.expect(2).await["presence"],
        json!({"since": null, "activities": [act], "status": "idle", "afk": true})
    );
    assert_eq!(
        session.identified_presence(),
        Some((
            UserStatus::Idle,
            vec![json!({"name": "Celeste", "type": 0})]
        ))
    );

    // Invisible always sends an empty activity list on Identify.
    let sockets = FakeSockets::default();
    let session = session_with(&FakeHttp::always("{}"), &sockets);
    session.set_initial_status(UserStatus::Invisible);
    session.set_initial_activities(vec![json!({"name": "Hidden", "type": 0})]);
    let mut run = connect(session.clone(), sockets, 8);
    assert_eq!(
        run.peer.expect(2).await["presence"],
        json!({"since": null, "activities": [], "status": "invisible", "afk": false})
    );
    assert_eq!(
        session.identified_presence(),
        Some((UserStatus::Invisible, vec![]))
    );
}

#[tokio::test(start_paused = true)]
async fn identify_starts_a_build_refresh_without_waiting() {
    let sockets = FakeSockets::default();
    let http = FakeHttp::new(|_, _| Reply::Hang);
    let session = session_with(&http, &sockets);
    session.set_refresh_build_number(true);
    let started = Instant::now();
    let mut run = connect(session, sockets, 8);
    run.peer.expect(2).await;
    assert!(started.elapsed() < Duration::from_secs(1));
    tokio::task::yield_now().await;
    assert_eq!(http.calls(), 1);
    assert!(http.last().header("Authorization").is_none());
}

#[tokio::test(start_paused = true)]
async fn events_keep_socket_order_and_the_allowlist() {
    let mut run = start(64);
    run.peer
        .feed(dispatch("MESSAGE_CREATE", 1, json!({"id": "before-ready"})));
    run.peer.feed(ready(2));
    for (i, kind) in [
        "GUILD_EMOJIS_UPDATE",
        "SOMETHING_NEW",
        "VOICE_SERVER_UPDATE",
        "STREAM_CREATE",
        "SESSIONS_REPLACE",
        "USER_SETTINGS_PROTO_UPDATE",
        "MESSAGE_ACK",
    ]
    .iter()
    .enumerate()
    {
        run.peer.feed(dispatch(kind, 3 + i as i64, json!({"n": i})));
    }
    run.peer.feed(json!({"op": 7}));
    run.peer.expect(2).await;
    let mut kinds = Vec::new();
    while kinds.last().map(String::as_str) != Some("MESSAGE_ACK") {
        kinds.push(run.event().await.kind.to_string());
    }
    assert_eq!(
        kinds,
        [
            "MESSAGE_CREATE",
            "READY",
            "GUILD_EMOJIS_UPDATE",
            "USER_SETTINGS_PROTO_UPDATE",
            "MESSAGE_ACK"
        ]
    );
    let (session, _, error) = run.end().await;
    assert_eq!(error, GatewayError::Reconnect);
    assert!(!session.live());
    assert_eq!(&*session.gateway_session_id(), "s");
}

#[tokio::test(start_paused = true)]
async fn resume_uses_the_last_sequence_and_invalid_session_forgets_it() {
    for resumable in [true, false] {
        let mut run = start(8);
        run.peer.expect(2).await;
        run.peer.feed(ready(5));
        run.peer.feed(dispatch("TYPING_START", 7, json!({})));
        run.peer.feed(json!({"op": 7}));
        let (session, sockets, _) = run.end().await;

        let mut run = connect(session, sockets, 8);
        let d = run.peer.expect(6).await;
        assert_eq!(
            d,
            json!({"token": "test-session", "session_id": "s", "seq": 7})
        );
        run.peer.feed(json!({"op": 9, "d": resumable}));
        let (session, sockets, error) = run.end().await;
        assert_eq!(error, GatewayError::Reconnect);

        let mut run = connect(session, sockets, 8);
        run.peer.expect(if resumable { 6 } else { 2 }).await;
    }
}

#[tokio::test(start_paused = true)]
async fn invalid_initial_session_rejects() {
    let mut run = start(8);
    run.peer.expect(2).await;
    run.peer.feed(json!({"op": 9, "d": false}));
    let (session, _, error) = run.end().await;
    assert_eq!(error, GatewayError::Rejected(Rejection::SessionExpired));
    assert!(session.ended() && session.should_clear_token(Some(error)));
}

#[tokio::test(start_paused = true)]
async fn account_mismatch_is_refused_before_anything_is_emitted() {
    let sockets = FakeSockets::default();
    let session = session_with(&FakeHttp::always("{}"), &sockets);
    session.set_self_id("2".into());
    let mut run = connect(session, sockets, 8);
    run.peer.feed(ready(1));
    run.peer.expect(2).await;
    let task = run.task.await.unwrap();
    assert_eq!(task, Err(GatewayError::AccountMismatch));
    assert!(run.events.recv().await.is_none());
    assert!(!run.session.live());
}

#[tokio::test(start_paused = true)]
async fn heartbeats_need_an_ack() {
    let mut run = start(8);
    run.peer.expect(2).await;
    run.peer.feed(ready(3));
    run.event().await;
    let started = Instant::now();
    assert_eq!(run.peer.expect(1).await, 3);
    assert!(started.elapsed() <= BEAT);
    run.peer.feed(json!({"op": 11}));
    assert_eq!(run.peer.expect(1).await, 3);
    assert_eq!(started.elapsed().as_secs(), 150 + 175);
    // The server may ask for one at any time.
    run.peer.feed(json!({"op": 1}));
    assert_eq!(run.peer.expect(1).await, 3);
    let (_, _, error) = run.end().await;
    assert_eq!(error, GatewayError::Timeout);
    assert_eq!(started.elapsed().as_secs(), 150 + 175 * 2);
}

#[tokio::test(start_paused = true)]
async fn hello_and_ready_have_deadlines() {
    for bad in [
        json!({"op": 10, "d": {"heartbeat_interval": 999}}),
        json!({"op": 10, "d": {"heartbeat_interval": 180_001}}),
        json!({"op": 0}),
        json!("x"),
    ] {
        let sockets = FakeSockets::default();
        let session = session_with(&FakeHttp::always("{}"), &sockets);
        let (socket, mut peer) = wire();
        let (tx, _rx) = event_channel(1);
        peer.feed(bad);
        assert_eq!(
            session.run_gateway(socket, &tx, None).await,
            Err(GatewayError::Protocol)
        );
        assert!(peer.try_next().is_none());
    }
    let sockets = FakeSockets::default();
    let session = session_with(&FakeHttp::always("{}"), &sockets);
    let (socket, _peer) = wire();
    let (tx, _rx) = event_channel(1);
    let started = Instant::now();
    assert_eq!(
        session.run_gateway(socket, &tx, None).await,
        Err(GatewayError::Timeout)
    );
    assert_eq!(started.elapsed().as_secs(), 20);

    let mut run = start(8);
    run.peer.expect(2).await;
    let started = Instant::now();
    let (_, _, error) = run.end().await;
    assert_eq!(
        (error, started.elapsed().as_secs()),
        (GatewayError::Timeout, 40)
    );
}

#[tokio::test(start_paused = true)]
async fn binary_and_oversized_frames_are_refused() {
    for frame in [
        Frame::Binary(vec![1]),
        Frame::Text("x".repeat(MAX_FRAME + 1)),
    ] {
        let mut run = start(8);
        run.peer.expect(2).await;
        run.peer.raw(frame);
        let (_, _, error) = run.end().await;
        assert_eq!(error, GatewayError::Protocol);
    }
}

#[derive(Default)]
struct Hook(Mutex<Vec<String>>, Mutex<Vec<SystemTime>>);

impl VoiceHook for Hook {
    fn dispatch(&self, kind: &str, _: &Arc<Value>) {
        self.0.lock().unwrap().push(kind.into());
    }
    fn disconnected(&self, since: SystemTime) {
        self.0.lock().unwrap().push("gone".into());
        self.1.lock().unwrap().push(since);
    }
    fn closed(&self) {
        self.0.lock().unwrap().push("closed".into());
    }
}

#[tokio::test(start_paused = true)]
async fn the_voice_hook_hears_the_last_contact_and_the_time_awake_since() {
    // Seconds of silence, and how many of them can have been spent awake.
    for (silent, awake) in [(30, 30), (3600, 350)] {
        let sockets = FakeSockets::default();
        let session = session_with(&FakeHttp::always("{}"), &sockets);
        let hook = Arc::new(Hook::default());
        session.set_voice_hook(Some(hook.clone()));
        let mut run = connect(session, sockets, 32);
        run.peer.feed(ready(1));
        run.event().await;
        let contact = SystemTime::now();
        tokio::time::advance(Duration::from_secs(silent)).await;
        run.session.close();
        run.task.await.unwrap().unwrap();
        let since = hook.1.lock().unwrap()[0];
        let counted = since
            .duration_since(contact - Duration::from_secs(1))
            .unwrap();
        assert!(
            (awake..=awake + 1).contains(&counted.as_secs()),
            "{counted:?}"
        );
    }
}

#[tokio::test(start_paused = true)]
async fn the_voice_hook_hears_when_nothing_will_reconnect() {
    for reconnect in [true, false] {
        let sockets = FakeSockets::default();
        let _first = closing(&sockets, 4000);
        let _second = closing(&sockets, 4004);
        let session = session_with(&FakeHttp::always("{}"), &sockets);
        session.set_auto_reconnect(reconnect);
        let hook = Arc::new(Hook::default());
        session.set_voice_hook(Some(hook.clone()));
        let (tx, _rx) = event_channel(32);
        assert!(session.listen(tx).await.is_err());
        let seen = hook.0.lock().unwrap().clone();
        let ends: Vec<&str> = seen.iter().map(String::as_str).collect();
        if reconnect {
            assert_eq!(ends, ["gone", "gone", "closed"]);
        } else {
            assert_eq!(ends, ["gone", "closed"]);
        }
    }
}

#[tokio::test(start_paused = true)]
async fn voice_hook_sees_voice_and_stream_dispatches() {
    let sockets = FakeSockets::default();
    let session = session_with(&FakeHttp::always("{}"), &sockets);
    let hook = Arc::new(Hook::default());
    session.set_voice_hook(Some(hook.clone()));
    let mut run = connect(session, sockets, 64);
    run.peer.expect(2).await;
    run.peer.feed(ready(1));
    for kind in VOICE {
        run.peer.feed(dispatch(kind, 2, json!({})));
    }
    run.peer.close(4000);
    let (_, _, error) = run.end().await;
    assert_eq!(error, GatewayError::Closed(4000));
    let seen = hook.0.lock().unwrap().clone();
    assert_eq!(seen[..VOICE.len()], VOICE[..]);
    assert_eq!(seen.last().unwrap(), "gone");
}

#[tokio::test(start_paused = true)]
async fn commands_work_from_ready_until_the_drop() {
    let mut run = start(8);
    run.peer.expect(2).await;
    let s = run.session.clone();
    assert!(!s.live());
    assert_eq!(
        s.set_presence(UserStatus::Idle, &[]).await,
        Err(Error::NotConnected)
    );
    run.peer.feed(ready(1));
    run.event().await;
    assert!(s.live());

    s.voice_state(Some("105"), Some("106"), true, false)
        .await
        .unwrap();
    assert_eq!(
        run.peer.expect(4).await,
        json!({"guild_id": "105", "channel_id": "106", "self_mute": true, "self_deaf": false})
    );
    s.voice_state(Some("105"), Some("106"), false, true)
        .await
        .unwrap();
    assert_eq!(run.peer.expect(4).await["self_mute"], true);
    s.voice_state(None, None, true, true).await.unwrap();
    assert_eq!(
        run.peer.expect(4).await,
        json!({"guild_id": null, "channel_id": null, "self_mute": true, "self_deaf": true})
    );
    s.set_presence(UserStatus::DoNotDisturb, &[]).await.unwrap();
    assert_eq!(
        run.peer.expect(3).await,
        json!({"since": null, "activities": [], "status": "dnd", "afk": false})
    );
    let game = json!({"name": "Hades", "type": 0});
    s.set_presence(UserStatus::Online, std::slice::from_ref(&game))
        .await
        .unwrap();
    assert_eq!(
        run.peer.expect(3).await,
        json!({"since": null, "activities": [game], "status": "online", "afk": false})
    );
    s.set_presence(UserStatus::Invisible, std::slice::from_ref(&game))
        .await
        .unwrap();
    assert_eq!(
        run.peer.expect(3).await,
        json!({"since": null, "activities": [], "status": "invisible", "afk": false})
    );
    s.set_presence(UserStatus::Idle, &[]).await.unwrap();
    let idle = run.peer.expect(3).await;
    assert!(idle["since"].as_i64().unwrap() > 0 && idle["afk"] == true);
    s.stream_create(Some("1"), "2").await.unwrap();
    assert_eq!(
        run.peer.expect(18).await,
        json!({"type": "guild", "guild_id": "1", "channel_id": "2", "preferred_region": null})
    );
    s.stream_create(None, "2").await.unwrap();
    assert_eq!(run.peer.expect(18).await["type"], "call");
    s.stream_watch("guild:1:2:3").await.unwrap();
    assert_eq!(
        run.peer.expect(20).await,
        json!({"stream_key": "guild:1:2:3"})
    );
    s.stream_set_paused("call:2:3", true).await.unwrap();
    assert_eq!(
        run.peer.expect(22).await,
        json!({"stream_key": "call:2:3", "paused": true})
    );
    s.stream_delete("call:2:3").await.unwrap();
    run.peer.expect(19).await;
    assert!(s.stream_watch("guild:1:2").await.is_err());
    assert!(s.voice_state(Some("x"), None, false, false).await.is_err());
    assert!(run.peer.try_next().is_none());

    run.peer.feed(json!({"op": 7}));
    let (s, _, _) = run.end().await;
    assert_eq!(
        s.voice_state(None, None, false, false).await,
        Err(Error::NotConnected)
    );
}

fn range(guild: &str, thread: bool, first: u32, last: u32) -> MemberSubscription {
    MemberSubscription {
        guild: guild.into(),
        channel: "9".into(),
        thread,
        first_page: first,
        last_page: last,
    }
}

#[test]
fn member_subscription_payload() {
    let payload = commands::subscription_payload(
        Some(&range("1", false, 0, 0)),
        Some(&range("2", false, 3, 4)),
    );
    assert_eq!(
        payload,
        json!({"op": 37, "d": {"subscriptions": {
            "1": {"typing": false, "activities": false, "threads": false, "channels": {}, "thread_member_lists": []},
            "2": {"typing": true, "activities": true, "threads": true, "channels": {"9": [[0, 99], [300, 399], [400, 499]]}, "thread_member_lists": []},
        }}})
    );
    let thread = commands::subscription_payload(
        Some(&range("1", false, 0, 0)),
        Some(&range("1", true, 0, 5)),
    );
    assert_eq!(
        thread["d"]["subscriptions"],
        json!({"1": {"typing": true, "activities": true, "threads": true, "channels": {}, "thread_member_lists": ["9"]}})
    );
    let huge = commands::subscription_payload(None, Some(&range("1", false, 1, u32::MAX)));
    assert_eq!(
        huge["d"]["subscriptions"]["1"]["channels"]["9"]
            .as_array()
            .unwrap()
            .len(),
        100
    );
}

#[tokio::test(start_paused = true)]
async fn member_range_is_replayed_on_resume_only() {
    let mut run = start(8);
    run.peer.expect(2).await;
    run.peer.feed(ready(1));
    run.event().await;
    let wanted = range("2", false, 0, 1);
    run.session
        .subscribe_members(None, Some(&wanted))
        .await
        .unwrap();
    let first = run.peer.expect(37).await;
    run.peer.feed(json!({"op": 7}));
    let (session, sockets, _) = run.end().await;

    let mut run = connect(session, sockets, 8);
    run.peer.expect(6).await;
    run.peer.feed(dispatch("RESUMED", 2, json!({})));
    assert_eq!(run.peer.expect(37).await, first);
    assert_eq!(&*run.event().await.kind, "RESUMED");
}

fn presence(user: &str, status: &str) -> Value {
    dispatch(
        "PRESENCE_UPDATE",
        1,
        json!({"guild_id": "7", "user": {"id": user}, "status": status}),
    )
}

#[tokio::test(start_paused = true)]
async fn backlog_coalesces_presence_and_drops_nothing_else() {
    let mut run = start(3);
    run.peer.expect(2).await;
    run.peer.feed(ready(1));
    run.peer.feed(dispatch(
        "PRESENCE_UPDATE",
        2,
        json!({"guild_id": "7", "user": {"id": "5", "username": "mika"}, "status": "idle"}),
    ));
    run.peer.feed(presence("6", "idle"));
    run.peer.feed(presence("5", "dnd"));
    for n in 0..20 {
        run.peer
            .feed(dispatch("MESSAGE_CREATE", 3 + n, json!({"n": n})));
    }
    // Nothing is consumed yet; the gateway must hold the rest on the socket.
    tokio::time::sleep(Duration::from_secs(1)).await;
    assert_eq!(&*run.event().await.kind, "READY");
    let first = run.event().await;
    assert_eq!(
        (&*first.kind, first.data["user"]["id"].as_str()),
        ("PRESENCE_UPDATE", Some("6"))
    );
    let second = run.event().await;
    assert_eq!(
        *second.data,
        json!({"guild_id": "7", "user": {"id": "5", "username": "mika"}, "status": "dnd"})
    );
    for n in 0..20 {
        assert_eq!(run.event().await.data["n"], n);
    }
}

#[tokio::test(start_paused = true)]
async fn a_stalled_consumer_does_not_count_as_a_missed_ack() {
    let mut run = start(1);
    run.peer.expect(2).await;
    run.peer.feed(ready(1));
    run.peer.feed(dispatch("MESSAGE_CREATE", 2, json!({})));
    tokio::time::sleep(Duration::from_secs(1000)).await;
    assert!(!run.task.is_finished());
    assert_eq!(&*run.event().await.kind, "READY");
    assert_eq!(&*run.event().await.kind, "MESSAGE_CREATE");
}

#[tokio::test(start_paused = true)]
async fn dropping_the_receiver_stops_the_connection() {
    let mut run = start(1);
    run.peer.expect(2).await;
    run.peer.feed(ready(1));
    run.peer.feed(dispatch("MESSAGE_CREATE", 2, json!({})));
    tokio::time::sleep(Duration::from_secs(1)).await;
    drop(run.events);
    assert_eq!(run.task.await.unwrap(), Err(GatewayError::ConsumerGone));
}

#[test]
fn resume_urls_and_retry_policy() {
    assert_eq!(
        resume_url("wss://gateway.discord.gg.invalid"),
        DEFAULT_GATEWAY
    );
    assert_eq!(
        resume_url("wss://gateway-eu.discord.gg"),
        "wss://gateway-eu.discord.gg/?v=9&encoding=json"
    );
    for bad in [
        "",
        "ws://gateway.discord.gg",
        "wss://u@gateway.discord.gg",
        "wss://gateway.discord.gg:8443",
        "wss://gateway.discord.gg/path",
        "wss://voice.discord.gg",
        "wss://gateway.example",
    ] {
        assert_eq!(resume_url(bad), DEFAULT_GATEWAY, "{bad}");
    }
    for code in [4001, 4002, 4004, 4005, 4010, 4011, 4012, 4013, 4014] {
        assert!(!can_retry(code), "{code}");
    }
    for code in [0, 1000, 1001, 1006, 4000, 4003, 4007, 4008, 4009] {
        assert!(can_retry(code), "{code}");
    }
    assert_eq!(
        (0..7)
            .map(|n| backoff_seconds(0, true, n))
            .collect::<Vec<_>>(),
        [2, 4, 8, 16, 32, 60, 60]
    );
    assert_eq!(
        (0..5)
            .map(|n| backoff_seconds(1006, false, n))
            .collect::<Vec<_>>(),
        [5, 10, 20, 40, 60]
    );
    assert_eq!(backoff_seconds(4008, true, 0), 60);
    assert_eq!(backoff_seconds(0, false, u32::MAX), 60);
}

fn listening(
    sockets: &FakeSockets,
) -> (
    Arc<Session>,
    EventReceiver,
    JoinHandle<Result<(), GatewayError>>,
) {
    let session = session_with(&FakeHttp::new(|_, _| ok("{}")), sockets);
    let (tx, rx) = event_channel(32);
    let task = tokio::spawn({
        let session = session.clone();
        async move { session.listen(tx).await }
    });
    (session, rx, task)
}

fn closing(sockets: &FakeSockets, code: u16) -> Peer {
    let peer = sockets.push();
    peer.feed(hello(150_000));
    peer.feed(ready(1));
    peer.close(code);
    peer
}

#[tokio::test(start_paused = true)]
async fn terminal_closes_are_not_retried() {
    for code in [4001, 4002, 4004, 4005, 4010, 4011, 4012, 4013, 4014] {
        let sockets = FakeSockets::default();
        let _peer = closing(&sockets, code);
        let (session, _rx, task) = listening(&sockets);
        let error = task.await.unwrap().unwrap_err();
        assert_eq!(error, GatewayError::Closed(code));
        assert_eq!(sockets.connects().len(), 1);
        assert!(session.should_clear_token(Some(error)));
        assert_eq!(
            session.rejection(),
            (code == 4004).then_some(Rejection::SessionExpired)
        );
    }
}

#[tokio::test(start_paused = true)]
async fn retryable_closes_reconnect_with_backoff() {
    let sockets = FakeSockets::default();
    let _first = closing(&sockets, 4007);
    let _second = closing(&sockets, 4004);
    let started = Instant::now();
    let (_, mut rx, task) = listening(&sockets);
    assert_eq!(task.await.unwrap(), Err(GatewayError::Closed(4004)));
    // 4007 forgets the resume session, so the wait is the identify one.
    assert_eq!(started.elapsed().as_secs(), 5);
    let connects = sockets.connects();
    assert_eq!(connects.len(), 2);
    assert_eq!(connects[1].0, DEFAULT_GATEWAY);
    assert_eq!(connects[0].1, identity().socket_headers());
    let mut kinds = Vec::new();
    while let Some(event) = rx.recv().await {
        if &*event.kind == "RECONNECTING" {
            assert_eq!(*event.data, json!({"seconds": 5}));
        }
        kinds.push(event.kind.to_string());
    }
    assert_eq!(kinds, ["READY", "RECONNECTING", "READY"]);
}

#[tokio::test(start_paused = true)]
async fn resumable_drop_reconnects_to_the_resume_url() {
    let sockets = FakeSockets::default();
    let _first = closing(&sockets, 4000);
    let mut second = sockets.push();
    second.feed(hello(150_000));
    let (session, mut rx, task) = listening(&sockets);
    assert_eq!(second.expect(6).await["session_id"], "s");
    assert_eq!(
        sockets.connects()[1].0,
        "wss://gateway-us-east1-b.discord.gg/?v=9&encoding=json"
    );
    session.close();
    assert_eq!(task.await.unwrap(), Ok(()));
    let mut seconds = None;
    while let Some(event) = rx.recv().await {
        if &*event.kind == "RECONNECTING" {
            seconds = event.data["seconds"].as_u64();
        }
    }
    assert_eq!(seconds, Some(2));
}

#[tokio::test(start_paused = true)]
async fn first_failures_and_paused_reconnect_end_listen() {
    let sockets = FakeSockets::default();
    let (_, _rx, task) = listening(&sockets);
    assert_eq!(task.await.unwrap(), Err(GatewayError::Connect));

    let sockets = FakeSockets::default();
    let peer = sockets.push();
    peer.feed(hello(150_000));
    peer.close(4000);
    let (session, _rx, task) = listening(&sockets);
    let error = task.await.unwrap().unwrap_err();
    assert_eq!(
        (error, session.should_clear_token(Some(error))),
        (GatewayError::Closed(4000), false)
    );

    let sockets = FakeSockets::default();
    let _peer = closing(&sockets, 4000);
    let session = session_with(&FakeHttp::always("{}"), &sockets);
    session.set_auto_reconnect(false);
    let (tx, _rx) = event_channel(8);
    assert_eq!(session.listen(tx).await, Err(GatewayError::Paused));
    assert_eq!(sockets.connects().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn repeated_connect_failures_back_off_and_close_stops_the_wait() {
    let sockets = FakeSockets::default();
    let _peer = closing(&sockets, 4000);
    let started = Instant::now();
    let (session, mut rx, task) = listening(&sockets);
    let mut seconds = Vec::new();
    while seconds.len() < 5 {
        let event = rx.recv().await.unwrap();
        if &*event.kind == "RECONNECTING" {
            seconds.push(event.data["seconds"].as_u64().unwrap());
        }
    }
    assert_eq!(seconds, [2, 4, 8, 16, 32]);
    assert!(started.elapsed() >= Duration::from_secs(30));
    session.close();
    assert_eq!(task.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn only_one_listener() {
    let sockets = FakeSockets::default();
    let mut peer = sockets.push();
    peer.feed(hello(150_000));
    let (session, _rx, task) = listening(&sockets);
    peer.expect(2).await;
    let (tx, _other) = event_channel(1);
    assert_eq!(
        session.listen(tx).await,
        Err(GatewayError::AlreadyListening)
    );
    session.close();
    assert_eq!(task.await.unwrap(), Ok(()));
}

#[tokio::test(start_paused = true)]
async fn a_rest_challenge_ends_the_listener_without_reconnecting() {
    let sockets = FakeSockets::default();
    let mut peer = sockets.push();
    peer.feed(hello(150_000));
    peer.feed(ready(1));
    let _spare = sockets.push();
    let http =
        FakeHttp::new(|_, _| crate::test_support::status(403, r#"{"captcha_key":["required"]}"#));
    let session = session_with(&http, &sockets);
    let (tx, mut rx) = event_channel(8);
    let task = tokio::spawn({
        let session = session.clone();
        async move { session.listen(tx).await }
    });
    peer.expect(2).await;
    assert_eq!(&*rx.recv().await.unwrap().kind, "READY");
    assert_eq!(
        session.typing("87").await,
        Err(Error::SessionRejected(Rejection::Verification))
    );
    assert_eq!(
        task.await.unwrap(),
        Err(GatewayError::Rejected(Rejection::Verification))
    );
    assert_eq!(sockets.connects().len(), 1);
    assert!(rx.recv().await.is_none() && !session.live());
    assert!(session.should_clear_token(None));
    let (tx, _rx) = event_channel(1);
    assert_eq!(
        session.listen(tx).await,
        Err(GatewayError::Rejected(Rejection::Verification))
    );
    assert_eq!(sockets.connects().len(), 1);
}

#[tokio::test(start_paused = true)]
async fn a_normal_close_still_resumes() {
    for code in [1000, 1001] {
        let sockets = FakeSockets::default();
        let _first = closing(&sockets, code);
        let mut second = sockets.push();
        second.feed(hello(150_000));
        let (session, _rx, task) = listening(&sockets);
        assert_eq!(second.expect(6).await["session_id"], "s", "{code}");
        session.close();
        assert_eq!(task.await.unwrap(), Ok(()));
    }
}

#[tokio::test(start_paused = true)]
async fn an_unreachable_resume_url_falls_back_to_the_default() {
    let sockets = FakeSockets::default();
    let _first = closing(&sockets, 4000);
    let (session, mut rx, task) = listening(&sockets);
    tokio::spawn(async move { while rx.recv().await.is_some() {} });
    while sockets.connects().len() < 3 {
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let mut last = sockets.push();
    last.feed(hello(150_000));
    assert_eq!(last.expect(6).await["session_id"], "s");
    let urls: Vec<String> = sockets.connects().into_iter().map(|c| c.0).collect();
    let resume = "wss://gateway-us-east1-b.discord.gg/?v=9&encoding=json";
    assert_eq!(urls[1..3], [resume, resume]);
    assert_eq!(urls[3], DEFAULT_GATEWAY);
    session.close();
    assert_eq!(task.await.unwrap(), Ok(()));
}

/// Frames that reached the socket while we could not run: nothing wakes for them, and
/// they are there once read after `after`.
struct Buffered {
    live: Box<dyn SocketReceiver>,
    after: Instant,
    frames: VecDeque<Frame>,
}

impl SocketReceiver for Buffered {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        Box::pin(std::future::poll_fn(|cx| {
            if Instant::now() >= self.after
                && let Some(frame) = self.frames.pop_front()
            {
                return Poll::Ready(Ok(frame));
            }
            self.live.receive().as_mut().poll(cx)
        }))
    }
}

#[tokio::test(start_paused = true)]
async fn an_ack_already_received_is_not_a_missed_heartbeat() {
    let session = session_with(&FakeHttp::always("{}"), &FakeSockets::default());
    let (mut socket, mut peer) = wire();
    let message = dispatch("TYPING_START", 2, json!({})).to_string();
    socket.receiver = Box::new(Buffered {
        live: socket.receiver,
        after: Instant::now() + BEAT + Duration::from_secs(1),
        frames: [
            Frame::Text(message),
            Frame::Text(json!({"op": 11}).to_string()),
        ]
        .into(),
    });
    let (tx, mut events) = event_channel(8);
    peer.feed(hello(175_000));
    peer.feed(ready(1));
    let task = tokio::spawn({
        let session = session.clone();
        async move { session.run_gateway(socket, &tx, Some(BEAT)).await }
    });
    peer.expect(2).await;
    assert_eq!(&*events.recv().await.unwrap().kind, "READY");
    assert_eq!(peer.expect(1).await, 1);
    // The ACK is there when the next beat is due.
    assert_eq!(peer.expect(1).await, 2);
    assert_eq!(&*events.recv().await.unwrap().kind, "TYPING_START");
    assert!(!task.is_finished());
    session.close();
    assert_eq!(task.await.unwrap(), Ok(()));
}
