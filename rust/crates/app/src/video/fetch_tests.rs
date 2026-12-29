//! The loader against an in-memory transport. Nothing here opens a socket.

use super::*;
use aaacord_net::transport::{BoxFuture, HttpResponse, Socket, SocketTransport, Transports};
use gpui::TestAppContext;
use std::{
    io::Cursor,
    sync::{
        Mutex,
        atomic::{AtomicUsize, Ordering},
    },
};

#[derive(Default)]
struct Script {
    /// Addresses and header names of every request.
    seen: Mutex<Vec<(String, Vec<String>, usize)>>,
    answers: Mutex<Vec<(u16, &'static str, Vec<u8>)>>,
    /// Requests that never answer and count being dropped.
    hang: bool,
    cancelled: Arc<AtomicUsize>,
}

struct Http(Arc<Script>);

struct Cancelled(Arc<AtomicUsize>);

impl Drop for Cancelled {
    fn drop(&mut self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

impl HttpTransport for Http {
    fn send(
        &self,
        request: HttpRequest,
        max_response: usize,
    ) -> BoxFuture<'_, Result<HttpResponse, TransportError>> {
        let script = self.0.clone();
        Box::pin(async move {
            let names = request
                .headers
                .iter()
                .map(|(name, _)| name.to_ascii_lowercase())
                .collect();
            script
                .seen
                .lock()
                .unwrap()
                .push((request.url, names, max_response));
            if script.hang {
                let _guard = Cancelled(script.cancelled.clone());
                std::future::pending::<()>().await;
            }
            let mut answers = script.answers.lock().unwrap();
            if answers.is_empty() {
                return Err(TransportError::Connect);
            }
            let (status, kind, body) = answers.remove(0);
            let mut headers = Headers::new();
            headers.add("Content-Type", kind);
            Ok(HttpResponse {
                status,
                headers,
                body,
            })
        })
    }
}

struct NoSockets;

impl SocketTransport for NoSockets {
    fn connect<'a>(
        &'a self,
        _: &'a str,
        _: Headers,
        _: usize,
    ) -> BoxFuture<'a, Result<Socket, TransportError>> {
        Box::pin(async { Err(TransportError::Connect) })
    }
}

struct Root(PathBuf);

