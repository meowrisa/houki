//! The production voice WebSocket: `net`'s socket transport (the same TLS stack as the
//! main gateway), the browser socket headers expected for voice, a
//! validated endpoint and the runtime transport guard.

use crate::transport::TransportGuard;
use aaacord_net::identity::Identity;
use aaacord_net::transport::{
    BoxFuture, Frame, Socket, SocketReceiver, SocketSender, TransportError,
};
use aaacord_voice::gateway::{SocketError, voice_endpoint};
use aaacord_voice::transport::{Connector, MAX_SIGNAL, Opening, SignalMessage, SignalSocket};
use futures_util::{Sink, Stream};
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll, ready};
use url::Url;

pub struct GuardedConnector {
    guard: Arc<TransportGuard>,
    identity: Arc<Identity>,
}

impl GuardedConnector {
    pub fn new(guard: Arc<TransportGuard>, identity: Arc<Identity>) -> Self {
        Self { guard, identity }
    }
}

fn socket_error(error: TransportError) -> SocketError {
    match error {
        TransportError::Timeout => SocketError::Timeout,
        TransportError::TooLarge => SocketError::Closed(1009),
        TransportError::Connect | TransportError::Io => SocketError::Io,
    }
}

impl Connector for GuardedConnector {
    fn open(&mut self, url: &Url) -> Opening {
        // Only what `voice_endpoint` produces is accepted: TLS to a Discord media host.
        let trusted = voice_endpoint(url.as_str()).is_ok_and(|checked| checked == *url);
        // Offline mode refuses here, before any real transport exists.
        let transports = trusted.then(|| self.guard.resolve());
        let headers = self.identity.socket_headers();
        let url = url.to_string();
        Box::pin(async move {
            let Some(Ok(transports)) = transports else {
                return Err(SocketError::Io);
            };
            let socket = transports
                .sockets
                .connect(&url, headers, MAX_SIGNAL)
                .await
                .map_err(socket_error)?;
            Ok(Box::new(VoiceSocket::new(socket)) as Box<dyn SignalSocket>)
        })
    }
}

type Receiving = BoxFuture<'static, (Box<dyn SocketReceiver>, Result<Frame, TransportError>)>;
type Sending = BoxFuture<'static, (Box<dyn SocketSender>, Result<(), TransportError>)>;

/// Adapts `net`'s socket halves to the stream and sink the voice transport reads. Each
/// half moves into the future using it, so a pending receive is never dropped.
struct VoiceSocket {
    receiver: Option<Box<dyn SocketReceiver>>,
    receiving: Option<Receiving>,
    sender: Option<Box<dyn SocketSender>>,
    sending: Option<Sending>,
    closing: bool,
}

impl VoiceSocket {
    fn new(socket: Socket) -> Self {
        Self {
            receiver: Some(socket.receiver),
            receiving: None,
            sender: Some(socket.sender),
            sending: None,
            closing: false,
        }
    }

    fn send(&mut self, frame: Frame) -> Result<(), SocketError> {
        let mut sender = self.sender.take().ok_or(SocketError::Io)?;
        self.sending = Some(Box::pin(async move {
            let result = sender.send(frame).await;
            (sender, result)
        }));
        Ok(())
    }

    fn flush(&mut self, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        let Some(sending) = &mut self.sending else {
            return Poll::Ready(Ok(()));
        };
        let (sender, result) = ready!(sending.as_mut().poll(cx));
        self.sending = None;
        self.sender = Some(sender);
        Poll::Ready(result.map_err(socket_error))
    }
}

impl Stream for VoiceSocket {
    type Item = Result<SignalMessage, SocketError>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        if self.receiving.is_none() {
            let Some(mut receiver) = self.receiver.take() else {
                return Poll::Ready(None);
            };
            self.receiving = Some(Box::pin(async move {
                let frame = receiver.receive().await;
                (receiver, frame)
            }));
        }
        let Some(receiving) = &mut self.receiving else {
            return Poll::Ready(None);
        };
        let (receiver, frame) = ready!(receiving.as_mut().poll(cx));
        self.receiving = None;
        let item = match frame {
            Ok(Frame::Text(text)) if text.len() <= MAX_SIGNAL => Ok(SignalMessage::Text(text)),
            Ok(Frame::Binary(data)) if data.len() <= MAX_SIGNAL => Ok(SignalMessage::Binary(data)),
            Ok(Frame::Close(code)) => Err(SocketError::Closed(code)),
            Ok(_) => Err(SocketError::Closed(1009)),
            Err(error) => Err(socket_error(error)),
        };
        // Nothing more is read after a failure.
        if item.is_ok() {
            self.receiver = Some(receiver);
        }
        Poll::Ready(Some(item))
    }
}

impl Sink<SignalMessage> for VoiceSocket {
    type Error = SocketError;

    fn poll_ready(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        self.flush(cx)
    }

    fn start_send(mut self: Pin<&mut Self>, item: SignalMessage) -> Result<(), SocketError> {
        self.send(match item {
            SignalMessage::Text(text) => Frame::Text(text),
            SignalMessage::Binary(data) => Frame::Binary(data),
        })
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        self.flush(cx)
    }

    fn poll_close(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Result<(), SocketError>> {
        ready!(self.flush(cx))?;
        if !self.closing {
            self.closing = true;
            self.send(Frame::Close(1000))?;
        }
        self.flush(cx)
    }
}
