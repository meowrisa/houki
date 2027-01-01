//! The real transports against servers on 127.0.0.1.

use super::real::{RealHttp, RealSockets};
use super::*;
use crate::test_support::identity;
use futures_util::{SinkExt, StreamExt};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpListener;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};
use tokio_tungstenite::tungstenite::protocol::CloseFrame;

/// Serves one canned response and returns the request as text.
async fn serve_once(response: &'static [u8]) -> (String, tokio::task::JoinHandle<String>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/api/v9/x", listener.local_addr().unwrap());
    let task = tokio::spawn(async move {
        let (mut stream, _) = listener.accept().await.unwrap();
        let mut seen = Vec::new();
        let mut chunk = [0; 4096];
        loop {
            let read = stream.read(&mut chunk).await.unwrap();
            seen.extend_from_slice(&chunk[..read]);
            let text = String::from_utf8_lossy(&seen);
            let Some(end) = text.find("\r\n\r\n") else {
                continue;
            };
            let length = text[..end]
                .lines()
                .find_map(|l| {
                    l.to_ascii_lowercase()
                        .strip_prefix("content-length:")
                        .map(|v| v.trim().parse::<usize>().unwrap())
                })
                .unwrap_or(0);
            if read == 0 || seen.len() >= end + 4 + length {
                break;
            }
        }
        let _ = stream.write_all(response).await;
        let _ = stream.shutdown().await;
        String::from_utf8_lossy(&seen).into_owned()
    });
    (url, task)
}

fn request(method: Method, url: String, body: Body) -> HttpRequest {
    let mut headers = identity().rest_headers(method != Method::Get);
    headers.add("Authorization", "loopback-fixture");
    HttpRequest {
        method,
        url,
        headers,
        body,
    }
}

