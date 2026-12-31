//! Local pipe or socket that games and apps connect to.

mod frame;
mod protocol;
mod transport;

use crate::rpc::frame::{
    Opcode, ReadFrameError, close_code, encode_close, encode_frame, error_code, read_frame,
};
use crate::rpc::protocol::{
    activity_join_dispatch, activity_join_request_dispatch, activity_reply_data, convert_activity,
    error_reply, is_supported_subscription, parse_handshake, parse_pid, parse_snowflake_value,
    ready_dispatch,
};
use crate::rpc::transport::{RpcListener, RpcStream, SocketGuard};
use aaacord_types::activity::OwnActivity;
use aaacord_types::{Id, Text};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io;
#[cfg(unix)]
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::io::AsyncWriteExt;
use tokio::sync::mpsc::error::TrySendError;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, watch};
use tokio::task::JoinHandle;
use tokio::time::timeout;

const MAX_CONNECTIONS: usize = 32;
const OUTGOING_QUEUE_CAP: usize = 32;
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);
const CLOSE_WRITE_TIMEOUT: Duration = Duration::from_millis(500);
/// Wait after a failed accept.
const ACCEPT_RETRY: Duration = Duration::from_millis(500);

/// Where to listen. Default finds the platform location; tests pass their own.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum Endpoint {
    #[default]
    Platform,
    #[cfg(unix)]
    Directory(PathBuf),
    #[cfg(windows)]
    PipePrefix(String),
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RpcUser {
    pub id: Id,
    pub username: Text,
    pub global_name: Text,
    pub avatar: Text,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RpcEvent {
    /// `client` identifies the connection. None when it cleared its activity or disconnected.
    Activity {
        client: u64,
        app_id: Id,
        pid: Option<u32>,
        activity: Option<Box<OwnActivity>>,
    },
    /// SEND_ACTIVITY_JOIN_INVITE and ACTIVITY_INVITE_USER
    InviteUser { app_id: Id, user_id: Id },
    /// CLOSE_ACTIVITY_JOIN_REQUEST
    DeclineUser { app_id: Id, user_id: Id },
    /// Sent when a connection subscribes to ACTIVITY_JOIN.
    Subscribed { app_id: Id },
}

#[derive(Default)]
struct Subscriptions {
    join: bool,
    spectate: bool,
    join_request: bool,
    invite: bool,
}

impl Subscriptions {
    fn set(&mut self, evt: &str, value: bool) -> bool {
        let slot = match evt {
            "ACTIVITY_JOIN" => &mut self.join,
            "ACTIVITY_SPECTATE" => &mut self.spectate,
            "ACTIVITY_JOIN_REQUEST" => &mut self.join_request,
            "ACTIVITY_INVITE" => &mut self.invite,
            _ => return false,
        };
        let prev = *slot;
        *slot = value;
        prev != value
    }
}

struct ClientHandle {
    app_id: Id,
    tx: mpsc::Sender<Vec<u8>>,
    close: watch::Sender<bool>,
    subscriptions: Subscriptions,
}

#[derive(Default)]
struct Registry {
    next_id: u64,
    clients: HashMap<u64, ClientHandle>,
}

pub struct RpcServer {
    address: String,
    registry: Arc<Mutex<Registry>>,
    shutdown: watch::Sender<bool>,
    accept_task: JoinHandle<()>,
    _guard: Option<SocketGuard>,
}

impl RpcServer {
    /// Must be called inside a tokio runtime with IO enabled. Binds the first free slot of discord-ipc-0..=9.
    pub async fn start(
        endpoint: Endpoint,
        user: RpcUser,
        events: mpsc::UnboundedSender<RpcEvent>,
    ) -> io::Result<Self> {
        let mut listener = transport::bind(endpoint).await?;
        let address = listener.address().to_string();
        let guard = listener.take_guard();

        let registry = Arc::new(Mutex::new(Registry::default()));
        let (shutdown, shutdown_rx) = watch::channel(false);
        let permits = Arc::new(Semaphore::new(MAX_CONNECTIONS));

        let accept_task = tokio::spawn(accept_loop(
            listener,
            user,
            events,
            Arc::clone(&registry),
            permits,
            shutdown_rx,
        ));

        Ok(Self {
            address,
            registry,
            shutdown,
            accept_task,
            _guard: guard,
        })
    }

    /// Hands a join secret to every connection of the application that subscribed to ACTIVITY_JOIN. True if at least one got it.
    pub fn join(&self, app_id: &str, secret: &str) -> bool {
        let encoded = encode_frame(Opcode::Frame, &activity_join_dispatch(secret));
        self.dispatch_to_subscribers(app_id, |s| s.join, encoded)
    }

    /// Tells the application that someone asks to join (ACTIVITY_JOIN_REQUEST). True if a connection was subscribed.
    pub fn join_request(&self, app_id: &str, user: &RpcUser) -> bool {
        let encoded = encode_frame(Opcode::Frame, &activity_join_request_dispatch(user));
        self.dispatch_to_subscribers(app_id, |s| s.join_request, encoded)
    }

    /// Full path of the socket or pipe.
    pub fn address(&self) -> &str {
        &self.address
    }

    fn dispatch_to_subscribers(
        &self,
        app_id: &str,
        predicate: impl Fn(&Subscriptions) -> bool,
        encoded: Vec<u8>,
    ) -> bool {
        let mut reg = match self.registry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };

        let mut delivered = false;
        let mut drop_ids = Vec::new();

        for (&id, client) in &reg.clients {
            if &*client.app_id != app_id || !predicate(&client.subscriptions) {
                continue;
            }
            match client.tx.try_send(encoded.clone()) {
                Ok(()) => delivered = true,
                Err(TrySendError::Full(_)) => {
                    let _ = client.close.send(true);
                    drop_ids.push(id);
                }
                Err(TrySendError::Closed(_)) => {
                    drop_ids.push(id);
                }
            }
        }

        for id in drop_ids {
            reg.clients.remove(&id);
        }

        delivered
    }
}

