//! `reqwest` and `tokio-tungstenite` over the platform TLS stack (schannel on Windows).

use super::{
    Body, BoxFuture, Frame, Headers, HttpRequest, HttpResponse, HttpTransport, Method, Socket,
    SocketReceiver, SocketSender, SocketTransport, TransportError,
};
use aaacord_types::diag::{self, Event, Fault};
use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use std::time::Duration;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::{HeaderName, HeaderValue};
use tokio_tungstenite::tungstenite::protocol::WebSocketConfig;
use tokio_tungstenite::tungstenite::{Error as WsError, Message};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream};

/// Unit tests may only ever reach a loopback server.
fn guard(url: &str) {
    #[cfg(test)]
    {
        let loopback = url::Url::parse(url)
            .ok()
            .is_some_and(|u| u.host_str() == Some("127.0.0.1"));
        assert!(loopback, "unit tests may only connect to 127.0.0.1");
    }
    #[cfg(not(test))]
    let _ = url;
}

/// HTTP/2 where offered, no redirects, no cookie store, no retries.
pub struct RealHttp {
    client: reqwest::Client,
}

impl RealHttp {
    pub fn new() -> Result<Self, TransportError> {
        let builder = reqwest::Client::builder()
            .tls_backend_native()
            .redirect(reqwest::redirect::Policy::none())
            .retry(reqwest::retry::never())
            .referer(false)
            .connect_timeout(Duration::from_secs(10))
            .pool_max_idle_per_host(8);
        #[cfg(test)]
        let builder = builder.no_proxy();
        Ok(Self {
            client: builder.build().map_err(|_| TransportError::Connect)?,
        })
    }

    async fn run(
        &self,
        request: HttpRequest,
        max_response: usize,
    ) -> Result<HttpResponse, TransportError> {
        guard(&request.url);
        let method = match request.method {
            Method::Get => reqwest::Method::GET,
            Method::Post => reqwest::Method::POST,
            Method::Put => reqwest::Method::PUT,
            Method::Patch => reqwest::Method::PATCH,
            Method::Delete => reqwest::Method::DELETE,
        };
        let mut builder = self.client.request(method, &request.url);
        for (name, value) in request.headers.iter() {
            let mut header = reqwest::header::HeaderValue::from_bytes(value.as_bytes())
                .map_err(|_| TransportError::Io)?;
            header.set_sensitive(name.eq_ignore_ascii_case("authorization"));
            builder = builder.header(name, header);
        }
        builder = match request.body {
            // Discord expects a length on bodiless writes, as .NET sends it.
            Body::Empty if matches!(request.method, Method::Post | Method::Put | Method::Patch) => {
                builder
                    .header(reqwest::header::CONTENT_LENGTH, 0)
                    .body(Vec::new())
            }
            Body::Empty => builder,
            Body::Json(bytes) => builder
                .header(
                    reqwest::header::CONTENT_TYPE,
                    "application/json; charset=utf-8",
                )
                .body(bytes.to_vec()),
            Body::Multipart(parts) => {
                let mut form = reqwest::multipart::Form::new().percent_encode_noop();
                for part in parts {
                    let mut piece = reqwest::multipart::Part::bytes(part.data)
                        .mime_str(part.content_type)
                        .map_err(|_| TransportError::Io)?;
                    if let Some(name) = part.file_name {
                        piece = piece.file_name(name);
                    }
                    form = form.part(part.name, piece);
                }
                builder.multipart(form)
            }
        };
        let mut response = builder.send().await.map_err(classify)?;
        let status = response.status().as_u16();
        let mut headers = Headers::new();
        for (name, value) in response.headers() {
            if let Ok(value) = value.to_str() {
                headers.add(name.as_str(), value);
            }
        }
        if response
            .content_length()
            .is_some_and(|length| length > max_response as u64)
        {
            return Err(TransportError::TooLarge);
        }
        let mut body = Vec::new();
        while let Some(chunk) = response.chunk().await.map_err(classify)? {
            if body.len() + chunk.len() > max_response {
                return Err(TransportError::TooLarge);
            }
            body.extend_from_slice(&chunk);
        }
        Ok(HttpResponse {
            status,
            headers,
            body,
        })
    }
}

