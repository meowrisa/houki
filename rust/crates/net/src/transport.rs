//! The only way bytes leave this crate. HTTP and WebSocket traffic goes through the
//! [`HttpTransport`] and [`SocketTransport`] traits, so tests run against in-memory fakes.
//!
//! [`Transports::real`] builds the production pair. In this crate's unit tests it panics, and
//! the real implementations refuse any host but `127.0.0.1`.

mod real;

pub use real::{RealHttp, RealSockets};

use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use zeroize::Zeroizing;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    Get,
    Post,
    Put,
    Patch,
    Delete,
}

impl Method {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Get => "GET",
            Self::Post => "POST",
            Self::Put => "PUT",
            Self::Patch => "PATCH",
            Self::Delete => "DELETE",
        }
    }
}

/// Ordered header list with case-insensitive lookup.
#[derive(Clone, Default, PartialEq, Eq)]
pub struct Headers(Vec<(String, String)>);

impl Headers {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn add(&mut self, name: &str, value: impl Into<String>) {
        self.0.push((name.to_owned(), value.into()));
    }

    pub fn get(&self, name: &str) -> Option<&str> {
        self.0
            .iter()
            .find(|(n, _)| n.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    pub fn contains(&self, name: &str) -> bool {
        self.get(name).is_some()
    }

    pub fn iter(&self) -> impl Iterator<Item = (&str, &str)> {
        self.0.iter().map(|(n, v)| (n.as_str(), v.as_str()))
    }

    pub fn len(&self) -> usize {
        self.0.len()
    }

    pub fn is_empty(&self) -> bool {
        self.0.is_empty()
    }
}

/// Names only: values include the token and fingerprint.
impl fmt::Debug for Headers {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_list()
            .entries(self.0.iter().map(|(n, _)| n))
            .finish()
    }
}

#[derive(Clone)]
pub struct Part {
    pub name: String,
    pub file_name: Option<String>,
    pub content_type: &'static str,
    pub data: Vec<u8>,
}

#[derive(Clone, Default)]
pub enum Body {
    #[default]
    Empty,
    /// UTF-8 JSON, wiped on drop because sign-in bodies carry credentials.
    Json(Zeroizing<Vec<u8>>),
    Multipart(Vec<Part>),
}

impl Body {
    pub fn json(value: &impl serde::Serialize) -> Self {
        // Serializing to a Vec only fails for maps with non-string keys, which we never build.
        Self::Json(Zeroizing::new(
            serde_json::to_vec(value).unwrap_or_default(),
        ))
    }
}

pub struct HttpRequest {
    pub method: Method,
    pub url: String,
    pub headers: Headers,
    pub body: Body,
}

/// Method and header names only.
impl fmt::Debug for HttpRequest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpRequest")
            .field("method", &self.method)
            .field("headers", &self.headers)
            .finish_non_exhaustive()
    }
}

#[derive(Default)]
pub struct HttpResponse {
    pub status: u16,
    pub headers: Headers,
    pub body: Vec<u8>,
}

impl HttpResponse {
    pub fn is_success(&self) -> bool {
        (200..300).contains(&self.status)
    }

    pub fn json(&self) -> Option<serde_json::Value> {
        serde_json::from_slice(&self.body).ok()
    }
}

impl fmt::Debug for HttpResponse {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("HttpResponse")
            .field("status", &self.status)
            .field("bytes", &self.body.len())
            .finish_non_exhaustive()
    }
}

/// Coarse on purpose: underlying error text can contain URLs with search terms or tickets.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransportError {
    #[error("Connection timed out.")]
    Timeout,
    #[error("Couldn’t connect.")]
    Connect,
    #[error("Response too large.")]
    TooLarge,
    #[error("Connection stopped.")]
    Io,
}

pub trait HttpTransport: Send + Sync + 'static {
    /// Sends one request and reads the whole response, failing with
    /// [`TransportError::TooLarge`] past `max_response` bytes. Implementations must not
    /// follow redirects, keep cookies or retry.
    fn send(
        &self,
        request: HttpRequest,
        max_response: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>>;
}

/// One WebSocket data or close frame. Ping and pong are handled by the transport.
#[derive(Clone, PartialEq, Eq)]
pub enum Frame {
    Text(String),
    Binary(Vec<u8>),
    /// Close code, or 0 when the peer gave none.
    Close(u16),
}

impl fmt::Debug for Frame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Text(t) => write!(f, "Text({} bytes)", t.len()),
            Self::Binary(b) => write!(f, "Binary({} bytes)", b.len()),
            Self::Close(code) => write!(f, "Close({code})"),
        }
    }
}

pub trait SocketSender: Send {
    fn send(&mut self, frame: Frame) -> BoxFuture<'_, Result<(), TransportError>>;
}

pub trait SocketReceiver: Send {
    /// Must be cancel safe: dropping the future before it resolves loses no frame.
    fn receive(&mut self) -> BoxFuture<'_, Result<Frame, TransportError>>;
}

/// A connected socket: exactly one reader, and a writer that callers serialize.
pub struct Socket {
    pub sender: Box<dyn SocketSender>,
    pub receiver: Box<dyn SocketReceiver>,
}

pub trait SocketTransport: Send + Sync + 'static {
    fn connect<'a>(
        &'a self,
        url: &'a str,
        headers: Headers,
        max_message: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>>;
}

#[derive(Clone)]
pub struct Transports {
    pub http: Arc<dyn HttpTransport>,
    pub sockets: Arc<dyn SocketTransport>,
}

impl Transports {
    pub fn new(http: impl HttpTransport, sockets: impl SocketTransport) -> Self {
        Self {
            http: Arc::new(http),
            sockets: Arc::new(sockets),
        }
    }

    /// The production transports. Building them sends nothing.
    ///
    /// # Panics
    /// Always, in this crate's unit tests.
    pub fn real() -> Result<Self, TransportError> {
        #[cfg(test)]
        panic!("unit tests must inject a transport");
        #[cfg(not(test))]
        Ok(Self::new(RealHttp::new()?, RealSockets))
    }
}

#[cfg(test)]
mod tests;
