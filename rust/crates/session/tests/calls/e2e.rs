//! Two engines over loopback WebSocket and UDP with real DAVE and fake devices,
//! exchanging a tone. Real time: sockets do not advance a paused clock.

use crate::server::{Down, Server, lock};
use crate::support::*;
use aaacord_net::Identity;
use aaacord_net::transport::{
    BoxFuture, Headers, HttpRequest, HttpResponse, HttpTransport, RealSockets, Socket,
    SocketTransport, TransportError, Transports,
};
use aaacord_session::calls::GuardedConnector;
use aaacord_session::calls::contract::{CallCmd, Phase};
use aaacord_session::transport::TransportGuard;
use aaacord_voice::transport::Udp;
use futures_util::{SinkExt, StreamExt};
use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tokio::net::{TcpListener, UdpSocket};
use tokio::sync::mpsc;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{ErrorResponse, Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

/// The headers each handshake carried.
type Seen = Arc<Mutex<Vec<HashMap<String, String>>>>;

/// Sends the engine's `wss` voice URL to the loopback server instead.
struct Loopback(String);

impl SocketTransport for Loopback {
    fn connect<'a>(
        &'a self,
        url: &'a str,
        headers: Headers,
        max_message: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        assert_eq!(url, "wss://example.discord.media/?v=8");
        Box::pin(async move { RealSockets.connect(&self.0, headers, max_message).await })
    }
}

struct NoHttp;

impl HttpTransport for NoHttp {
    fn send(
        &self,
        _: HttpRequest,
        _: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        panic!("no HTTP");
    }
}

async fn serve_signal(listener: TcpListener, server: Server, seen: Seen) {
    loop {
        let Ok((stream, _)) = listener.accept().await else {
            return;
        };
        let (server, seen) = (server.clone(), seen.clone());
        tokio::spawn(async move {
            #[allow(clippy::result_large_err)]
            let record =
                |request: &Request, response: Response| -> Result<Response, ErrorResponse> {
                    let headers = request
                        .headers()
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_str().unwrap_or("").to_owned()))
                        .collect();
                    lock(&seen).push(headers);
                    Ok(response)
                };
            let Ok(socket) = tokio_tungstenite::accept_hdr_async(stream, record).await else {
                return;
            };
            let (mut sink, mut stream) = socket.split();
            let (down, mut messages) = mpsc::unbounded_channel();
            let index = lock(&server).connect(down);
            loop {
                tokio::select! {
                    message = messages.recv() => {
                        let message = match message {
                            Some(Down::Text(text)) => Message::text(text),
                            Some(Down::Binary(data)) => Message::binary(data),
                            Some(Down::Close(code)) => Message::Close(Some(CloseFrame {
                                code: code.into(),
                                reason: "".into(),
                            })),
                            None => break,
                        };
                        if sink.send(message).await.is_err() {
                            break;
                        }
                    }
                    message = stream.next() => match message {
                        Some(Ok(Message::Text(text))) => lock(&server).text(index, text.as_str()),
                        Some(Ok(Message::Binary(data))) => lock(&server).binary(index, &data),
                        Some(Ok(_)) => {}
                        _ => break,
                    },
                }
            }
            lock(&server).closed(index);
        });
    }
}

async fn serve_media(socket: Arc<UdpSocket>, server: Server) {
    let mut peers = HashMap::new();
    let mut buffer = vec![0; 4096];
    loop {
        let Ok((length, address)) = socket.recv_from(&mut buffer).await else {
            // Windows reports a closed peer port here.
            tokio::time::sleep(Duration::from_millis(10)).await;
            continue;
        };
        let reply = peers.entry(address).or_insert_with(|| {
            let (send, mut receive) = mpsc::unbounded_channel::<Vec<u8>>();
            let socket = socket.clone();
            tokio::spawn(async move {
                while let Some(data) = receive.recv().await {
                    let _ = socket.send_to(&data, address).await;
                }
            });
            send
        });
        lock(&server).datagram(&buffer[..length], reply);
    }
}

fn tone(frame: usize, hz: f64) -> Vec<i16> {
    (frame * 960..(frame + 1) * 960)
        .map(|i| (12_000.0 * (std::f64::consts::TAU * hz * i as f64 / 48_000.0).sin()) as i16)
        .collect()
}

/// How strongly `hz` is present in mono samples.
fn magnitude(samples: &[i16], hz: f64) -> f64 {
    let (mut real, mut imaginary) = (0.0, 0.0);
    for (i, &sample) in samples.iter().enumerate() {
        let angle = std::f64::consts::TAU * hz * i as f64 / 48_000.0;
        real += f64::from(sample) * angle.cos();
        imaginary += f64::from(sample) * angle.sin();
    }
    (real * real + imaginary * imaginary).sqrt() / samples.len() as f64
}