impl Root {
    fn new(name: &str) -> Self {
        let path =
            std::env::temp_dir().join(format!("aaacord-fetch-{}-{name}", std::process::id()));
        let _ = std::fs::remove_dir_all(&path);
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for Root {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

const PICTURE: &str = "https://cdn.discordapp.com/attachments/1/2/a.png?ex=1";

fn png() -> Vec<u8> {
    let mut bytes = Vec::new();
    image::RgbaImage::new(4, 2)
        .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
        .unwrap();
    bytes
}

fn loader(script: &Arc<Script>, root: &Root, limits: FetchLimits) -> RemoteMedia {
    let guard = TransportGuard::injected(Transports::new(Http(script.clone()), NoSockets));
    RemoteMedia::with(
        Arc::new(guard),
        Identity::with_system("en-US".into(), "UTC".into()).cdn_headers(),
        limits,
        root.0.clone(),
    )
}

fn script(answers: Vec<(u16, &'static str, Vec<u8>)>) -> Arc<Script> {
    Arc::new(Script {
        answers: Mutex::new(answers),
        ..Script::default()
    })
}

#[gpui::test]
async fn offline_refuses_before_anything(cx: &mut TestAppContext) {
    let root = Root::new("offline");
    let guard = Arc::new(TransportGuard::offline());
    let media = RemoteMedia::with(
        guard.clone(),
        Headers::new(),
        FetchLimits::default(),
        root.0.clone(),
    );
    assert!(cx.update(|cx| media.picture(PICTURE, cx)).await.is_none());
    let video = "https://cdn.discordapp.com/attachments/1/2/a.mp4";
    assert!(cx.update(|cx| media.file(video, cx)).await.is_none());
    assert!(!guard.real_attempted());
    assert!(media.0.runtime.get().is_none() && media.0.transport.get().is_none());
    assert!(media.folder().is_none());
}

#[gpui::test]
async fn only_allowed_https_hosts_are_asked_and_with_no_credentials(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = Root::new("hosts");
    let script = script(vec![(200, "image/png", png())]);
    let media = loader(&script, &root, FetchLimits::default());
    for refused in [
        "http://cdn.discordapp.com/attachments/1/2/a.png",
        "https://cdn.discordapp.com:8443/attachments/1/2/a.png",
        "https://user@cdn.discordapp.com/attachments/1/2/a.png",
        "https://cdn.discordapp.com/api/v9/users/@me",
        "https://discord.com/attachments/1/2/a.png",
        "https://cdn.discordapp.com.example.invalid/attachments/1/2/a.png",
        "https://example.invalid/a.png",
        "file:///c:/a.png",
    ] {
        assert!(cx.update(|cx| media.picture(refused, cx)).await.is_none());
    }
    assert!(script.seen.lock().unwrap().is_empty());
    let loaded = cx.update(|cx| media.picture(PICTURE, cx)).await.unwrap();
    assert_eq!(loaded.image.size(0).width.0, 4);
    assert_eq!(loaded.original.as_deref(), Some(&png()[..]));
    let seen = script.seen.lock().unwrap();
    assert_eq!(seen.len(), 1);
    let (url, headers, limit) = &seen[0];
    assert_eq!(url, PICTURE);
    assert_eq!(*limit, 8 * 1024 * 1024);
    assert!(headers.iter().any(|h| h == "user-agent"));
    for name in headers {
        assert!(
            ![
                "authorization",
                "cookie",
                "x-super-properties",
                "x-fingerprint"
            ]
            .contains(&name.as_str()),
            "{name}"
        );
    }
    assert_eq!(media.0.waiting.get(), 0);
}

#[gpui::test]
async fn redirects_wrong_types_and_oversize_answers_fail(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = Root::new("bad");
    let script = script(vec![
        (302, "image/png", png()),
        (404, "image/png", png()),
        (200, "text/html", png()),
        (200, "image/png", b"<html>not a picture</html>".to_vec()),
        (200, "image/png", vec![0; 200]),
    ]);
    let limits = FetchLimits {
        picture: 100,
        ..FetchLimits::default()
    };
    let media = loader(&script, &root, limits);
    for _ in 0..5 {
        assert!(cx.update(|cx| media.picture(PICTURE, cx)).await.is_none());
    }
    // None of them was tried again.
    assert_eq!(script.seen.lock().unwrap().len(), 5);
}

#[gpui::test]
async fn a_busy_server_is_tried_three_times(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = Root::new("busy");
    let script = script(vec![
        (429, "text/plain", Vec::new()),
        (503, "text/plain", Vec::new()),
        (200, "image/png", png()),
    ]);
    let media = loader(&script, &root, FetchLimits::default());
    assert!(cx.update(|cx| media.picture(PICTURE, cx)).await.is_some());
    assert_eq!(script.seen.lock().unwrap().len(), 3);
}

#[gpui::test]
async fn dropping_the_task_cancels_the_download_and_too_many_are_refused(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = Root::new("cancel");
    let script = Arc::new(Script {
        hang: true,
        ..Script::default()
    });
    let limits = FetchLimits {
        waiting: 2,
        ..FetchLimits::default()
    };
    let media = loader(&script, &root, limits);
    let first = cx.update(|cx| media.picture(PICTURE, cx));
    let second = cx.update(|cx| media.picture(PICTURE, cx));
    assert!(cx.update(|cx| media.picture(PICTURE, cx)).await.is_none());
    let started = std::time::Instant::now();
    while script.seen.lock().unwrap().len() < 2 {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::yield_now();
    }
    drop((first, second));
    cx.run_until_parked();
    while script.cancelled.load(Ordering::SeqCst) < 2 {
        assert!(started.elapsed() < Duration::from_secs(10));
        std::thread::yield_now();
    }
    assert_eq!(media.0.waiting.get(), 0);
}

#[gpui::test]
async fn videos_are_saved_reused_bounded_and_removed_on_close(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = Root::new("videos");
    let script = script(vec![
        (200, "video/mp4", vec![1; 40]),
        (200, "video/webm", vec![2; 40]),
        (200, "video/mp4", vec![3; 40]),
    ]);
    let limits = FetchLimits {
        files: 2,
        ..FetchLimits::default()
    };
    let media = loader(&script, &root, limits);
    let at = |name: &str| format!("https://cdn.discordapp.com/attachments/1/2/{name}");
    let first = cx.update(|cx| media.file(&at("a.mp4"), cx)).await.unwrap();
    assert_eq!(std::fs::read(&first).unwrap(), vec![1; 40]);
    let again = cx.update(|cx| media.file(&at("a.mp4"), cx)).await;
    assert_eq!(again.as_ref(), Some(&first));
    assert_eq!(script.seen.lock().unwrap().len(), 1);
    let second = cx.update(|cx| media.file(&at("b.webm"), cx)).await.unwrap();
    assert!(second.extension().is_some_and(|e| e == "webm"));
    let third = cx.update(|cx| media.file(&at("c.exe"), cx)).await.unwrap();
    assert!(third.extension().is_some_and(|e| e == "mp4"));
    assert!(!first.exists(), "the oldest went");
    assert!(second.exists() && third.exists());
    let folder = media.folder().unwrap().to_path_buf();
    assert!(folder.starts_with(&root.0));
    drop(media);
    assert!(!folder.exists());
}

#[test]
fn folders_left_behind_are_removed_and_one_in_use_is_not() {
    let root = Root::new("sweep");
    let stale = root.0.join(format!("{FOLDER}1-0"));
    let live = root.0.join(format!("{FOLDER}2-0"));
    let other = root.0.join("unrelated");
    for folder in [&stale, &live, &other] {
        std::fs::create_dir_all(folder).unwrap();
        std::fs::write(folder.join("1.mp4"), b"x").unwrap();
    }
    std::fs::write(stale.join(LOCK), b"").unwrap();
    let held = hold(&live.join(LOCK)).unwrap();
    sweep(&root.0);
    assert!(!stale.exists());
    assert!(live.join("1.mp4").exists() && other.join("1.mp4").exists());
    drop(held);
    sweep(&root.0);
    assert!(!live.exists() && other.exists());
}