impl Drop for RpcServer {
    fn drop(&mut self) {
        let _ = self.shutdown.send(true);
        self.accept_task.abort();
        if let Ok(mut reg) = self.registry.lock() {
            for (_, client) in reg.clients.drain() {
                let _ = client.close.send(true);
            }
        }
    }
}

async fn accept_loop(
    mut listener: RpcListener,
    user: RpcUser,
    events: mpsc::UnboundedSender<RpcEvent>,
    registry: Arc<Mutex<Registry>>,
    permits: Arc<Semaphore>,
    mut shutdown: watch::Receiver<bool>,
) {
    loop {
        let stream = tokio::select! {
            biased;
            _ = shutdown.changed() => break,
            res = listener.accept() => match res {
                Ok(stream) => stream,
                Err(_) => {
                    // Out of file handles, or a program that connected and left at once.
                    tokio::select! {
                        biased;
                        _ = shutdown.changed() => break,
                        () = tokio::time::sleep(ACCEPT_RETRY) => continue,
                    }
                }
            }
        };

        let Ok(permit) = Arc::clone(&permits).try_acquire_owned() else {
            drop(stream);
            continue;
        };

        tokio::spawn(handle_connection(
            stream,
            user.clone(),
            events.clone(),
            Arc::clone(&registry),
            shutdown.clone(),
            permit,
        ));
    }
}

async fn send_close_direct<W: AsyncWriteExt + Unpin>(writer: &mut W, code: u16, message: &str) {
    let bytes = encode_close(code, message);
    let _ = timeout(CLOSE_WRITE_TIMEOUT, writer.write_all(&bytes)).await;
    let _ = timeout(CLOSE_WRITE_TIMEOUT, writer.shutdown()).await;
}

