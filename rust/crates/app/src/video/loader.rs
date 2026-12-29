//! What the media views show, and where its bytes come from. Nothing here reaches the
//! network: remote media is asked of an injected [`MediaLoader`], and without one a
//! labelled placeholder is shown.

use crate::{media::Source, messages::parts::MediaKind};
use gpui::{App, AppContext as _, RenderImage, SharedString, Task};
use std::{io::Cursor, path::Path, path::PathBuf, rc::Rc, sync::Arc};

/// Size and pixel limits for decoded media.
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 12_000;
const MAX_PIXELS: u64 = 32_000_000;
const PICTURE_EDGE: u32 = 1280;

/// A picture that is ready to draw.
#[derive(Clone)]
pub struct Loaded {
    pub image: Arc<RenderImage>,
    /// The file as it came, for Copy and Save original.
    pub original: Option<Arc<[u8]>>,
}

/// Fetches remote media on behalf of views. Views call it only for media the
/// user asked to see (or, for GIFs, that the settings say may play), and never for a
/// spoiler that is still covered. `None` from a task means it could not be had.
pub trait MediaLoader {
    fn picture(&self, address: &str, cx: &mut App) -> Task<Option<Loaded>>;
    /// A picture the GIF service named, on whatever host that is.
    fn service_picture(&self, address: &str, cx: &mut App) -> Task<Option<Loaded>> {
        self.picture(address, cx)
    }
    /// Whether small pictures nobody asked for may still be started; room is kept for the
    /// ones the reader is waiting for.
    fn has_room(&self) -> bool {
        true
    }
    /// A local copy of a remote video.
    fn file(&self, address: &str, cx: &mut App) -> Task<Option<PathBuf>>;
}

pub type Loader = Option<Rc<dyn MediaLoader>>;

/// Loads for the GIF picker, whose pictures come from the GIF service's own hosts.
pub(crate) struct ServiceLoader(pub Rc<dyn MediaLoader>);

impl MediaLoader for ServiceLoader {
    fn picture(&self, address: &str, cx: &mut App) -> Task<Option<Loaded>> {
        self.0.service_picture(address, cx)
    }

    fn file(&self, address: &str, cx: &mut App) -> Task<Option<PathBuf>> {
        self.0.file(address, cx)
    }
}

#[derive(Clone, PartialEq, Eq)]
pub enum Location {
    Local(Arc<Path>),
    Remote(SharedString),
    Missing,
}

/// Addresses and paths name things, so they are never printed.
impl std::fmt::Debug for Location {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Local(_) => "Local",
            Self::Remote(_) => "Remote",
            Self::Missing => "Missing",
        })
    }
}

fn marked(name: &str) -> bool {
    name.split(['?', '#'])
        .next()
        .and_then(|path| path.rsplit(['/', '\\', ':']).next())
        .and_then(|file| file.get(..8))
        .is_some_and(|start| start.eq_ignore_ascii_case("SPOILER_"))
}

#[derive(Clone)]
pub struct MediaItem {
    /// Stable across lists; what reveal and favorite events carry.
    pub key: SharedString,
    pub name: SharedString,
    pub kind: MediaKind,
    pub location: Location,
    /// A still shown before a video plays.
    pub poster: Location,
    /// A picture the host already has.
    pub ready: Option<Loaded>,
    spoiler: bool,
}

impl MediaItem {
    pub fn new(
        key: impl Into<SharedString>,
        name: impl Into<SharedString>,
        kind: MediaKind,
        location: Location,
    ) -> Self {
        Self {
            key: key.into(),
            name: name.into(),
            kind,
            location,
            poster: Location::Missing,
            ready: None,
            spoiler: false,
        }
    }

    pub fn local(
        key: impl Into<SharedString>,
        name: impl Into<SharedString>,
        kind: MediaKind,
        path: impl AsRef<Path>,
    ) -> Self {
        Self::new(key, name, kind, Location::Local(path.as_ref().into()))
    }

