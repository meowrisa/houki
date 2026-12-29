//! Runs one voice or stream transport and reports every status it passes through.
//!
//! A transport publishes its status in a `watch` channel, which keeps only the latest
//! value. A participant leaving and the group re-forming can arrive in one read; seen only
//! at the end, "not ready" would be missed and the microphone would stay open. So the
//! socket hands over one signalling message per poll of the transport, and the status is
//! read before the next one.

use aaacord_types::media::VideoCodecs;
use aaacord_voice::audio::AudioLink;
use aaacord_voice::dave::Dave;
use aaacord_voice::gateway::{Credentials, SessionError, SocketError, Status};
use aaacord_voice::stream::{self, StreamChannels, StreamRole, StreamStatus};
use aaacord_voice::transport::{
    self, Channels, Connector, DatagramSocket, Opening, SignalMessage, SignalSocket,
};
use futures_util::{Sink, Stream};
use std::future::{Future, poll_fn};
use std::pin::{Pin, pin};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::task::{Context, Poll, ready};
use tokio::sync::watch;
use url::Url;

/// Set once a message was handed over in this poll.
type Held = Arc<AtomicBool>;

pub(super) async fn run<C: Connector, U: DatagramSocket>(
    credentials: Credentials,
    dave: Dave,
    connector: C,
    datagrams: U,
    audio: AudioLink,
    channels: Channels,
    report: impl FnMut(Status),
) -> Result<(), SessionError> {
    let held = Held::default();
    let connector = Stepped {
        inner: connector,
        held: held.clone(),
    };
    let changes = channels.status.subscribe();
    let transport = transport::run(credentials, dave, connector, datagrams, audio, channels);
    reporting(transport, held, changes, true, report).await
}

/// [`run`] for a Go Live connection.
#[allow(clippy::too_many_arguments)]
pub(super) async fn stream<C: Connector, U: DatagramSocket>(
    credentials: Credentials,
    dave: Dave,
    connector: C,
    datagrams: U,
    role: StreamRole,
    codecs: Arc<dyn VideoCodecs>,
    channels: StreamChannels,
    report: impl FnMut(StreamStatus),
) -> Result<(), SessionError> {
    let held = Held::default();
    let connector = Stepped {
        inner: connector,
        held: held.clone(),
    };
    let changes = channels.status.subscribe();
    let run = stream::run(
        credentials,
        dave,
        connector,
        datagrams,
        role,
        codecs,
        channels,
    );
    // Its last status only says that it is over.
    reporting(run, held, changes, false, report).await
}

async fn reporting<S: Clone, T>(
    transport: impl Future<Output = T>,
    held: Held,
    mut changes: watch::Receiver<S>,
    last: bool,
    mut report: impl FnMut(S),
) -> T {
    let mut transport = pin!(transport);
    poll_fn(move |cx| {
        held.store(false, Ordering::Relaxed);
        let done = transport.as_mut().poll(cx);
        // The sender lives in the transport: read it before the result is handled.
        if (last || done.is_pending()) && changes.has_changed().unwrap_or(true) {
            report(changes.borrow_and_update().clone());
        }
        done
    })
    .await
}

struct Stepped<C> {
    inner: C,
    held: Held,
}

impl<C: Connector> Connector for Stepped<C> {
    fn open(&mut self, url: &Url) -> Opening {
        let opening = self.inner.open(url);
        let held = self.held.clone();
        Box::pin(async move {
            let inner = opening.await?;
            Ok(Box::new(SteppedSocket { inner, held }) as Box<dyn SignalSocket>)
        })
    }
}

struct SteppedSocket {
    inner: Box<dyn SignalSocket>,
    held: Held,
}

impl Stream for SteppedSocket {
    type Item = Result<SignalMessage, SocketError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.held.load(Ordering::Relaxed) {
            // Ask to be polled again, after the status has been read.
            cx.waker().wake_by_ref();
            return Poll::Pending;
        }
        let item = ready!(Pin::new(&mut *self.inner).poll_next(cx));
        self.held.store(true, Ordering::Relaxed);
        Poll::Ready(item)
    }
}

impl Sink<SignalMessage> for SteppedSocket {
    type Error = SocketError;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Pin::new(&mut *self.inner).poll_ready(cx)
    }

    fn start_send(mut self: Pin<&mut Self>, item: SignalMessage) -> Result<(), SocketError> {
        Pin::new(&mut *self.inner).start_send(item)
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Pin::new(&mut *self.inner).poll_flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        Pin::new(&mut *self.inner).poll_close(cx)
    }
}
