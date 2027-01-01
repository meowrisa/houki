//! Moves bytes between injected sockets and a [`VoiceSession`] on a Tokio task.
//!
//! The signaling socket comes from a [`Connector`] so the app decides how it is
//! opened (identity headers, TLS) and tests stay on memory or loopback. Wrap a
//! `tokio-tungstenite` stream in [`WsSocket`].

use crate::audio::{AudioLink, MicOutput};
use crate::dave::Dave;
use crate::gateway::{
    Credentials, Output, SessionError, SocketError, Status, Talkers, VoiceSession,
};
use aaacord_types::diag;
use futures_util::{Sink, SinkExt, Stream, StreamExt};
use std::future::{Future, poll_fn};
use std::io;
use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
use std::pin::Pin;
use std::task::{Context, Poll, ready};
use std::time::Duration;
use tokio::io::{AsyncRead, AsyncWrite, ReadBuf};
use tokio::sync::{mpsc, watch};
use tokio::time::{Instant, sleep_until, timeout};
use tokio_tungstenite::WebSocketStream;
use tokio_tungstenite::tungstenite::{self, Message};
use url::Url;

/// Largest signaling message accepted.
pub const MAX_SIGNAL: usize = 4 * 1024 * 1024;
const OPEN_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignalMessage {
    Text(String),
    Binary(Vec<u8>),
}

/// An open voice WebSocket.
pub trait SignalSocket:
    Stream<Item = Result<SignalMessage, SocketError>>
    + Sink<SignalMessage, Error = SocketError>
    + Send
    + Unpin
{
}

impl<T> SignalSocket for T where
    T: Stream<Item = Result<SignalMessage, SocketError>>
        + Sink<SignalMessage, Error = SocketError>
        + Send
        + Unpin
{
}

pub type Opening = Pin<Box<dyn Future<Output = Result<Box<dyn SignalSocket>, SocketError>> + Send>>;

pub trait Connector: Send {
    fn open(&mut self, url: &Url) -> Opening;
}