/// What the client's speakers play in the next 20 ms, as one channel.
fn hear(client: &Client, into: &mut Vec<i16>) {
    let mut out = vec![0i16; 1920];
    client.devices.listen(&mut out);
    into.extend(out.iter().step_by(2));
}

async fn eventually(mut done: impl FnMut() -> bool) -> bool {
    let end = Instant::now() + Duration::from_secs(20);
    while Instant::now() < end {
        if done() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    false
}

async fn engine(server: &Server, user: &'static str, url: &str) -> Client {
    let guard = Arc::new(TransportGuard::injected(Transports::new(
        NoHttp,
        Loopback(url.to_owned()),
    )));
    let (mut deps, parts) = deps(server, user, guard.clone());
    // The production voice socket and UDP.
    let identity = Arc::new(Identity::with_system(
        "en-US".into(),
        "Europe/London".into(),
    ));
    let connector_guard = guard.clone();
    deps.connector = Box::new(move || {
        Box::new(GuardedConnector::new(
            connector_guard.clone(),
            identity.clone(),
        ))
    });
    deps.datagrams = Box::new(|| Box::new(Udp::default()));
    Client::start(
        deps,
        parts,
        guard,
        Setup {
            user,
            ..Setup::default()
        },
    )
}

#[tokio::test(flavor = "current_thread")]
async fn two_engines_exchange_a_tone_over_loopback() {
    let server = server();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let media = Arc::new(UdpSocket::bind("127.0.0.1:0").await.unwrap());
    lock(&server).port = media.local_addr().unwrap().port();
    let seen = Seen::default();
    let signal_task = tokio::spawn(serve_signal(listener, server.clone(), seen.clone()));
    let media_task = tokio::spawn(serve_media(media, server.clone()));

    let mut first = engine(&server, ME, &url).await;
    let mut second = engine(&server, PEER, &url).await;
    first.join(guild_room(ROOM)).await;
    assert!(
        eventually(|| first.phase() == Some(Phase::WaitingForPeers)).await,
        "{:?}",
        first.failures()
    );
    assert_eq!(first.devices.captures(), 0);
    second.join(guild_room(ROOM)).await;
    assert!(
        eventually(|| {
            first.phase() == Some(Phase::Ready) && second.phase() == Some(Phase::Ready)
        })
        .await,
        "{:?} {:?}",
        first.failures(),
        second.failures()
    );

    // Each side speaks its own tone, in real time, and listens.
    let (mut at_first, mut at_second) = (Vec::new(), Vec::new());
    let mut clock = tokio::time::interval(Duration::from_millis(20));
    for frame in 0..100 {
        clock.tick().await;
        first.devices.speak(&tone(frame, 440.0));
        second.devices.speak(&tone(frame, 880.0));
        hear(&first, &mut at_first);
        hear(&second, &mut at_second);
    }
    let late = 48_000.min(at_first.len());
    let at_first = &at_first[late..];
    let at_second = &at_second[late..];
    let (wanted, other) = (magnitude(at_first, 880.0), magnitude(at_first, 440.0));
    assert!(wanted > 1000.0 && wanted > other * 4.0, "{wanted} {other}");
    let (wanted, other) = (magnitude(at_second, 440.0), magnitude(at_second, 880.0));
    assert!(wanted > 1000.0 && wanted > other * 4.0, "{wanted} {other}");
    assert!(lock(&server).media.len() > 50);

    // Both handshakes carried the client's identity.
    let handshakes = lock(&seen).clone();
    assert_eq!(handshakes.len(), 2);
    for headers in handshakes {
        assert_eq!(headers["origin"], "https://discord.com");
        assert!(headers["user-agent"].starts_with("Mozilla/5.0"));
        assert!(headers.contains_key("sec-ch-ua"));
        assert!(!headers.contains_key("authorization"));
        assert!(!headers.contains_key("cookie"));
    }

    first.send(CallCmd::Leave).await;
    assert!(eventually(|| lock(&server).users() == [PEER]).await);
    assert!(eventually(|| second.call().is_some_and(|c| c.muted)).await);
    assert_eq!(second.devices.mic(), None);
    first.calls.shutdown().await;
    second.calls.shutdown().await;
    assert_eq!(second.devices.output(), None);
    signal_task.abort();
    media_task.abort();
}
