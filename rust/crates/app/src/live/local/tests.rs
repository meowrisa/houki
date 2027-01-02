//! Rich presence through the real bridge: an in-memory Discord, and games on a socket in a
//! directory of the test.

use super::*;
use crate::live::LiveBridge;
use aaacord_net::transport::{
    Body, BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Socket,
    SocketReceiver, SocketSender, SocketTransport, TransportError, Transports,
};
use serde_json::json;
use std::io::{Read, Write};
use std::os::unix::net::UnixStream;
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, AtomicU16, AtomicU32, Ordering};

const ME: &str = "101";
const PEER: &str = "102";
const DM: &str = "555";
const GAME: &str = "9001";
const SONG: &str = "4cOdK2wGLETKBW3PvgPWqT";
const NEXT_SONG: &str = "7ouMYWpwJ422jRcDASZB7P";
const LIMIT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug)]
struct Asked {
    method: &'static str,
    url: String,
    authorization: String,
    body: Value,
}

#[derive(Default)]
struct World {
    asked: Mutex<Vec<Asked>>,
    sent: Mutex<Vec<Value>>,
    client: Mutex<Option<mpsc::UnboundedSender<Frame>>>,
    sequence: AtomicU32,
    unlinked: AtomicBool,
    play_status: AtomicU16,
}

impl World {
    fn push(&self, kind: &str, data: Value) {
        let sequence = self.sequence.fetch_add(1, Ordering::SeqCst) + 2;
        let frame = json!({ "op": 0, "t": kind, "s": sequence, "d": data });
        let client = self.client.lock().unwrap();
        let _ = client
            .as_ref()
            .unwrap()
            .send(Frame::Text(frame.to_string()));
    }

    fn asked(&self, part: &str) -> Vec<Asked> {
        let asked = self.asked.lock().unwrap();
        asked
            .iter()
            .filter(|a| a.url.contains(part))
            .cloned()
            .collect()
    }

    fn presences(&self) -> Vec<Value> {
        let sent = self.sent.lock().unwrap();
        sent.iter()
            .filter(|frame| frame["op"] == 3)
            .map(|frame| frame["d"].clone())
            .collect()
    }
}

struct Http(Arc<World>);

impl HttpTransport for Http {
    fn send(
        &self,
        request: HttpRequest,
        _max: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let body = match &request.body {
            Body::Json(bytes) => serde_json::from_slice(bytes).unwrap_or_default(),
            _ => Value::Null,
        };
        self.0.asked.lock().unwrap().push(Asked {
            method: request.method.as_str(),
            url: request.url.clone(),
            authorization: request
                .headers
                .get("Authorization")
                .unwrap_or_default()
                .to_owned(),
            body,
        });
        let url = request.url.as_str();
        let status = if url.ends_with("/me/player/play") {
            match self.0.play_status.load(Ordering::SeqCst) {
                0 => 200,
                status => status,
            }
        } else {
            200
        };
        let answer = if url.ends_with("/rpc") {
            json!({ "id": GAME, "name": "Factory", "icon": "abc" })
        } else if url.ends_with("/assets") {
            json!([{ "id": "777", "name": "map" }])
        } else if url.contains("/activities/") {
            json!({ "secret": "let-me-in" })
        } else if url.ends_with("/connections") {
            if self.0.unlinked.load(Ordering::SeqCst) {
                json!([])
            } else {
                json!([{ "type": "spotify", "id": "someone" }])
            }
        } else if url.ends_with("/access-token") {
            json!({ "access_token": "spotify-token" })
        } else if url.ends_with("/messages") {
            json!({
                "id": "9999", "channel_id": DM, "type": 0, "content": "",
                "timestamp": "2026-12-30T00:00:00Z", "author": { "id": ME, "username": "me" },
            })
        } else {
            json!({})
        };
        Box::pin(async move {
            Ok(HttpResponse {
                status,
                headers: Headers::new(),
                body: answer.to_string().into_bytes(),
            })
        })
    }
}

struct Outbound(Arc<World>);

impl SocketSender for Outbound {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        if let Frame::Text(text) = frame
            && let Ok(value) = serde_json::from_str(&text)
        {
            self.0.sent.lock().unwrap().push(value);
        }
        Box::pin(async { Ok(()) })
    }
}

struct Inbound(mpsc::UnboundedReceiver<Frame>);