#[tokio::test]
async fn request_reaches_the_wire_unchanged() {
    let (url, server) = serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nSet-Cookie: a=b\r\nX-RateLimit-Remaining: 3\r\nConnection: close\r\n\r\n{}").await;
    let http = RealHttp::new().unwrap();
    let body = Body::json(&serde_json::json!({"a": 1}));
    let response = http
        .send(request(Method::Post, url, body), 1024)
        .await
        .unwrap();
    assert_eq!(
        (response.status, response.body.as_slice()),
        (200, &b"{}"[..])
    );
    assert_eq!(response.headers.get("x-ratelimit-remaining"), Some("3"));
    let seen = server.await.unwrap();
    assert!(seen.starts_with("POST /api/v9/x HTTP/1.1\r\n"));
    let lower = seen.to_ascii_lowercase();
    for (name, value) in identity().rest_headers(true).iter() {
        // The property header carries random per-run ids.
        if name != "X-Super-Properties" {
            assert!(
                lower.contains(&format!("\r\n{}: {}\r\n", name, value).to_ascii_lowercase()),
                "{name}"
            );
        }
    }
    assert!(lower.contains("\r\nauthorization: loopback-fixture\r\n"));
    assert!(lower.contains("\r\ncontent-type: application/json; charset=utf-8\r\n"));
    assert!(!lower.contains("\r\ncookie:"));
    assert!(seen.ends_with(r#"{"a":1}"#));
}

#[tokio::test]
async fn bodiless_writes_state_a_zero_length() {
    for method in [Method::Post, Method::Put] {
        let (url, server) =
            serve_once(b"HTTP/1.1 204 No Content\r\nConnection: close\r\n\r\n").await;
        RealHttp::new()
            .unwrap()
            .send(request(method, url, Body::Empty), 1024)
            .await
            .unwrap();
        assert!(
            server
                .await
                .unwrap()
                .to_ascii_lowercase()
                .contains("\r\ncontent-length: 0\r\n")
        );
    }
}

#[tokio::test]
async fn redirects_are_returned_not_followed() {
    let (url, server) = serve_once(b"HTTP/1.1 302 Found\r\nLocation: http://example.invalid/\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").await;
    let response = RealHttp::new()
        .unwrap()
        .send(request(Method::Get, url, Body::Empty), 1024)
        .await
        .unwrap();
    assert_eq!(response.status, 302);
    server.await.unwrap();
}

#[tokio::test]
async fn responses_are_capped() {
    let replies: [&'static [u8]; 2] = [
        b"HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\n123456789",
        b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n5\r\n12345\r\n5\r\n67890\r\n0\r\n\r\n",
    ];
    for reply in replies {
        let (url, server) = serve_once(reply).await;
        let result = RealHttp::new()
            .unwrap()
            .send(request(Method::Get, url, Body::Empty), 8)
            .await;
        assert_eq!(result.map(|r| r.status), Err(TransportError::TooLarge));
        server.await.unwrap();
    }
}

#[tokio::test]
async fn multipart_on_the_wire() {
    let (url, server) =
        serve_once(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{}").await;
    let parts = vec![
        Part {
            name: "payload_json".into(),
            file_name: None,
            content_type: "application/json; charset=utf-8",
            data: br#"{"content":"x"}"#.to_vec(),
        },
        Part {
            name: "files[0]".into(),
            file_name: Some("héllo.txt".into()),
            content_type: "application/octet-stream",
            data: b"file-bytes".to_vec(),
        },
    ];
    RealHttp::new()
        .unwrap()
        .send(request(Method::Post, url, Body::Multipart(parts)), 1024)
        .await
        .unwrap();
    let seen = server.await.unwrap();
    assert!(
        seen.to_ascii_lowercase()
            .contains("content-type: multipart/form-data; boundary=")
    );
    assert!(seen.contains(r#"name="payload_json""#));
    assert!(seen.contains(r#"name="files[0]"; filename="héllo.txt""#));
    assert!(seen.contains("file-bytes"));
}

#[tokio::test]
#[allow(clippy::result_large_err)]
async fn websocket_handshake_frames_and_cap() {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/?v=9&encoding=json", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut seen = None;
        let mut socket =
            tokio_tungstenite::accept_hdr_async(stream, |request: &Request, response: Response| {
                seen = Some((request.uri().to_string(), request.headers().clone()));
                Ok(response)
            })
            .await
            .unwrap();
        let echoed = socket.next().await.unwrap().unwrap();
        socket.send(echoed).await.unwrap();
        socket
            .send(Message::Close(Some(CloseFrame {
                code: 4004.into(),
                reason: "".into(),
            })))
            .await
            .unwrap();
        while socket.next().await.is_some() {}
        seen.unwrap()
    });
    let headers = identity().socket_headers();
    let mut socket = RealSockets
        .connect(&url, headers.clone(), 1024)
        .await
        .unwrap();
    socket
        .sender
        .send(Frame::Text("ping".into()))
        .await
        .unwrap();
    assert_eq!(
        socket.receiver.receive().await,
        Ok(Frame::Text("ping".into()))
    );
    assert_eq!(socket.receiver.receive().await, Ok(Frame::Close(4004)));
    drop(socket);
    let (uri, seen) = server.await.unwrap();
    assert_eq!(uri, "/?v=9&encoding=json");
    for (name, value) in headers.iter() {
        assert_eq!(
            seen.get(name).unwrap().as_bytes(),
            value.as_bytes(),
            "{name}"
        );
    }
    assert!(seen.get("authorization").is_none() && seen.get("cookie").is_none());

    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let mut socket = tokio_tungstenite::accept_async(stream).await.unwrap();
        let _ = socket.send(Message::text("x".repeat(2000))).await;
        while socket.next().await.is_some() {}
    });
    let mut socket = RealSockets
        .connect(&url, Headers::new(), 1024)
        .await
        .unwrap();
    assert_eq!(
        socket.receiver.receive().await,
        Err(TransportError::TooLarge)
    );
    drop(socket);
    server.await.unwrap();
}

#[tokio::test]
#[should_panic(expected = "127.0.0.1")]
async fn http_refuses_other_hosts_in_tests() {
    let other = request(Method::Get, "https://example.invalid/".into(), Body::Empty);
    let _ = RealHttp::new().unwrap().send(other, 1).await;
}

#[tokio::test]
#[should_panic(expected = "127.0.0.1")]
async fn websockets_refuse_other_hosts_in_tests() {
    let _ = RealSockets
        .connect("wss://example.invalid/", Headers::new(), 1)
        .await;
}

#[test]
#[should_panic(expected = "inject a transport")]
fn the_default_real_transport_panics_in_tests() {
    let _ = Transports::real();
}

/// The connection log keeps the kind of socket error that the app's errors drop.
#[tokio::test]
async fn a_failed_socket_records_its_io_error_kind() {
    use aaacord_types::diag::{self, Event, Fault};
    use std::sync::Mutex;

    static SEEN: Mutex<Vec<Event>> = Mutex::new(Vec::new());
    diag::install(|event| SEEN.lock().unwrap().push(event));
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("ws://{}/", listener.local_addr().unwrap());
    drop(listener);
    let refused = RealSockets.connect(&url, Headers::new(), 1024).await;
    assert!(matches!(refused, Err(TransportError::Connect)));
    let expected = Event::SocketFailed(Fault::Io(std::io::ErrorKind::ConnectionRefused));
    assert!(SEEN.lock().unwrap().contains(&expected));
}
