//! In-memory transports. Nothing here opens a socket.

use crate::identity::Identity;
use crate::rest::Session;
use crate::secret::Secret;
use crate::transport::{
    Body, BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Method, Part,
    Socket, SocketReceiver, SocketSender, SocketTransport, TransportError, Transports,
};
use serde_json::Value;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;
use tokio::sync::mpsc;

pub struct Sent {
    pub method: Method,
    pub url: String,
    pub headers: Headers,
    pub body: Vec<u8>,
    pub parts: Vec<Part>,
}

impl Sent {
    pub fn json(&self) -> Value {
        match self.parts.first() {
            Some(part) => serde_json::from_slice(&part.data).unwrap(),
            None => serde_json::from_slice(&self.body).unwrap(),
        }
    }

    /// Path and query after the host.
    pub fn path(&self) -> &str {
        let rest = self
            .url
            .split_once("://")
            .map_or(self.url.as_str(), |(_, r)| r);
        &rest[rest.find('/').unwrap_or(rest.len())..]
    }

    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers.get(name)
    }
}

pub enum Reply {
    Response(HttpResponse),
    Error(TransportError),
    /// Never answers.
    Hang,
    After(Duration, Box<Reply>),
}

pub fn status(status: u16, body: &str) -> Reply {
    Reply::Response(HttpResponse {
        status,
        headers: Headers::new(),
        body: body.as_bytes().to_vec(),
    })
}

pub fn ok(body: &str) -> Reply {
    status(200, body)
}

impl Reply {
    pub fn with(mut self, name: &str, value: &str) -> Self {
        if let Reply::Response(r) = &mut self {
            r.headers.add(name, value);
        }
        self
    }
}

type Handler = Box<dyn Fn(&Sent, usize) -> Reply + Send + Sync>;

#[derive(Clone)]
pub struct FakeHttp(Arc<(Handler, Mutex<Vec<Arc<Sent>>>)>);

impl FakeHttp {
    /// `handler` gets the request and its zero-based index.
    pub fn new(handler: impl Fn(&Sent, usize) -> Reply + Send + Sync + 'static) -> Self {
        Self(Arc::new((Box::new(handler), Mutex::default())))
    }

    pub fn always(body: &'static str) -> Self {
        Self::new(move |_, _| ok(body))
    }

    pub fn calls(&self) -> usize {
        self.0.1.lock().unwrap().len()
    }

    pub fn sent(&self) -> Vec<Arc<Sent>> {
        self.0.1.lock().unwrap().clone()
    }

    pub fn last(&self) -> Arc<Sent> {
        self.sent().last().cloned().expect("no request was sent")
    }
}

impl HttpTransport for FakeHttp {
    fn send(
        &self,
        request: HttpRequest,
        _max: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let HttpRequest {
            method,
            url,
            headers,
            body,
        } = request;
        let (body, parts) = match body {
            Body::Empty => (Vec::new(), Vec::new()),
            Body::Json(bytes) => (bytes.to_vec(), Vec::new()),
            Body::Multipart(parts) => (Vec::new(), parts),
        };
        let sent = Arc::new(Sent {
            method,
            url,
            headers,
            body,
            parts,
        });
        let index = {
            let mut log = self.0.1.lock().unwrap();
            log.push(sent.clone());
            log.len() - 1
        };
        let mut reply = (self.0.0)(&sent, index);
        Box::pin(async move {
            loop {
                match reply {
                    Reply::Response(response) => return Ok(response),
                    Reply::Error(error) => return Err(error),
                    Reply::Hang => std::future::pending::<()>().await,
                    Reply::After(wait, next) => {
                        tokio::time::sleep(wait).await;
                        reply = *next;
                        continue;
                    }
                }
                unreachable!()
            }
        })
    }
}

/// The server end of an in-memory socket.
pub struct Peer {
    feed: mpsc::UnboundedSender<Frame>,
    sent: mpsc::UnboundedReceiver<Frame>,
}

impl Peer {
    pub fn feed(&self, value: Value) {
        let _ = self.feed.send(Frame::Text(value.to_string()));
    }

    pub fn raw(&self, frame: Frame) {
        let _ = self.feed.send(frame);
    }

    pub fn close(&self, code: u16) {
        self.raw(Frame::Close(code));
    }

    pub async fn next(&mut self) -> Value {
        let frame = tokio::time::timeout(Duration::from_secs(600), self.sent.recv())
            .await
            .expect("nothing was written");
        match frame.expect("the client dropped the socket") {
            Frame::Text(text) => serde_json::from_str(&text).unwrap(),
            other => panic!("expected text, got {other:?}"),
        }
    }

    /// The `d` of the next frame, which must have this opcode.
    pub async fn expect(&mut self, op: i64) -> Value {
        let packet = self.next().await;
        assert_eq!(packet["op"], op, "gateway opcode");
        packet["d"].clone()
    }

    pub fn try_next(&mut self) -> Option<Frame> {
        self.sent.try_recv().ok()
    }
}

struct FakeSender(mpsc::UnboundedSender<Frame>);
struct FakeReceiver(mpsc::UnboundedReceiver<Frame>);

impl SocketSender for FakeSender {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        let result = self.0.send(frame).map_err(|_| TransportError::Io);
        Box::pin(async move { result })
    }
}

impl SocketReceiver for FakeReceiver {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        Box::pin(async move { self.0.recv().await.ok_or(TransportError::Io) })
    }
}

pub fn wire() -> (Socket, Peer) {
    let (feed, inbound) = mpsc::unbounded_channel();
    let (outbound, sent) = mpsc::unbounded_channel();
    (
        Socket {
            sender: Box::new(FakeSender(outbound)),
            receiver: Box::new(FakeReceiver(inbound)),
        },
        Peer { feed, sent },
    )
}

#[derive(Default)]
struct SocketsState {
    ready: VecDeque<Socket>,
    connects: Vec<(String, Headers)>,
}

/// Hands out prepared sockets in order and records each attempt.
#[derive(Clone, Default)]
pub struct FakeSockets(Arc<Mutex<SocketsState>>);

impl FakeSockets {
    pub fn push(&self) -> Peer {
        let (socket, peer) = wire();
        self.0.lock().unwrap().ready.push_back(socket);
        peer
    }

    pub fn connects(&self) -> Vec<(String, Headers)> {
        self.0.lock().unwrap().connects.clone()
    }
}

impl SocketTransport for FakeSockets {
    fn connect<'a>(
        &'a self,
        url: &'a str,
        headers: Headers,
        _max: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        let mut state = self.0.lock().unwrap();
        state.connects.push((url.to_owned(), headers));
        let socket = state.ready.pop_front().ok_or(TransportError::Connect);
        Box::pin(async move { socket })
    }
}

pub fn identity() -> Arc<Identity> {
    Arc::new(Identity::with_system("en-US".into(), "Etc/UTC".into()))
}

pub fn transports(http: &FakeHttp, sockets: &FakeSockets) -> Transports {
    Transports::new(http.clone(), sockets.clone())
}

/// A signed-in session on fakes, with the gateway's background refresh off.
pub fn session_with(http: &FakeHttp, sockets: &FakeSockets) -> Arc<Session> {
    let session = Session::new(
        Secret::new("test-session"),
        transports(http, sockets),
        identity(),
    )
    .unwrap();
    session.set_refresh_build_number(false);
    Arc::new(session)
}

pub fn session(http: &FakeHttp) -> Arc<Session> {
    session_with(http, &FakeSockets::default())
}