impl SocketReceiver for Inbound {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        Box::pin(async move { self.0.recv().await.ok_or(TransportError::Io) })
    }
}

struct Sockets(Arc<World>);

impl SocketTransport for Sockets {
    fn connect<'a>(
        &'a self,
        _url: &'a str,
        _headers: Headers,
        _max: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        Box::pin(async move {
            let (tx, rx) = mpsc::unbounded_channel();
            let hello = json!({ "op": 10, "d": { "heartbeat_interval": 45000 } });
            let ready = json!({ "op": 0, "t": "READY", "s": 1, "d": {
                "session_id": "own-session",
                "resume_gateway_url": "wss://gateway.discord.gg/",
                "user": { "id": ME, "username": "me" },
                "users": [{ "id": PEER, "username": "peer" }],
                "private_channels": [{ "id": DM, "type": 1, "recipient_ids": [PEER] }],
                "guilds": [],
                "merged_members": [],
            }});
            let _ = tx.send(Frame::Text(hello.to_string()));
            let _ = tx.send(Frame::Text(ready.to_string()));
            *self.0.client.lock().unwrap() = Some(tx);
            Ok(Socket {
                sender: Box::new(Outbound(self.0.clone())),
                receiver: Box::new(Inbound(rx)),
            })
        })
    }
}