async fn handle_connection(
    stream: RpcStream,
    user: RpcUser,
    events: mpsc::UnboundedSender<RpcEvent>,
    registry: Arc<Mutex<Registry>>,
    mut shutdown: watch::Receiver<bool>,
    _permit: OwnedSemaphorePermit,
) {
    let (mut reader, mut writer) = tokio::io::split(stream);

    // Handshake phase with 10 s timeout.
    let handshake_res = tokio::select! {
        biased;
        _ = shutdown.changed() => return,
        res = timeout(HANDSHAKE_TIMEOUT, read_frame(&mut reader)) => res,
    };

    let app_id = match handshake_res {
        Err(_) => {
            send_close_direct(&mut writer, close_code::NORMAL, "Handshake timed out").await;
            return;
        }
        Ok(Ok(None)) | Ok(Err(ReadFrameError::Io)) => return,
        Ok(Err(ReadFrameError::Frame(err))) => {
            send_close_direct(&mut writer, close_code::UNSUPPORTED, err.message()).await;
            return;
        }
        Ok(Ok(Some(frame))) => match frame.opcode {
            Opcode::Close => return,
            Opcode::Handshake => match parse_handshake(&frame.payload) {
                Ok(app_id) => app_id,
                Err((code, msg)) => {
                    send_close_direct(&mut writer, code, msg).await;
                    return;
                }
            },
            _ => {
                send_close_direct(&mut writer, close_code::UNSUPPORTED, "Handshake required").await;
                return;
            }
        },
    };

    let (tx, mut rx) = mpsc::channel::<Vec<u8>>(OUTGOING_QUEUE_CAP);
    let (close_tx, mut close_rx) = watch::channel(false);

    if tx
        .try_send(encode_frame(Opcode::Frame, &ready_dispatch(&user)))
        .is_err()
    {
        return;
    }

    let client_id = {
        let mut reg = match registry.lock() {
            Ok(guard) => guard,
            Err(poisoned) => poisoned.into_inner(),
        };
        reg.next_id += 1;
        let id = reg.next_id;
        reg.clients.insert(
            id,
            ClientHandle {
                app_id: app_id.clone(),
                tx: tx.clone(),
                close: close_tx.clone(),
                subscriptions: Subscriptions::default(),
            },
        );
        id
    };

    let mut writer_shutdown = shutdown.clone();
    let mut writer_close = close_rx.clone();
    let writer_task = tokio::spawn(async move {
        loop {
            let bytes = tokio::select! {
                biased;
                _ = writer_shutdown.changed() => break,
                _ = writer_close.changed() => break,
                msg = rx.recv() => match msg {
                    Some(bytes) => bytes,
                    None => break,
                }
            };
            let write_done = tokio::select! {
                biased;
                _ = writer_shutdown.changed() => false,
                _ = writer_close.changed() => false,
                res = writer.write_all(&bytes) => res.is_ok(),
            };
            if !write_done {
                break;
            }
        }
        let _ = writer.shutdown().await;
    });

    let mut last_activity: Option<OwnActivity> = None;
    let mut last_pid: Option<u32> = None;
    let mut immediate_close = false;

    loop {
        let frame = tokio::select! {
            biased;
            _ = shutdown.changed() => {
                immediate_close = true;
                break;
            }
            _ = close_rx.changed() => {
                immediate_close = true;
                break;
            }
            res = read_frame(&mut reader) => match res {
                Ok(Some(frame)) => frame,
                Ok(None) | Err(ReadFrameError::Io) => break,
                Err(ReadFrameError::Frame(err)) => {
                    if tx.try_send(encode_close(close_code::UNSUPPORTED, err.message())).is_err() {
                        immediate_close = true;
                    }
                    break;
                }
            }
        };

        match frame.opcode {
            Opcode::Close => {
                immediate_close = true;
                break;
            }
            Opcode::Ping => {
                if tx
                    .try_send(encode_frame(Opcode::Pong, &frame.payload))
                    .is_err()
                {
                    immediate_close = true;
                    break;
                }
            }
            Opcode::Pong => {}
            Opcode::Handshake => {
                if tx
                    .try_send(encode_close(close_code::UNSUPPORTED, "Already handshook"))
                    .is_err()
                {
                    immediate_close = true;
                }
                break;
            }
            Opcode::Frame => {
                let reply = handle_command(
                    client_id,
                    &app_id,
                    &frame.payload,
                    &registry,
                    &events,
                    &mut last_activity,
                    &mut last_pid,
                );
                if tx.try_send(encode_frame(Opcode::Frame, &reply)).is_err() {
                    immediate_close = true;
                    break;
                }
            }
        }
    }

    if let Ok(mut reg) = registry.lock() {
        reg.clients.remove(&client_id);
    }
    drop(tx);

    if immediate_close || timeout(CLOSE_WRITE_TIMEOUT, writer_task).await.is_err() {
        let _ = close_tx.send(true);
    }

    if last_activity.is_some() {
        let _ = events.send(RpcEvent::Activity {
            client: client_id,
            app_id,
            pid: last_pid,
            activity: None,
        });
    }
}