/// A connected UDP socket, polled so media needs no per-packet allocation.
pub trait DatagramSocket: Send {
    fn connect(&mut self, address: SocketAddr) -> io::Result<()>;
    fn poll_send(&mut self, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>>;
    fn poll_recv(&mut self, cx: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>>;
}

/// The operating system's UDP, one socket per joined channel.
#[derive(Default)]
pub struct Udp(Option<tokio::net::UdpSocket>);

impl DatagramSocket for Udp {
    fn connect(&mut self, address: SocketAddr) -> io::Result<()> {
        let local: SocketAddr = if address.is_ipv4() {
            (Ipv4Addr::UNSPECIFIED, 0).into()
        } else {
            (Ipv6Addr::UNSPECIFIED, 0).into()
        };
        let socket = std::net::UdpSocket::bind(local)?;
        socket.connect(address)?;
        socket.set_nonblocking(true)?;
        self.0 = Some(tokio::net::UdpSocket::from_std(socket)?);
        Ok(())
    }

    fn poll_send(&mut self, cx: &mut Context<'_>, data: &[u8]) -> Poll<io::Result<usize>> {
        match &self.0 {
            Some(socket) => socket.poll_send(cx, data),
            None => Poll::Ready(Err(io::ErrorKind::NotConnected.into())),
        }
    }

    fn poll_recv(&mut self, cx: &mut Context<'_>, buffer: &mut [u8]) -> Poll<io::Result<usize>> {
        let Some(socket) = &self.0 else {
            // Not connected yet: the caller does not poll before discovery.
            return Poll::Pending;
        };
        let mut buffer = ReadBuf::new(buffer);
        ready!(socket.poll_recv(cx, &mut buffer))?;
        Poll::Ready(Ok(buffer.filled().len()))
    }
}

/// Adapts a `tokio-tungstenite` WebSocket.
pub struct WsSocket<S>(pub WebSocketStream<S>);

fn socket_error(error: &tungstenite::Error) -> SocketError {
    match error {
        tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed => {
            SocketError::Closed(0)
        }
        _ => SocketError::Io,
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Stream for WsSocket<S> {
    type Item = Result<SignalMessage, SocketError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        loop {
            let item = match ready!(self.0.poll_next_unpin(cx)) {
                None => return Poll::Ready(None),
                Some(Err(error)) => Err(socket_error(&error)),
                Some(Ok(Message::Text(text))) if text.len() <= MAX_SIGNAL => {
                    Ok(SignalMessage::Text(text.as_str().to_owned()))
                }
                Some(Ok(Message::Binary(data))) if data.len() <= MAX_SIGNAL => {
                    Ok(SignalMessage::Binary(data.to_vec()))
                }
                Some(Ok(Message::Close(frame))) => {
                    Err(SocketError::Closed(frame.map_or(0, |f| u16::from(f.code))))
                }
                Some(Ok(Message::Ping(_) | Message::Pong(_) | Message::Frame(_))) => continue,
                Some(Ok(_)) => Err(SocketError::Closed(1009)),
            };
            return Poll::Ready(Some(item));
        }
    }
}

impl<S: AsyncRead + AsyncWrite + Unpin> Sink<SignalMessage> for WsSocket<S> {
    type Error = SocketError;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        self.0.poll_ready_unpin(cx).map_err(|e| socket_error(&e))
    }

    fn start_send(mut self: Pin<&mut Self>, item: SignalMessage) -> Result<(), SocketError> {
        let message = match item {
            SignalMessage::Text(text) => Message::text(text),
            SignalMessage::Binary(data) => Message::binary(data),
        };
        self.0
            .start_send_unpin(message)
            .map_err(|e| socket_error(&e))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        self.0.poll_flush_unpin(cx).map_err(|e| socket_error(&e))
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        self.0.poll_close_unpin(cx).map_err(|e| socket_error(&e))
    }
}

/// Instructions from the call while it runs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Control {
    Restrictions {
        muted: bool,
        deafened: bool,
    },
    CanResume(bool),
    /// The main gateway ended the join.
    End(String),
}

pub(crate) enum Link {
    Opening(Opening),
    Up(Box<dyn SignalSocket>),
    Waiting(Instant),
}

enum Event {
    Opened(Result<Box<dyn SignalSocket>, SocketError>),
    Retry,
    Signal(Option<Result<SignalMessage, SocketError>>),
    Datagram(io::Result<usize>),
    Audio,
    Control(Option<Control>),
    Tick,
}

pub(crate) fn open(connector: &mut dyn Connector, url: &Url) -> Link {
    let opening = connector.open(url);
    Link::Opening(Box::pin(async move {
        timeout(OPEN_TIMEOUT, opening)
            .await
            .unwrap_or(Err(SocketError::Timeout))
    }))
}

pub(crate) async fn send_datagram<U: DatagramSocket>(udp: &mut U, data: &[u8]) {
    // A lost datagram is just a lost datagram.
    let _ = poll_fn(|cx| udp.poll_send(cx, data)).await;
}

/// Sends queued outputs. An error means the signaling socket is gone.
pub(crate) async fn flush<U: DatagramSocket>(
    out: &mut Vec<Output>,
    link: &mut Link,
    udp: &mut U,
    udp_up: &mut bool,
) -> Result<(), SessionError> {
    for output in out.drain(..) {
        let message = match output {
            Output::Text(text) => SignalMessage::Text(text),
            Output::Binary(data) => SignalMessage::Binary(data),
            Output::ConnectUdp(address) => {
                udp.connect(address).map_err(|error| {
                    diag::record(diag::Event::SocketFailed(diag::Fault::Io(error.kind())));
                    SessionError::Socket(SocketError::Io)
                })?;
                *udp_up = true;
                continue;
            }
            Output::Datagram(data) => {
                if *udp_up {
                    send_datagram(udp, &data).await;
                }
                continue;
            }
        };
        if let Link::Up(socket) = link {
            timeout(WRITE_TIMEOUT, socket.send(message))
                .await
                .map_err(|_| SessionError::Socket(SocketError::Timeout))??;
        }
    }
    Ok(())
}

/// Where a running connection reports to and takes instructions from.
pub struct Channels {
    pub control: mpsc::Receiver<Control>,
    pub status: watch::Sender<Status>,
    pub talkers: Talkers,
}

/// Runs one RTC connection until the control channel closes (`Ok`) or the call ends.
pub async fn run<C: Connector, U: DatagramSocket>(
    credentials: Credentials,
    dave: Dave,
    mut connector: C,
    mut udp: U,
    audio: AudioLink,
    mut channels: Channels,
) -> Result<(), SessionError> {
    let url = credentials.endpoint.clone();
    let now = || Instant::now().into_std();
    let mut session = VoiceSession::new(
        credentials,
        dave,
        audio.mixer().clone(),
        channels.talkers.clone(),
        now(),
    );
    let mut link = open(&mut connector, &url);
    let mut out = Vec::new();
    let mut packet = Vec::with_capacity(1600);
    let mut incoming = vec![0u8; crate::packets::MAX_DATAGRAM + 1];
    let mut udp_up = false;
    let mut udp_paused: Option<Instant> = None;
    loop {
        let mut failure = flush(&mut out, &mut link, &mut udp, &mut udp_up)
            .await
            .err();
        let status = session.status();
        channels.status.send_if_modified(|current| {
            let changed = *current != status;
            if changed {
                *current = status;
            }
            changed
        });
        if failure.is_none() {
            let tick = session.next_tick().map(Instant::from_std);
            let tick = match (tick, udp_paused) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let event = tokio::select! {
                signal = async {
                    match &mut link {
                        Link::Opening(opening) => Event::Opened(opening.as_mut().await),
                        Link::Up(socket) => Event::Signal(socket.next().await),
                        Link::Waiting(at) => {
                            sleep_until(*at).await;
                            Event::Retry
                        }
                    }
                } => signal,
                read = poll_fn(|cx| udp.poll_recv(cx, &mut incoming)),
                    if udp_up && udp_paused.is_none() => Event::Datagram(read),
                () = audio.changed() => Event::Audio,
                command = channels.control.recv() => Event::Control(command),
                () = async {
                    match tick {
                        Some(at) => sleep_until(at).await,
                        None => std::future::pending().await,
                    }
                } => Event::Tick,
            };
            let result = match event {
                Event::Opened(Ok(socket)) => {
                    link = Link::Up(socket);
                    session.socket_opened(now(), &mut out);
                    Ok(())
                }
                Event::Opened(Err(error)) => Err(error.into()),
                Event::Retry => {
                    link = open(&mut connector, &url);
                    Ok(())
                }
                Event::Signal(Some(Ok(SignalMessage::Text(text)))) => {
                    session.text(now(), &text, &mut out)
                }
                Event::Signal(Some(Ok(SignalMessage::Binary(data)))) => {
                    session.binary(&data, &mut out)
                }
                Event::Signal(Some(Err(error))) => Err(error.into()),
                Event::Signal(None) => Err(SocketError::Closed(0).into()),
                Event::Datagram(Ok(length)) => {
                    session.datagram(now(), &incoming[..length], &mut out)
                }
                Event::Datagram(Err(_)) => {
                    udp_paused = Some(Instant::now() + Duration::from_millis(50));
                    Ok(())
                }
                Event::Audio => {
                    if audio.device_failed() {
                        return Err(SessionError::Device);
                    }
                    let mut result = Ok(());
                    while let Some(item) = audio.next() {
                        match item {
                            MicOutput::Frame(frame) => {
                                let sent = session.speak(frame.as_slice(), &mut out, &mut packet);
                                // Speaking is announced before its first packet.
                                if !out.is_empty() {
                                    failure = flush(&mut out, &mut link, &mut udp, &mut udp_up)
                                        .await
                                        .err();
                                }
                                match sent {
                                    Ok(true) if udp_up => send_datagram(&mut udp, &packet).await,
                                    Ok(_) => {}
                                    Err(error) => result = Err(error),
                                }
                            }
                            MicOutput::Quiet => session.quiet(now()),
                        }
                    }
                    if !audio.can_speak() {
                        session.quiet(now());
                    }
                    result
                }
                Event::Control(None) => return Ok(()),
                Event::Control(Some(Control::Restrictions { muted, deafened })) => {
                    session.set_restrictions(muted, deafened);
                    Ok(())
                }
                Event::Control(Some(Control::CanResume(allowed))) => {
                    session.set_can_resume(allowed);
                    Ok(())
                }
                Event::Control(Some(Control::End(reason))) => {
                    return Err(SessionError::Ended(reason));
                }
                Event::Tick => {
                    if udp_paused.is_some_and(|at| Instant::now() >= at) {
                        udp_paused = None;
                    }
                    session.tick(now(), &mut out)
                }
            };
            if let Err(error) = result {
                failure = Some(error);
            }
        }
        if let Some(error) = failure {
            out.clear();
            let wait = session.socket_lost(now(), error)?;
            link = Link::Waiting(Instant::now() + wait);
        }
    }
}