struct Rig {
    world: Arc<World>,
    bridge: LiveBridge,
    events: Vec<BridgeEvent>,
    dir: PathBuf,
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.bridge.shutdown(Duration::from_secs(5));
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

impl Rig {
    fn new(settings: Settings) -> Self {
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let number = NEXT.fetch_add(1, Ordering::SeqCst);
        let dir = std::env::temp_dir().join(format!("houki-rp-{}-{number}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let world = Arc::new(World::default());
        let guard = Arc::new(TransportGuard::injected(Transports {
            http: Arc::new(Http(world.clone())),
            sockets: Arc::new(Sockets(world.clone())),
        }));
        let options = LocalOptions {
            endpoint: Endpoint::Directory(dir.clone()),
            cache: None,
            programs: false,
        };
        let bridge = LiveBridge::with_local(guard, None, settings, "".into(), None, Some(options));
        let mut rig = Self {
            world,
            bridge,
            events: Vec::new(),
            dir,
        };
        rig.bridge
            .connect(Secret::new("token"), "me", Some(ME.into()))
            .unwrap();
        rig.event(|event| matches!(event, BridgeEvent::Ready { .. }).then_some(()));
        rig
    }

    fn sharing() -> Self {
        let mut settings = Settings::default();
        settings.share_rich_presence.0 = true;
        Self::new(settings)
    }

    fn send(&mut self, cmd: BridgeCmd) {
        self.bridge.send(cmd).unwrap();
    }

    fn until<T>(&mut self, what: &str, mut check: impl FnMut(&mut Self) -> Option<T>) -> T {
        let started = Instant::now();
        loop {
            while let Some(event) = self.bridge.try_recv() {
                self.events.push(event);
            }
            if let Some(found) = check(self) {
                return found;
            }
            assert!(
                started.elapsed() < LIMIT,
                "never: {what}; {:?}",
                self.world.asked("")
            );
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// The next event `pick` takes. Everything up to it is dropped.
    fn event<T>(&mut self, pick: impl Fn(&BridgeEvent) -> Option<T>) -> T {
        self.until("event", |rig| {
            let at = rig.events.iter().position(|event| pick(event).is_some())?;
            let found = pick(&rig.events[at]);
            rig.events.drain(..=at);
            found
        })
    }

    /// Waits until everything asked for so far has been handled.
    fn settle(&mut self) {
        self.send(BridgeCmd::OpenActivityButton {
            user_id: "1".into(),
            app_id: "1".into(),
            index: 9,
        });
        std::thread::sleep(Duration::from_millis(150));
    }

    fn game(&mut self) -> Program {
        let path = self.dir.join("discord-ipc-0");
        self.until("socket", |_| path.exists().then_some(()));
        let mut game = Program(UnixStream::connect(&path).unwrap());
        game.0.set_read_timeout(Some(LIMIT)).unwrap();
        game.write(0, &json!({ "v": 1, "client_id": GAME }));
        assert_eq!(game.read()["evt"], "READY");
        game
    }

    /// Someone else plays the game, in a party that can be joined.
    fn peer_plays(&self) {
        self.peer(json!([{
            "type": 0, "name": "Factory", "application_id": GAME, "session_id": "peer-session",
            "party": { "id": "party-1", "size": [1, 4] }, "flags": 2,
        }]));
    }

    fn peer_hears(&self, song: &str, start: i64) {
        self.peer(json!([{
            "type": 2, "name": "Spotify", "details": "Song", "sync_id": song, "flags": 48,
            "party": { "id": format!("spotify:{PEER}") }, "session_id": "peer-session",
            "timestamps": { "start": start, "end": start + 200_000 },
        }]));
    }

    fn peer(&self, activities: Value) {
        self.peer_with_status("online", activities);
    }

    fn peer_offline(&self) {
        self.peer_with_status("offline", json!([]));
    }

    fn peer_with_status(&self, status: &str, activities: Value) {
        let client_status = if status == "offline" {
            json!({})
        } else {
            json!({ "desktop": "online" })
        };
        self.world.push(
            "PRESENCE_UPDATE",
            json!({
                "user": { "id": PEER }, "status": status, "activities": activities,
                "client_status": client_status,
            }),
        );
    }

    fn peer_seen(&mut self) {
        self.event(|event| match event {
            BridgeEvent::Updates {
                presence_updates, ..
            } => presence_updates
                .iter()
                .any(|(id, p)| &**id == PEER && !p.activities.is_empty())
                .then_some(()),
            _ => None,
        });
    }

    fn peer_seen_empty(&mut self) {
        self.event(|event| match event {
            BridgeEvent::Updates {
                presence_updates, ..
            } => presence_updates
                .iter()
                .any(|(id, p)| &**id == PEER && p.activities.is_empty())
                .then_some(()),
            _ => None,
        });
    }
}

struct Program(UnixStream);

impl Program {
    fn write(&mut self, op: u32, value: &Value) {
        let body = value.to_string();
        let mut frame = op.to_le_bytes().to_vec();
        frame.extend((body.len() as u32).to_le_bytes());
        frame.extend(body.as_bytes());
        self.0.write_all(&frame).unwrap();
    }

    fn read(&mut self) -> Value {
        let mut head = [0; 8];
        self.0.read_exact(&mut head).unwrap();
        let length = u32::from_le_bytes([head[4], head[5], head[6], head[7]]);
        let mut body = vec![0; length as usize];
        self.0.read_exact(&mut body).unwrap();
        serde_json::from_slice(&body).unwrap()
    }

    fn command(&mut self, cmd: &str, evt: Option<&str>, args: Value) {
        self.write(
            1,
            &json!({ "cmd": cmd, "evt": evt, "args": args, "nonce": "n" }),
        );
        let reply = self.read();
        assert_ne!(reply["evt"], "ERROR", "{reply}");
    }

    fn play(&mut self) {
        self.command(
            "SET_ACTIVITY",
            None,
            json!({ "pid": 7, "activity": {
                "details": "Building", "state": "Together",
                "assets": { "large_image": "Map" },
                "party": { "id": "own-party", "size": [1, 4] },
                "secrets": { "join": "own-secret" },
            }}),
        );
    }
}

fn own(event: &BridgeEvent) -> Option<Vec<OwnActivity>> {
    match event {
        BridgeEvent::OwnActivities(own) => Some(own.clone()),
        _ => None,
    }
}

#[test]
fn a_game_is_shared_until_the_account_is_invisible() {
    let mut rig = Rig::sharing();
    let mut game = rig.game();
    game.play();
    let shown = rig.event(own);
    assert_eq!(&*shown[0].name, "Factory");
    assert_eq!(&*shown[0].large_image, "777");
    assert!(shown[0].joinable());

    let sent = rig.until("presence", |rig| rig.world.presences().pop());
    assert_eq!(
        sent["activities"],
        json!([{
            "name": "Factory", "type": 0, "application_id": GAME,
            "details": "Building", "state": "Together",
            "assets": { "large_image": "777" },
            "party": { "id": "own-party", "size": [1, 4] },
            "secrets": { "join": "own-secret" },
            "flags": 2,
        }])
    );

    rig.send(BridgeCmd::SetPresence(UserStatus::Invisible));
    assert!(rig.event(own).is_empty());
}

#[test]
fn nothing_listens_or_is_sent_by_default() {
    let mut rig = Rig::new(Settings::default());
    rig.settle();
    assert_eq!(std::fs::read_dir(&rig.dir).unwrap().count(), 0);
    assert!(rig.world.presences().is_empty());
    assert!(rig.world.asked("").iter().all(|a| !a.url.contains("games")));
}

#[test]
fn turning_sharing_off_disconnects_games() {
    let mut rig = Rig::sharing();
    let mut game = rig.game();
    game.play();
    rig.event(own);
    rig.send(BridgeCmd::SyncSettings(Box::default()));
    assert!(rig.event(own).is_empty());
    let mut rest = Vec::new();
    assert!(game.0.read_to_end(&mut rest).is_ok());
    assert!(!rig.dir.join("discord-ipc-0").exists());
}

fn join() -> BridgeCmd {
    BridgeCmd::JoinActivity {
        user_id: PEER.into(),
        app_id: GAME.into(),
        room_id: DM.into(),
        message_id: "42".into(),
    }
}

#[test]
fn an_accepted_invite_reaches_the_running_game() {
    let mut rig = Rig::sharing();
    let mut game = rig.game();
    game.command("SUBSCRIBE", Some("ACTIVITY_JOIN"), json!({}));
    rig.peer_plays();
    rig.peer_seen();
    rig.send(join());
    let told = game.read();
    assert_eq!(told["evt"], "ACTIVITY_JOIN");
    assert_eq!(told["data"]["secret"], "let-me-in");
    let asked = rig.world.asked("/activities/");
    assert!(asked[0].url.ends_with(&format!(
        "users/{PEER}/sessions/peer-session/activities/{GAME}/1?channel_id={DM}&message_id=42"
    )));
}

#[test]
fn an_accepted_invite_waits_for_the_game_to_start() {
    let mut rig = Rig::sharing();
    rig.peer_plays();
    rig.peer_seen();
    rig.send(join());
    let started = rig.event(|event| match event {
        BridgeEvent::LaunchGame(id) => Some(id.clone()),
        _ => None,
    });
    assert_eq!(&*started, GAME);
    let mut game = rig.game();
    game.command("SUBSCRIBE", Some("ACTIVITY_JOIN"), json!({}));
    assert_eq!(game.read()["data"]["secret"], "let-me-in");
}

#[test]
fn an_invite_waits_for_the_first_send_question() {
    let mut rig = Rig::sharing();
    let mut game = rig.game();
    game.play();
    rig.event(own);
    let invite = || BridgeCmd::InviteToActivity {
        room_id: DM.into(),
        app_id: Some(GAME.into()),
    };
    rig.send(invite());
    rig.event(|event| match event {
        BridgeEvent::ConfirmActivity { .. } => Some(()),
        _ => None,
    });
    assert!(rig.world.asked("/messages").is_empty());

    rig.send(BridgeCmd::ConfirmFirstSend);
    rig.send(invite());
    let sent = rig.until("invite", |rig| rig.world.asked("/messages").pop());
    assert_eq!(sent.method, "POST");
    assert_eq!(sent.body["application_id"], GAME);
    assert_eq!(
        sent.body["activity"],
        json!({ "type": 1, "session_id": "own-session", "party_id": "own-party" })
    );
}

#[test]
fn a_game_can_only_let_in_who_asked() {
    let mut rig = Rig::sharing();
    rig.send(BridgeCmd::ConfirmFirstSend);
    let mut game = rig.game();
    game.command("SUBSCRIBE", Some("ACTIVITY_JOIN_REQUEST"), json!({}));
    game.play();
    rig.event(own);
    game.command(
        "SEND_ACTIVITY_JOIN_INVITE",
        None,
        json!({ "user_id": PEER }),
    );
    rig.settle();
    assert!(rig.world.asked("/messages").is_empty());

    rig.world.push(
        "MESSAGE_CREATE",
        json!({
            "id": "4242", "channel_id": DM, "type": 0, "content": "",
            "timestamp": Utc::now().to_rfc3339(),
            "author": { "id": PEER, "username": "peer" },
            "application": { "id": GAME, "name": "Factory" },
            "activity": { "type": 5, "party_id": "own-party" },
        }),
    );
    let asked = game.read();
    assert_eq!(asked["evt"], "ACTIVITY_JOIN_REQUEST");
    assert_eq!(asked["data"]["user"]["id"], PEER);
    game.command(
        "SEND_ACTIVITY_JOIN_INVITE",
        None,
        json!({ "user_id": PEER }),
    );
    let sent = rig.until("answer", |rig| rig.world.asked("/messages").pop());
    assert_eq!(sent.body["activity"]["type"], 1);
}

#[test]
fn listening_along_follows_songs_until_they_end() {
    let mut rig = Rig::new(Settings::default());
    rig.peer_hears(SONG, now_ms() - 60_000);
    rig.peer_seen();
    rig.send(BridgeCmd::ListenAlong {
        user_id: PEER.into(),
    });
    let who = |event: &BridgeEvent| match event {
        BridgeEvent::Listening(who) => Some(who.clone()),
        _ => None,
    };
    assert_eq!(rig.event(who).as_deref(), Some(PEER));
    let played = rig.until("song", |rig| rig.world.asked("me/player/play").pop());
    assert_eq!(played.method, "PUT");
    assert_eq!(played.authorization, "Bearer spotify-token");
    assert_eq!(
        played.body["uris"],
        json!([format!("spotify:track:{SONG}")])
    );
    let position = played.body["position_ms"].as_i64().unwrap();
    assert!((60_000..70_000).contains(&position), "{position}");

    // The same song again is not played again.
    rig.peer_hears(SONG, now_ms() - 60_000);
    rig.peer_hears(NEXT_SONG, now_ms());
    let songs = rig.until("next song", |rig| {
        let all = rig.world.asked("me/player/play");
        (all.len() > 1).then_some(all)
    });
    assert_eq!(songs.len(), 2);
    assert_eq!(
        songs[1].body["uris"],
        json!([format!("spotify:track:{NEXT_SONG}")])
    );

    rig.peer_offline();
    assert_eq!(rig.event(who), None);
    assert!(rig.world.presences().is_empty(), "nothing was shared");
}

#[test]
fn listening_along_keeps_the_next_song_after_a_brief_gap() {
    let mut rig = Rig::new(Settings::default());
    rig.peer_hears(SONG, now_ms() - 60_000);
    rig.peer_seen();
    rig.send(BridgeCmd::ListenAlong {
        user_id: PEER.into(),
    });
    let who = |event: &BridgeEvent| match event {
        BridgeEvent::Listening(who) => Some(who.clone()),
        _ => None,
    };
    assert_eq!(rig.event(who).as_deref(), Some(PEER));
    rig.until("first song", |rig| rig.world.asked("me/player/play").pop());

    // Discord briefly reports the host online without a Spotify activity between tracks.
    rig.peer(json!([]));
    rig.peer_seen_empty();
    rig.peer_hears(NEXT_SONG, now_ms());
    let songs = rig.until("next song after gap", |rig| {
        let all = rig.world.asked("me/player/play");
        (all.len() > 1).then_some(all)
    });
    assert_eq!(songs.len(), 2);
    assert_eq!(
        songs[1].body["uris"],
        json!([format!("spotify:track:{NEXT_SONG}")])
    );
}

#[test]
fn songs_need_an_id_and_to_be_playing() {
    let track = Track {
        id: SONG.into(),
        title: "Title".into(),
        artist: "One; Two".into(),
        album: "Album".into(),
        art: "abc".into(),
        duration_ms: 200_000,
        position_ms: 50_000,
        at_ms: 1_000_000,
        playing: true,
    };
    let own = song_activity(&track, None, "spotify:101").unwrap();
    assert!(own.is_spotify());
    assert_eq!((own.start, own.end), (Some(950_000), Some(1_150_000)));
    assert_eq!(&*own.large_image, "spotify:abc");
    let paused = Track {
        playing: false,
        ..track.clone()
    };
    assert!(song_activity(&paused, None, "").is_none());
    let ad = Track {
        id: "".into(),
        ..track
    };
    assert!(song_activity(&ad, None, "").is_none());
}

#[test]
fn only_applications_can_be_started() {
    assert_eq!(launch_address("123").as_deref(), Some("discord-123://"));
    assert_eq!(launch_address("evil://x"), None);
}

fn runtime() -> tokio::runtime::Runtime {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .unwrap()
}

fn controller() -> SessionController {
    SessionController::new(
        Arc::new(TransportGuard::offline()),
        Arc::new(aaacord_net::identity::Identity::new()),
    )
}

fn following(song: &str, title: &str, round: u64, gap_round: Option<u64>) -> Following {
    let now = now_ms();
    Following {
        user: PEER.into(),
        party: format!("spotify:{PEER}").into(),
        song: song.into(),
        title: title.into(),
        start: now - 50_000,
        end: Some(now + 200_000),
        asked: Instant::now() - Duration::from_secs(30),
        round,
        gap_round,
    }
}

fn hears(song: &str, start: i64) -> Value {
    json!([{
        "type": 2, "name": "Spotify", "details": "Song", "sync_id": song, "flags": 48,
        "party": { "id": format!("spotify:{PEER}") }, "session_id": "peer-session",
        "timestamps": { "start": start, "end": start + 200_000 },
    }])
}

fn presence_apply(controller: &mut SessionController, status: &str, activities: Value) {
    let client_status = if status == "offline" {
        json!({})
    } else {
        json!({ "desktop": "online" })
    };
    controller.reducer.directory.presence.apply(
        &json!({
            "user": { "id": PEER }, "status": status, "activities": activities,
            "client_status": client_status,
        }),
        None,
    );
}

fn session_for(world: Arc<World>) -> Arc<Session> {
    let transports = Transports {
        http: Arc::new(Http(world.clone())),
        sockets: Arc::new(Sockets(world)),
    };
    Arc::new(
        Session::new(
            Secret::new("token"),
            transports,
            Arc::new(aaacord_net::identity::Identity::new()),
        )
        .unwrap(),
    )
}

#[test]
fn a_long_host_gap_unfollows_and_stale_rounds_do_not() {
    runtime().block_on(async {
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (mut local, _) = Local::new(None, events_tx);
        let mut controller = controller();
        let mut workspace = Workspace::new(ME, "me");
        let settings = Settings::default();
        presence_apply(&mut controller, "online", json!([]));

        local.following = Some(following(SONG, "Song", 0, None));
        assert!(!local.follow(&controller, &settings).await);
        let round = local
            .following
            .as_ref()
            .unwrap()
            .gap_round
            .expect("a gap timer");
        assert!(!local.follow(&controller, &settings).await);
        assert_eq!(local.following.as_ref().unwrap().gap_round, Some(round));

        // A timer from an older round is stale.
        assert!(
            !local
                .event(
                    LocalEvent::FollowGap(round.wrapping_sub(1)),
                    &mut controller,
                    &mut workspace,
                    &settings,
                )
                .await
        );
        assert!(local.following.is_some());

        // The matching timer unfollows.
        let _ = local
            .event(
                LocalEvent::FollowGap(round),
                &mut controller,
                &mut workspace,
                &settings,
            )
            .await;
        assert!(local.following.is_none());
        assert!(matches!(
            events_rx.try_recv().unwrap(),
            BridgeEvent::Listening(None)
        ));
    });
}

#[test]
fn an_offline_host_unfollows_at_once() {
    runtime().block_on(async {
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let (mut local, _) = Local::new(None, events_tx);
        let mut controller = controller();
        let settings = Settings::default();
        presence_apply(&mut controller, "offline", json!([]));
        local.following = Some(following(SONG, "Song", 0, None));
        local.follow(&controller, &settings).await;
        assert!(local.following.is_none());
    });
}

#[test]
fn a_finished_local_song_does_not_cancel_listen_along() {
    runtime().block_on(async {
        let (events_tx, mut events_rx) = mpsc::unbounded_channel();
        let (mut local, _) = Local::new(None, events_tx);
        let mut controller = controller();
        let settings = Settings::default();
        let base = Track {
            id: SONG.into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            art: "".into(),
            duration_ms: 200_000,
            position_ms: 50_000,
            at_ms: now_ms(),
            playing: true,
        };

        // Within SETTLE nothing cancels following.
        let mut settling = following(SONG, "Song", 0, None);
        settling.asked = Instant::now();
        local.following = Some(settling);
        local.check_following(None);
        assert!(local.following.is_some());

        local.following = Some(following(SONG, "Song", 0, None));
        // Near the end of the local track is still part of listening along.
        local.check_following(Some(&Track {
            position_ms: 196_000,
            ..base.clone()
        }));
        assert!(local.following.is_some());
        // Finished and reset to the start, paused.
        local.check_following(Some(&Track {
            position_ms: 0,
            playing: false,
            ..base.clone()
        }));
        assert!(local.following.is_some());
        // Windows names the song by title with different case.
        local.check_following(Some(&Track {
            id: "".into(),
            title: "  song  ".into(),
            ..base
        }));
        assert!(local.following.is_some());

        // The host's next song is followed and played.
        presence_apply(&mut controller, "online", hears(NEXT_SONG, now_ms()));
        local.follow(&controller, &settings).await;
        assert_eq!(&*local.following.as_ref().unwrap().song, NEXT_SONG);
        assert!(events_rx.try_recv().is_err(), "no unfollow was sent");
    });
}

#[test]
fn a_member_list_update_follows_the_hosts_next_song() {
    runtime().block_on(async {
        let (events_tx, _events_rx) = mpsc::unbounded_channel();
        let (mut local, _) = Local::new(None, events_tx);
        let mut controller = controller();
        let mut workspace = Workspace::new(ME, "me");
        let settings = Settings::default();
        presence_apply(&mut controller, "online", hears(NEXT_SONG, now_ms()));
        local.following = Some(following(SONG, "Song", 0, None));
        let _ = local
            .updates(
                &[SessionUpdate::MemberListUpdated { visible: true }],
                &mut controller,
                &mut workspace,
                &settings,
            )
            .await;
        assert_eq!(&*local.following.as_ref().unwrap().song, NEXT_SONG);
    });
}

#[test]
fn play_uses_the_linked_spotify_api_before_the_local_player() {
    runtime().block_on(async {
        let world = Arc::new(World::default());
        let session = session_for(world.clone());
        let called = Arc::new(AtomicU32::new(0));
        let local_called = called.clone();
        let error = play_with(
            session,
            SONG.into(),
            now_ms() - 10_000,
            true,
            move |id, position| {
                assert_eq!(id, SONG);
                assert!((9_000..12_000).contains(&position), "{position}");
                local_called.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await;
        assert_eq!(error, None);
        assert_eq!(called.load(Ordering::SeqCst), 0);
        let asked = world.asked("me/player/play");
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0].method, "PUT");
        assert_eq!(
            asked[0].body["uris"],
            json!([format!("spotify:track:{SONG}")])
        );
    });
}

#[test]
fn play_falls_back_to_the_local_player_when_spotify_fails() {
    runtime().block_on(async {
        let world = Arc::new(World::default());
        world.play_status.store(404, Ordering::SeqCst);
        let session = session_for(world.clone());
        let called = Arc::new(AtomicU32::new(0));
        let local_called = called.clone();
        let saw_api = Arc::new(AtomicBool::new(false));
        let saw_api_local = saw_api.clone();
        let world_check = world.clone();
        let error = play_with(
            session,
            SONG.into(),
            now_ms() - 5_000,
            true,
            move |id, position| {
                saw_api_local.store(
                    world_check.asked("me/player/play").len() == 1
                        && id.as_str() == SONG
                        && (4_000..6_000).contains(&position),
                    Ordering::SeqCst,
                );
                local_called.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await;
        assert_eq!(error, None);
        assert_eq!(called.load(Ordering::SeqCst), 1);
        assert!(saw_api.load(Ordering::SeqCst));
        assert_eq!(world.asked("me/player/play").len(), 1);
    });
}

#[test]
fn play_falls_back_to_the_local_player_when_not_linked() {
    runtime().block_on(async {
        let world = Arc::new(World::default());
        world.unlinked.store(true, Ordering::SeqCst);
        let session = session_for(world.clone());
        let called = Arc::new(AtomicU32::new(0));
        let local_called = called.clone();
        let saw_no_api = Arc::new(AtomicBool::new(false));
        let saw_no_api_local = saw_no_api.clone();
        let world_check = world.clone();
        let error = play_with(
            session,
            SONG.into(),
            now_ms() - 2_000,
            true,
            move |id, position| {
                saw_no_api_local.store(
                    world_check.asked("me/player/play").is_empty()
                        && id.as_str() == SONG
                        && (1_000..3_000).contains(&position),
                    Ordering::SeqCst,
                );
                local_called.fetch_add(1, Ordering::SeqCst);
                Ok(())
            },
        )
        .await;
        assert_eq!(error, None);
        assert_eq!(called.load(Ordering::SeqCst), 1);
        assert!(saw_no_api.load(Ordering::SeqCst));
        assert!(world.asked("me/player/play").is_empty());
    });
}