fn classify(error: reqwest::Error) -> TransportError {
    if error.is_timeout() {
        TransportError::Timeout
    } else if error.is_connect() {
        TransportError::Connect
    } else {
        TransportError::Io
    }
}

impl HttpTransport for RealHttp {
    fn send(
        &self,
        request: HttpRequest,
        max_response: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        Box::pin(self.run(request, max_response))
    }
}

type Stream = WebSocketStream<MaybeTlsStream<tokio::net::TcpStream>>;

/// Direct WebSocket connections. Unlike the HTTP client it does not use a system proxy.
pub struct RealSockets;

struct Sender(SplitSink<Stream, Message>);
struct Receiver(SplitStream<Stream>);

/// Records what kind of failure this was, which [`TransportError`] no longer says.
/// Never its text, which can name addresses.
fn record(error: &WsError) {
    let fault = match error {
        WsError::Io(error) if error.kind() == std::io::ErrorKind::TimedOut => Fault::Timeout,
        WsError::Io(error) => Fault::Io(error.kind()),
        WsError::Tls(_) => Fault::Tls,
        WsError::Protocol(_) => Fault::Protocol,
        WsError::Capacity(_) => Fault::TooLarge,
        _ => Fault::Other,
    };
    diag::record(Event::SocketFailed(fault));
}

fn ws_error(error: WsError) -> TransportError {
    record(&error);
    match error {
        WsError::Capacity(_) => TransportError::TooLarge,
        _ => TransportError::Io,
    }
}

impl SocketSender for Sender {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>> {
        Box::pin(async move {
            let message = match frame {
                Frame::Text(text) => Message::text(text),
                Frame::Binary(bytes) => Message::binary(bytes),
                Frame::Close(_) => Message::Close(None),
            };
            self.0.send(message).await.map_err(ws_error)
        })
    }
}

impl SocketReceiver for Receiver {
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>> {
        Box::pin(async move {
            loop {
                return match self.0.next().await {
                    Some(Ok(Message::Text(text))) => Ok(Frame::Text(text.as_str().to_owned())),
                    Some(Ok(Message::Binary(bytes))) => Ok(Frame::Binary(bytes.into())),
                    Some(Ok(Message::Close(close))) => {
                        Ok(Frame::Close(close.map_or(0, |c| c.code.into())))
                    }
                    Some(Ok(_)) => continue,
                    Some(Err(error)) => Err(ws_error(error)),
                    None => {
                        diag::record(Event::SocketFailed(Fault::Network));
                        Err(TransportError::Io)
                    }
                };
            }
        })
    }
}

impl SocketTransport for RealSockets {
    fn connect<'a>(
        &'a self,
        url: &'a str,
        headers: Headers,
        max_message: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        Box::pin(async move {
            guard(url);
            let mut request = url
                .into_client_request()
                .map_err(|_| TransportError::Connect)?;
            for (name, value) in headers.iter() {
                let name =
                    HeaderName::from_bytes(name.as_bytes()).map_err(|_| TransportError::Connect)?;
                let value = HeaderValue::from_str(value).map_err(|_| TransportError::Connect)?;
                request.headers_mut().insert(name, value);
            }
            let config = WebSocketConfig::default()
                .max_message_size(Some(max_message))
                .max_frame_size(Some(max_message));
            let (stream, _) =
                tokio_tungstenite::connect_async_with_config(request, Some(config), true)
                    .await
                    .map_err(|error| {
                        record(&error);
                        TransportError::Connect
                    })?;
            let (sink, source) = stream.split();
            Ok(Socket {
                sender: Box::new(Sender(sink)),
                receiver: Box::new(Receiver(source)),
            })
        })
    }
}
