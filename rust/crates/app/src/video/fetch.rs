//! The [`MediaLoader`] of a signed-in window: unauthenticated downloads from the media
//! hosts the C# client allows, over the session's injected transport.
//!
//! - Only `https` addresses of [`is_embed_media`] hosts, or for the GIF picker of any
//!   public host name, as Discord's GIF service decides those; the transport follows no
//!   redirect and any 3xx answer is a failure.
//! - Only the CDN headers of the identity: no token, cookie or session header.
//! - An offline [`TransportGuard`] is refused before anything is started.
//! - Dropping the returned task cancels the download.
//! - Videos go to a private temporary folder, removed when the loader is dropped; folders
//!   left by a process that ended without that are removed when the next one is made.
//!
//! The transport hands over whole answers, so a video is in memory while it is saved.
//! That is why only one is fetched at a time.

use super::loader::{Loaded, MediaLoader, decode};
use aaacord_content::links::{is_embed_media, is_public_https, web_link};
use aaacord_net::{
    identity::Identity,
    transport::{Body, Headers, HttpRequest, HttpTransport, Method, TransportError},
};
use aaacord_session::TransportGuard;
use gpui::{App, AsyncApp, Task};
use std::{
    cell::{Cell, OnceCell, RefCell},
    fs::File,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    rc::Rc,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use tokio::{runtime::Runtime, sync::Semaphore, task::JoinHandle};

const FOLDER: &str = "aaacord-media-";
const LOCK: &str = "lock";
const PICTURE_EDGE: u32 = 1280;
const PICTURE_TYPES: [&str; 5] = [
    "image/png",
    "image/apng",
    "image/jpeg",
    "image/gif",
    "image/webp",
];

/// Media download size and dimension limits.
#[derive(Clone, Copy, Debug)]
pub struct FetchLimits {
    pub picture: usize,
    /// A picture whose address says it is a GIF.
    pub animation: usize,
    pub video: usize,
    pub picture_timeout: Duration,
    pub video_timeout: Duration,
    /// Saved videos kept, by count and size.
    pub files: usize,
    pub file_bytes: u64,
    /// Downloads started and not finished; more are refused.
    pub waiting: usize,
}

impl Default for FetchLimits {
    fn default() -> Self {
        const MIB: usize = 1024 * 1024;
        Self {
            picture: 8 * MIB,
            animation: 24 * MIB,
            video: 256 * MIB,
            picture_timeout: Duration::from_secs(20),
            video_timeout: Duration::from_secs(180),
            files: 8,
            file_bytes: 384 * MIB as u64,
            waiting: 64,
        }
    }
}

struct Saved {
    address: String,
    path: PathBuf,
    bytes: u64,
}

struct Folder {
    path: PathBuf,
    /// Held exclusively while this process uses the folder.
    lock: Option<File>,
}

impl Drop for Folder {
    fn drop(&mut self) {
        self.lock = None;
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

struct Inner {
    guard: Arc<TransportGuard>,
    headers: Headers,
    limits: FetchLimits,
    root: PathBuf,
    /// Three pictures at once, one video.
    pictures: Arc<Semaphore>,
    videos: Arc<Semaphore>,
    // Dropped in this order: the runtime first, so nothing is still running.
    runtime: OnceCell<Option<Runtime>>,
    transport: OnceCell<Option<Arc<dyn HttpTransport>>>,
    folder: OnceCell<Option<Folder>>,
    saved: RefCell<Vec<Saved>>,
    counter: Cell<u64>,
    waiting: Rc<Cell<usize>>,
}

/// See the module notes.
pub struct RemoteMedia(Rc<Inner>);

/// A download on the runtime, stopped when nothing waits for it any more.
struct Job {
    handle: JoinHandle<Option<Vec<u8>>>,
    waiting: Rc<Cell<usize>>,
}

impl Future for Job {
    type Output = Option<Vec<u8>>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        Pin::new(&mut self.handle)
            .poll(cx)
            .map(|done| done.ok().flatten())
    }
}

impl Drop for Job {
    fn drop(&mut self) {
        self.handle.abort();
        self.waiting.set(self.waiting.get().saturating_sub(1));
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Picture,
    /// A picture named by the GIF service.
    Service,
    Video,
}

struct Request {
    address: String,
    headers: Headers,
    limit: usize,
    timeout: Duration,
    attempts: u32,
    pictures_only: bool,
}

async fn download(
    transport: Arc<dyn HttpTransport>,
    slots: Arc<Semaphore>,
    request: Request,
) -> Option<Vec<u8>> {
    for attempt in 0..request.attempts {
        if attempt > 0 {
            tokio::time::sleep(Duration::from_millis(250 * u64::from(attempt))).await;
        }
        let _slot = slots.acquire().await.ok()?;
        let send = transport.send(
            HttpRequest {
                method: Method::Get,
                url: request.address.clone(),
                headers: request.headers.clone(),
                body: Body::Empty,
            },
            request.limit,
        );
        let response = match tokio::time::timeout(request.timeout, send).await {
            Ok(Ok(response)) => response,
            Ok(Err(TransportError::TooLarge)) => return None,
            Ok(Err(_)) | Err(_) => continue,
        };
        if !response.is_success() {
            // A redirect lands here and ends it: nothing is followed.
            if response.status == 429 || response.status >= 500 {
                continue;
            }
            return None;
        }
        if request.pictures_only {
            let kind = response.headers.get("content-type")?;
            let kind = kind.split(';').next().unwrap_or("").trim();
            if !PICTURE_TYPES.iter().any(|t| kind.eq_ignore_ascii_case(t)) {
                return None;
            }
        }
        // The transport holds to this too; a careless one must not get past.
        return (response.body.len() <= request.limit).then_some(response.body);
    }
    None
}

/// Only the four formats the C# client accepts reach a decoder.
fn accepted(bytes: &[u8]) -> bool {
    matches!(
        image::guess_format(bytes),
        Ok(image::ImageFormat::Png
            | image::ImageFormat::Jpeg
            | image::ImageFormat::Gif
            | image::ImageFormat::WebP)
    )
}

/// Removes folders whose process is gone. A live one holds its lock file open, so that
/// cannot be removed and the folder is left alone.
fn sweep(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else {
        return;
    };
    for entry in entries.flatten() {
        let ours = entry
            .file_name()
            .to_str()
            .is_some_and(|name| name.starts_with(FOLDER));
        if !ours || !entry.file_type().is_ok_and(|kind| kind.is_dir()) {
            continue;
        }
        let lock = entry.path().join(LOCK);
        // Unix removes an open file, so ask for the lock itself first.
        #[cfg(not(windows))]
        if File::open(&lock).is_ok_and(|file| file.try_lock().is_err()) {
            continue;
        }
        if lock.exists() && std::fs::remove_file(&lock).is_err() {
            continue;
        }
        let _ = std::fs::remove_dir_all(entry.path());
    }
}

fn hold(path: &Path) -> Option<File> {
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create(true).truncate(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt as _;
        options.share_mode(0);
    }
    let file = options.open(path).ok()?;
    #[cfg(not(windows))]
    file.try_lock().ok()?;
    Some(file)
}

fn extension(address: &str) -> &'static str {
    let path = address.split(['?', '#']).next().unwrap_or("");
    let found = path.rsplit_once('.').map_or("", |(_, ext)| ext);
    ["mp4", "webm", "mov", "m4v", "mkv"]
        .into_iter()
        .find(|known| found.eq_ignore_ascii_case(known))
        .unwrap_or("mp4")
}

impl RemoteMedia {
    /// `guard` is the session's; offline it refuses everything.
    pub fn new(guard: Arc<TransportGuard>) -> Self {
        let headers = if guard.is_offline() {
            Headers::new()
        } else {
            Identity::shared().cdn_headers()
        };
        Self::with(guard, headers, FetchLimits::default(), std::env::temp_dir())
    }

    /// Temporary folders are made under `root`.
    pub fn with(
        guard: Arc<TransportGuard>,
        headers: Headers,
        limits: FetchLimits,
        root: PathBuf,
    ) -> Self {
        sweep(&root);
        Self(Rc::new(Inner {
            guard,
            headers,
            limits,
            root,
            pictures: Arc::new(Semaphore::new(3)),
            videos: Arc::new(Semaphore::new(1)),
            runtime: OnceCell::new(),
            transport: OnceCell::new(),
            folder: OnceCell::new(),
            saved: RefCell::default(),
            counter: Cell::new(0),
            waiting: Rc::default(),
        }))
    }

    /// Where videos are saved, once one has been.
    pub fn folder(&self) -> Option<&Path> {
        Some(&self.0.folder.get()?.as_ref()?.path)
    }

    fn load(&self, address: &str, kind: Kind, cx: &mut App) -> Task<Option<Loaded>> {
        let Some(job) = self.start(address, kind) else {
            return Task::ready(None);
        };
        cx.spawn(async move |cx| {
            let bytes = job.await?;
            cx.background_executor()
                .spawn(async move {
                    if !accepted(&bytes) {
                        return None;
                    }
                    let image = crate::art::from_rgba(decode(&bytes, PICTURE_EDGE)?);
                    Some(Loaded {
                        image,
                        original: Some(bytes.into()),
                    })
                })
                .await
        })
    }

    fn start(&self, address: &str, kind: Kind) -> Option<Job> {
        let video = kind == Kind::Video;
        let inner = &*self.0;
        // Before anything else: offline there is no transport, thread or file.
        if inner.guard.is_offline() {
            return None;
        }
        let url = web_link(address)
            .filter(|url| is_embed_media(url) || kind == Kind::Service && is_public_https(url))?;
        if inner.waiting.get() >= inner.limits.waiting {
            return None;
        }
        let transport = inner
            .transport
            .get_or_init(|| Some(inner.guard.resolve().ok()?.http))
            .clone()?;
        let runtime = inner
            .runtime
            .get_or_init(|| {
                tokio::runtime::Builder::new_multi_thread()
                    .worker_threads(1)
                    .thread_name("aaacord media")
                    .enable_all()
                    .build()
                    .ok()
            })
            .as_ref()?;
        let limits = inner.limits;
        let gif = url.path().to_ascii_lowercase().ends_with(".gif");
        let request = Request {
            address: url.to_string(),
            headers: inner.headers.clone(),
            limit: match (video, gif) {
                (true, _) => limits.video,
                (false, true) => limits.animation,
                (false, false) => limits.picture,
            },
            timeout: if video {
                limits.video_timeout
            } else {
                limits.picture_timeout
            },
            attempts: if video { 1 } else { 3 },
            pictures_only: !video,
        };
        let slots = if video {
            inner.videos.clone()
        } else {
            inner.pictures.clone()
        };
        inner.waiting.set(inner.waiting.get() + 1);
        Some(Job {
            handle: runtime.spawn(download(transport, slots, request)),
            waiting: inner.waiting.clone(),
        })
    }
}

/// Picks a path in this process's folder and drops the oldest saved videos.
fn place(inner: &Inner, address: &str, bytes: u64) -> Option<PathBuf> {
    let folder = inner
        .folder
        .get_or_init(|| {
            static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
            let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            let name = format!("{FOLDER}{}-{number}", std::process::id());
            let path = inner.root.join(name);
            std::fs::create_dir_all(&path).ok()?;
            let lock = hold(&path.join(LOCK));
            Some(Folder { path, lock })
        })
        .as_ref()?;
    inner.counter.set(inner.counter.get() + 1);
    let path = folder
        .path
        .join(format!("{}.{}", inner.counter.get(), extension(address)));
    let mut saved = inner.saved.borrow_mut();
    saved.retain(|entry| entry.address != address);
    saved.push(Saved {
        address: address.to_string(),
        path: path.clone(),
        bytes,
    });
    while saved.len() > 1
        && (saved.len() > inner.limits.files
            || saved.iter().map(|entry| entry.bytes).sum::<u64>() > inner.limits.file_bytes)
    {
        // A file still being played cannot be removed; it goes with the folder.
        let _ = std::fs::remove_file(saved.remove(0).path);
    }
    Some(path)
}

async fn save(
    inner: std::rc::Weak<Inner>,
    address: String,
    job: Job,
    cx: &mut AsyncApp,
) -> Option<PathBuf> {
    let body = job.await?;
    let path = place(&*inner.upgrade()?, &address, body.len() as u64)?;
    let target = path.clone();
    cx.background_executor()
        .spawn(async move { std::fs::write(&target, body).ok() })
        .await?;
    Some(path)
}

impl MediaLoader for RemoteMedia {
    fn has_room(&self) -> bool {
        !self.0.guard.is_offline() && self.0.waiting.get() < self.0.limits.waiting / 2
    }

    fn picture(&self, address: &str, cx: &mut App) -> Task<Option<Loaded>> {
        self.load(address, Kind::Picture, cx)
    }

    fn service_picture(&self, address: &str, cx: &mut App) -> Task<Option<Loaded>> {
        self.load(address, Kind::Service, cx)
    }

    fn file(&self, address: &str, cx: &mut App) -> Task<Option<PathBuf>> {
        if self.0.guard.is_offline() {
            return Task::ready(None);
        }
        let kept = self
            .0
            .saved
            .borrow()
            .iter()
            .find(|entry| entry.address == address && entry.path.is_file())
            .map(|entry| entry.path.clone());
        if kept.is_some() {
            return Task::ready(kept);
        }
        let Some(job) = self.start(address, Kind::Video) else {
            return Task::ready(None);
        };
        let inner = Rc::downgrade(&self.0);
        let address = address.to_string();
        cx.spawn(async move |cx| save(inner, address, job, cx).await)
    }
}

#[cfg(test)]
#[path = "fetch_tests.rs"]
mod tests;