    /// Marks the item hidden. It cannot be unmarked: when in doubt this hides.
    pub fn spoiler(mut self, hidden: bool) -> Self {
        self.spoiler |= hidden;
        self
    }

    /// Set by the host, or by a `SPOILER_` name on the item or its address.
    pub fn is_spoiler(&self) -> bool {
        let at = |location: &Location| match location {
            Location::Local(path) => path.to_str().is_some_and(marked),
            Location::Remote(address) => marked(address),
            Location::Missing => false,
        };
        self.spoiler || marked(&self.name) || at(&self.location) || at(&self.poster)
    }

    pub fn is_video(&self) -> bool {
        matches!(self.kind, MediaKind::Video | MediaKind::GifVideo)
    }
}

impl std::fmt::Debug for MediaItem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "MediaItem({:?}, {:?})", self.kind, self.location)
    }
}

/// A local path that may be opened: a drive path to a file, never a network share.
pub(crate) fn openable(path: &Path) -> bool {
    path.to_str().is_some_and(|p| Source::file(p).is_some())
}

/// The file as it is, within the size limit.
pub(crate) fn read_bytes(path: &Path) -> Option<Vec<u8>> {
    if !openable(path) || std::fs::metadata(path).ok()?.len() > MAX_FILE {
        return None;
    }
    std::fs::read(path).ok()
}

/// Scales down so neither side exceeds `edge`.
fn scaled(full: image::RgbaImage, edge: u32) -> image::RgbaImage {
    let (width, height) = full.dimensions();
    let longest = width.max(height);
    if longest <= edge {
        return full;
    }
    let side = |side: u32| (u64::from(side) * u64::from(edge) / u64::from(longest)).max(1) as u32;
    image::imageops::thumbnail(&full, side(width), side(height))
}

/// Decodes after checking the size the header claims, and scales to `edge` at most.
pub(crate) fn decode(bytes: &[u8], edge: u32) -> Option<image::RgbaImage> {
    let probe = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let (width, height) = probe.into_dimensions().ok()?;
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return None;
    }
    let mut reader = image::ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(MAX_PIXELS * 6);
    reader.limits(limits);
    Some(scaled(reader.decode().ok()?.into_rgba8(), edge))
}

/// Reads and decodes a local picture away from the UI thread.
pub(crate) fn load_local(path: Arc<Path>, cx: &mut App) -> Task<Option<Loaded>> {
    cx.background_spawn(async move {
        let bytes = read_bytes(&path)?;
        let image = crate::art::from_rgba(decode(&bytes, PICTURE_EDGE)?);
        Some(Loaded {
            image,
            original: Some(bytes.into()),
        })
    })
}

/// A small copy of a local picture for a grid tile. The original bytes are not kept.
pub(crate) fn load_tile(path: Arc<Path>, edge: u32, cx: &mut App) -> Task<Option<Loaded>> {
    cx.background_spawn(async move {
        let image = crate::art::from_rgba(decode(&read_bytes(&path)?, edge)?);
        Some(Loaded {
            image,
            original: None,
        })
    })
}

/// A small copy of a picture the loader or host handed over, for a grid tile. Always a
/// copy, so releasing the tile cannot release the caller's picture.
pub(crate) fn shrink(loaded: Loaded, edge: u32, cx: &mut App) -> Task<Option<Loaded>> {
    cx.background_spawn(async move {
        let size = loaded.image.size(0);
        let (width, height) = (size.width.0.max(0) as u32, size.height.0.max(0) as u32);
        // Already in the drawing order, so the channels are left as they are.
        let full = image::RgbaImage::from_raw(width, height, loaded.image.as_bytes(0)?.to_vec())?;
        Some(Loaded {
            image: Arc::new(RenderImage::new(vec![image::Frame::new(scaled(
                full, edge,
            ))])),
            original: None,
        })
    })
}