fn handle_command(
    client_id: u64,
    app_id: &Id,
    payload: &Value,
    registry: &Arc<Mutex<Registry>>,
    events: &mpsc::UnboundedSender<RpcEvent>,
    last_activity: &mut Option<OwnActivity>,
    last_pid: &mut Option<u32>,
) -> Value {
    let nonce = payload.get("nonce").cloned().unwrap_or(Value::Null);
    let Some(cmd) = payload.get("cmd").and_then(Value::as_str) else {
        return error_reply("", nonce, error_code::INVALID_PAYLOAD, "Missing command");
    };
    let args = payload.get("args").unwrap_or(&Value::Null);

    match cmd {
        "SET_ACTIVITY" => {
            let pid = parse_pid(args);
            if pid.is_some() {
                *last_pid = pid;
            }
            let raw_activity = args.get("activity").unwrap_or(&Value::Null);
            match convert_activity(app_id, raw_activity) {
                Ok(next) => {
                    let reply_data = match &next {
                        Some(act) => activity_reply_data(act, app_id),
                        None => Value::Null,
                    };
                    if *last_activity != next {
                        *last_activity = next.clone();
                        let _ = events.send(RpcEvent::Activity {
                            client: client_id,
                            app_id: app_id.clone(),
                            pid: pid.or(*last_pid),
                            activity: next.map(Box::new),
                        });
                    }
                    json!({
                        "cmd": cmd,
                        "evt": Value::Null,
                        "data": reply_data,
                        "nonce": nonce,
                    })
                }
                Err(msg) => error_reply(cmd, nonce, error_code::INVALID_PAYLOAD, msg),
            }
        }
        "SUBSCRIBE" | "UNSUBSCRIBE" => {
            let evt = payload.get("evt").and_then(Value::as_str).unwrap_or("");
            if !is_supported_subscription(evt) {
                return error_reply(cmd, nonce, error_code::INVALID_EVENT, "Invalid event");
            }
            let subscribe = cmd == "SUBSCRIBE";
            let changed = if let Ok(mut reg) = registry.lock() {
                reg.clients
                    .get_mut(&client_id)
                    .is_some_and(|c| c.subscriptions.set(evt, subscribe))
            } else {
                false
            };
            if subscribe && changed && evt == "ACTIVITY_JOIN" {
                let _ = events.send(RpcEvent::Subscribed {
                    app_id: app_id.clone(),
                });
            }
            json!({
                "cmd": cmd,
                "evt": Value::Null,
                "data": { "evt": evt },
                "nonce": nonce,
            })
        }
        "SEND_ACTIVITY_JOIN_INVITE" | "ACTIVITY_INVITE_USER" => {
            let Some(user_id) = args.get("user_id").and_then(parse_snowflake_value) else {
                return error_reply(cmd, nonce, error_code::INVALID_PAYLOAD, "Invalid user_id");
            };
            let _ = events.send(RpcEvent::InviteUser {
                app_id: app_id.clone(),
                user_id,
            });
            json!({
                "cmd": cmd,
                "evt": Value::Null,
                "data": Value::Null,
                "nonce": nonce,
            })
        }
        "CLOSE_ACTIVITY_JOIN_REQUEST" => {
            let Some(user_id) = args.get("user_id").and_then(parse_snowflake_value) else {
                return error_reply(cmd, nonce, error_code::INVALID_PAYLOAD, "Invalid user_id");
            };
            let _ = events.send(RpcEvent::DeclineUser {
                app_id: app_id.clone(),
                user_id,
            });
            json!({
                "cmd": cmd,
                "evt": Value::Null,
                "data": Value::Null,
                "nonce": nonce,
            })
        }
        _ => error_reply(
            cmd,
            nonce,
            error_code::INVALID_COMMAND,
            "Unsupported command",
        ),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use crate::rpc::frame::{Frame, MAX_FRAME_LEN};
    use std::fs;
    use std::os::unix::net::UnixListener as StdUnixListener;
    use std::sync::atomic::{AtomicU64, Ordering};
    use tokio::net::UnixStream;

    static TEST_DIR_SEQ: AtomicU64 = AtomicU64::new(0);

    struct TempDir {
        path: PathBuf,
    }

    impl TempDir {
        fn new(label: &str) -> Self {
            let seq = TEST_DIR_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!(
                "houki-rpc-test-{}-{}-{}",
                std::process::id(),
                label,
                seq
            ));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn test_user() -> RpcUser {
        RpcUser {
            id: "100000000000000001".into(),
            username: "tester".into(),
            global_name: "Test User".into(),
            avatar: "abc123".into(),
        }
    }

    async fn read_next(stream: &mut UnixStream) -> Option<Frame> {
        timeout(Duration::from_secs(2), read_frame(stream))
            .await
            .expect("timed out reading frame")
            .expect("invalid frame from server")
    }

    async fn handshake(stream: &mut UnixStream, app_id: &str) -> Frame {
        let hs = encode_frame(Opcode::Handshake, &json!({"v": 1, "client_id": app_id}));
        stream.write_all(&hs).await.unwrap();
        read_next(stream).await.expect("expected READY")
    }

    #[tokio::test]
    async fn handshake_ready_activity_clear_and_disconnect() {
        let dir = TempDir::new("basic");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = RpcServer::start(Endpoint::Directory(dir.path.clone()), test_user(), tx)
            .await
            .unwrap();

        let mut client = UnixStream::connect(server.address()).await.unwrap();
        let ready = handshake(&mut client, "123456789012345678").await;
        assert_eq!(ready.opcode, Opcode::Frame);
        assert_eq!(ready.payload["cmd"], "DISPATCH");
        assert_eq!(ready.payload["evt"], "READY");
        assert_eq!(ready.payload["nonce"], Value::Null);
        assert_eq!(ready.payload["data"]["v"], 1);
        assert_eq!(
            ready.payload["data"]["config"]["cdn_host"],
            "cdn.discordapp.com"
        );
        assert_eq!(
            ready.payload["data"]["config"]["api_endpoint"],
            "//discord.com/api"
        );
        assert_eq!(ready.payload["data"]["config"]["environment"], "production");
        assert_eq!(ready.payload["data"]["user"]["id"], "100000000000000001");
        assert_eq!(ready.payload["data"]["user"]["username"], "tester");
        assert_eq!(ready.payload["data"]["user"]["discriminator"], "0");
        assert_eq!(ready.payload["data"]["user"]["global_name"], "Test User");
        assert_eq!(ready.payload["data"]["user"]["avatar"], "abc123");
        assert_eq!(
            ready.payload["data"]["user"]["avatar_decoration_data"],
            Value::Null
        );
        assert_eq!(ready.payload["data"]["user"]["bot"], false);

        // SET_ACTIVITY
        let set = encode_frame(
            Opcode::Frame,
            &json!({
                "cmd": "SET_ACTIVITY",
                "nonce": "n1",
                "args": {
                    "pid": 4321,
                    "activity": {
                        "name": "My Game",
                        "details": "In lobby",
                        "state": "Waiting",
                        "type": 0
                    }
                }
            }),
        );
        client.write_all(&set).await.unwrap();
        let reply = read_next(&mut client).await.unwrap();
        assert_eq!(reply.payload["cmd"], "SET_ACTIVITY");
        assert_eq!(reply.payload["evt"], Value::Null);
        assert_eq!(reply.payload["nonce"], "n1");
        assert_eq!(
            reply.payload["data"]["application_id"],
            "123456789012345678"
        );
        assert_eq!(reply.payload["data"]["name"], "My Game");
        assert_eq!(reply.payload["data"]["type"], 0);

        let ev = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        match ev {
            RpcEvent::Activity {
                app_id,
                pid,
                activity,
                ..
            } => {
                assert_eq!(&*app_id, "123456789012345678");
                assert_eq!(pid, Some(4321));
                let act = activity.unwrap();
                assert_eq!(&*act.name, "My Game");
                assert_eq!(&*act.details, "In lobby");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // Duplicate SET_ACTIVITY replies but does not emit another RpcEvent.
        client.write_all(&set).await.unwrap();
        let _ = read_next(&mut client).await.unwrap();
        assert!(rx.try_recv().is_err());

        // Clear activity.
        let clear = encode_frame(
            Opcode::Frame,
            &json!({
                "cmd": "SET_ACTIVITY",
                "nonce": "n2",
                "args": { "pid": 4321, "activity": null }
            }),
        );
        client.write_all(&clear).await.unwrap();
        let reply = read_next(&mut client).await.unwrap();
        assert_eq!(reply.payload["data"], Value::Null);
        assert_eq!(reply.payload["nonce"], "n2");

        let ev = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(ev, RpcEvent::Activity { activity: None, .. }));

        // Set again then disconnect -> should emit None.
        client.write_all(&set).await.unwrap();
        let _ = read_next(&mut client).await.unwrap();
        let _ = timeout(Duration::from_secs(2), rx.recv()).await.unwrap();

        drop(client);
        let ev = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert!(matches!(
            ev,
            RpcEvent::Activity {
                pid: Some(4321),
                activity: None,
                ..
            }
        ));
    }

    #[tokio::test]
    async fn bad_handshake_oversized_garbage_and_pre_handshake_frame() {
        let dir = TempDir::new("bad-frames");
        let (tx, _rx) = mpsc::unbounded_channel();
        let server = RpcServer::start(Endpoint::Directory(dir.path.clone()), test_user(), tx)
            .await
            .unwrap();

        // Bad version -> 4004
        let mut c = UnixStream::connect(server.address()).await.unwrap();
        c.write_all(&encode_frame(
            Opcode::Handshake,
            &json!({"v": 2, "client_id": "123456"}),
        ))
        .await
        .unwrap();
        let close = read_next(&mut c).await.unwrap();
        assert_eq!(close.opcode, Opcode::Close);
        assert_eq!(close.payload["code"], close_code::INVALID_VERSION);

        // Bad client_id -> 4000
        let mut c = UnixStream::connect(server.address()).await.unwrap();
        c.write_all(&encode_frame(
            Opcode::Handshake,
            &json!({"v": 1, "client_id": "abc"}),
        ))
        .await
        .unwrap();
        let close = read_next(&mut c).await.unwrap();
        assert_eq!(close.opcode, Opcode::Close);
        assert_eq!(close.payload["code"], close_code::INVALID_CLIENT_ID);

        // Frame before handshake -> 1003
        let mut c = UnixStream::connect(server.address()).await.unwrap();
        c.write_all(&encode_frame(
            Opcode::Frame,
            &json!({"cmd": "SET_ACTIVITY"}),
        ))
        .await
        .unwrap();
        let close = read_next(&mut c).await.unwrap();
        assert_eq!(close.opcode, Opcode::Close);
        assert_eq!(close.payload["code"], close_code::UNSUPPORTED);

        // Oversized frame -> 1003
        let mut c = UnixStream::connect(server.address()).await.unwrap();
        let mut hdr = [0u8; 8];
        hdr[..4].copy_from_slice(&(Opcode::Handshake as u32).to_le_bytes());
        hdr[4..].copy_from_slice(&((MAX_FRAME_LEN + 10) as u32).to_le_bytes());
        c.write_all(&hdr).await.unwrap();
        let close = read_next(&mut c).await.unwrap();
        assert_eq!(close.opcode, Opcode::Close);
        assert_eq!(close.payload["code"], close_code::UNSUPPORTED);

        // Garbage JSON -> 1003
        let mut c = UnixStream::connect(server.address()).await.unwrap();
        let mut bad = Vec::new();
        bad.extend_from_slice(&(Opcode::Handshake as u32).to_le_bytes());
        bad.extend_from_slice(&4u32.to_le_bytes());
        bad.extend_from_slice(b"nope");
        c.write_all(&bad).await.unwrap();
        let close = read_next(&mut c).await.unwrap();
        assert_eq!(close.opcode, Opcode::Close);
        assert_eq!(close.payload["code"], close_code::UNSUPPORTED);
    }

    #[tokio::test]
    async fn slot_selection_stale_live_nonsocket_and_drop_cleanup() {
        let dir = TempDir::new("slots");

        // Slot 0: non-socket regular file -> must be left alone.
        let slot0 = dir.path.join("discord-ipc-0");
        fs::write(&slot0, b"keep me").unwrap();

        // Slot 1: live socket -> must be skipped without sending bytes.
        let slot1 = dir.path.join("discord-ipc-1");
        let _live = StdUnixListener::bind(&slot1).unwrap();

        // Slot 2: stale socket -> must be removed and taken over.
        let slot2 = dir.path.join("discord-ipc-2");
        {
            let _stale = StdUnixListener::bind(&slot2).unwrap();
        }
        assert!(slot2.exists());

        let (tx, _rx) = mpsc::unbounded_channel();
        let server = RpcServer::start(Endpoint::Directory(dir.path.clone()), test_user(), tx)
            .await
            .unwrap();

        assert_eq!(server.address(), slot2.to_string_lossy());
        assert_eq!(fs::read(&slot0).unwrap(), b"keep me");

        use std::os::unix::fs::PermissionsExt;
        let mode = fs::symlink_metadata(&slot2).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);

        // Drop removes our socket file.
        drop(server);
        assert!(!slot2.exists());
        assert_eq!(fs::read(&slot0).unwrap(), b"keep me");
    }

    #[tokio::test]
    async fn split_and_joined_frames_over_socket() {
        let dir = TempDir::new("split-joined");
        let (tx, _rx) = mpsc::unbounded_channel();
        let server = RpcServer::start(Endpoint::Directory(dir.path.clone()), test_user(), tx)
            .await
            .unwrap();

        let mut client = UnixStream::connect(server.address()).await.unwrap();
        let hs = encode_frame(
            Opcode::Handshake,
            &json!({"v": "1", "client_id": "1234567890"}),
        );
        // Send handshake split into two writes.
        client.write_all(&hs[..5]).await.unwrap();
        tokio::task::yield_now().await;
        client.write_all(&hs[5..]).await.unwrap();
        let ready = read_next(&mut client).await.unwrap();
        assert_eq!(ready.payload["evt"], "READY");

        // Send two PING frames joined in a single write.
        let mut joined = encode_frame(Opcode::Ping, &json!(1));
        joined.extend_from_slice(&encode_frame(Opcode::Ping, &json!(2)));
        client.write_all(&joined).await.unwrap();

        let p1 = read_next(&mut client).await.unwrap();
        let p2 = read_next(&mut client).await.unwrap();
        assert_eq!((p1.opcode, p1.payload), (Opcode::Pong, json!(1)));
        assert_eq!((p2.opcode, p2.payload), (Opcode::Pong, json!(2)));
    }

    #[tokio::test]
    async fn subscribe_join_join_request_invites_and_unknown_command() {
        let dir = TempDir::new("sub-join");
        let (tx, mut rx) = mpsc::unbounded_channel();
        let server = RpcServer::start(Endpoint::Directory(dir.path.clone()), test_user(), tx)
            .await
            .unwrap();

        let app_id = "222333444555";
        // Join without subscriber returns false.
        assert!(!server.join(app_id, "secret-1"));
        assert!(!server.join_request(app_id, &test_user()));

        let mut client = UnixStream::connect(server.address()).await.unwrap();
        let _ = handshake(&mut client, app_id).await;

        // Subscribe to ACTIVITY_JOIN.
        client
            .write_all(&encode_frame(
                Opcode::Frame,
                &json!({"cmd": "SUBSCRIBE", "evt": "ACTIVITY_JOIN", "nonce": "s1"}),
            ))
            .await
            .unwrap();
        let reply = read_next(&mut client).await.unwrap();
        assert_eq!(reply.payload["cmd"], "SUBSCRIBE");
        assert_eq!(reply.payload["evt"], Value::Null);
        assert_eq!(reply.payload["data"]["evt"], "ACTIVITY_JOIN");
        assert_eq!(reply.payload["nonce"], "s1");

        let ev = timeout(Duration::from_secs(2), rx.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            ev,
            RpcEvent::Subscribed {
                app_id: Id::from(app_id)
            }
        );

        // Join delivers to subscribed client.
        assert!(server.join(app_id, "secret-xyz"));
        let dispatch = read_next(&mut client).await.unwrap();
        assert_eq!(dispatch.payload["cmd"], "DISPATCH");
        assert_eq!(dispatch.payload["evt"], "ACTIVITY_JOIN");
        assert_eq!(dispatch.payload["data"]["secret"], "secret-xyz");

        // Subscribe to ACTIVITY_JOIN_REQUEST and receive join_request.
        client
            .write_all(&encode_frame(
                Opcode::Frame,
                &json!({"cmd": "SUBSCRIBE", "evt": "ACTIVITY_JOIN_REQUEST", "nonce": "s2"}),
            ))
            .await
            .unwrap();
        let _ = read_next(&mut client).await.unwrap();

        let requester = RpcUser {
            id: "999888777".into(),
            username: "friend".into(),
            global_name: "".into(),
            avatar: "".into(),
        };
        assert!(server.join_request(app_id, &requester));
        let dispatch = read_next(&mut client).await.unwrap();
        assert_eq!(dispatch.payload["cmd"], "DISPATCH");
        assert_eq!(dispatch.payload["evt"], "ACTIVITY_JOIN_REQUEST");
        assert_eq!(dispatch.payload["data"]["user"]["id"], "999888777");
        assert_eq!(dispatch.payload["data"]["user"]["global_name"], Value::Null);

        // Unsupported event -> ERROR 4004.
        client
            .write_all(&encode_frame(
                Opcode::Frame,
                &json!({"cmd": "SUBSCRIBE", "evt": "VOICE_SETTINGS_UPDATE", "nonce": "s3"}),
            ))
            .await
            .unwrap();
        let err = read_next(&mut client).await.unwrap();
        assert_eq!(err.payload["evt"], "ERROR");
        assert_eq!(err.payload["data"]["code"], error_code::INVALID_EVENT);

        // Invite and decline events.
        client
            .write_all(&encode_frame(
                Opcode::Frame,
                &json!({"cmd": "SEND_ACTIVITY_JOIN_INVITE", "nonce": "i1", "args": {"user_id": 777666555u64}}),
            ))
            .await
            .unwrap();
        let reply = read_next(&mut client).await.unwrap();
        assert_eq!(reply.payload["data"], Value::Null);
        assert_eq!(
            timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap(),
            RpcEvent::InviteUser {
                app_id: Id::from(app_id),
                user_id: Id::from("777666555"),
            }
        );

        client
            .write_all(&encode_frame(
                Opcode::Frame,
                &json!({"cmd": "CLOSE_ACTIVITY_JOIN_REQUEST", "nonce": "d1", "args": {"user_id": "777666555"}}),
            ))
            .await
            .unwrap();
        let reply = read_next(&mut client).await.unwrap();
        assert_eq!(reply.payload["data"], Value::Null);
        assert_eq!(
            timeout(Duration::from_secs(2), rx.recv())
                .await
                .unwrap()
                .unwrap(),
            RpcEvent::DeclineUser {
                app_id: Id::from(app_id),
                user_id: Id::from("777666555"),
            }
        );

        // Unknown / forbidden command -> ERROR 4002.
        client
            .write_all(&encode_frame(
                Opcode::Frame,
                &json!({"cmd": "AUTHORIZE", "nonce": "a1", "args": {}}),
            ))
            .await
            .unwrap();
        let err = read_next(&mut client).await.unwrap();
        assert_eq!(err.payload["cmd"], "AUTHORIZE");
        assert_eq!(err.payload["evt"], "ERROR");
        assert_eq!(err.payload["nonce"], "a1");
        assert_eq!(err.payload["data"]["code"], error_code::INVALID_COMMAND);

        // PING -> PONG.
        client
            .write_all(&encode_frame(Opcode::Ping, &json!({"n": 7})))
            .await
            .unwrap();
        let pong = read_next(&mut client).await.unwrap();
        assert_eq!(pong.opcode, Opcode::Pong);
        assert_eq!(pong.payload, json!({"n": 7}));
    }

    #[tokio::test]
    async fn stuck_reader_is_dropped() {
        let dir = TempDir::new("stuck");
        let (tx, _rx) = mpsc::unbounded_channel();
        let server = RpcServer::start(Endpoint::Directory(dir.path.clone()), test_user(), tx)
            .await
            .unwrap();

        let app_id = "555666777888";
        let mut client = UnixStream::connect(server.address()).await.unwrap();
        let _ = handshake(&mut client, app_id).await;

        client
            .write_all(&encode_frame(
                Opcode::Frame,
                &json!({"cmd": "SUBSCRIBE", "evt": "ACTIVITY_JOIN", "nonce": "s1"}),
            ))
            .await
            .unwrap();
        let _ = read_next(&mut client).await.unwrap();

        // Stop reading from `client` and flood with large join secrets until the bounded queue fills.
        let big_secret = "s".repeat(16 * 1024);
        let mut dropped = false;
        for _ in 0..256 {
            if !server.join(app_id, &big_secret) {
                dropped = true;
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(dropped, "stuck reader should have been dropped");
    }
}
