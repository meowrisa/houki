//! Decoded pictures shared by every view: emoji, avatars and message images.
//! Lookups return at once; a picture that is still being decoded is `None` and every
//! window is redrawn when it arrives.
//!
//! Only [`Source::Icon`] is ever fetched, through the loader the signed-in window installs
//! and while [`allow_icons`] says so. Emoji artwork comes from the bundled
//! `twemoji-17.0.3.zip`, looked for in this order:
//!
//! 1. beside the executable,
//! 2. in an `assets` folder beside the executable,
//! 3. in the source tree's `assets` folder, only while the executable runs from the
//!    workspace's own `target` directory (development builds, tests and benchmarks).
//!
//! Without it emoji fall back to the system font or a placeholder; nothing is downloaded.
//!
//! Cache and decode limits: emoji and avatars share a cache of
//! 1024 pictures or 16 MiB, animated emoji one of 256 or 48 MiB, message pictures one of 64 or
//! 96 MiB; a source file may be at most 8 MiB, 12000 pixels a side and 32 million pixels,
//! and is scaled to 1280.

use crate::messages::MediaServices;
use aaacord_content::emoji::TwemojiArchive;
use gpui::{App, Global, RenderImage, SharedString, Task};
use std::{
    cell::RefCell,
    collections::{HashMap, HashSet},
    fs::File,
    io::{BufReader, Cursor},
    path::{Path, PathBuf},
    rc::Rc,
    sync::{Arc, Mutex, OnceLock},
    time::{Duration, Instant},
};

pub const ARCHIVE: &str = "twemoji-17.0.3.zip";
/// The edge of a Twemoji glyph in the archive.
const GLYPH: u32 = 72;
/// What [`emoji`] returns: twice the usual inline size, so linear sampling stays smooth.
const DEFAULT_EMOJI: u32 = 36;
const MAX_FILE: u64 = 8 * 1024 * 1024;
const MAX_SIDE: u32 = 12_000;
const MAX_PIXELS: u64 = 32_000_000;
const PICTURE_EDGE: u32 = 1280;

/// Room for the longest friends list (1000 people at 64 pixels, 16 KiB each). Every row of it
/// is drawn at once, so a smaller cache would drop and fetch pictures that are on screen.
const SMALL_ENTRIES: usize = 1024;
const SMALL_BYTES: usize = 16 * 1024 * 1024;
const LARGE_ENTRIES: usize = 64;
const LARGE_BYTES: usize = 96 * 1024 * 1024;
/// Animated emoji, with all their frames.
const MOVING_ENTRIES: usize = 256;
const MOVING_BYTES: usize = 48 * 1024 * 1024;
/// An animation drawn this recently is not dropped to make room for another: with more in
/// view than fit, the rest stand still instead of all being fetched again and again.
const IN_VIEW: Duration = Duration::from_secs(5);
/// How long an icon that could not be had is left alone.
const ICON_RETRY: Duration = Duration::from_secs(300);

/// Something that can be drawn once decoded.
#[derive(Clone, PartialEq, Eq, Hash)]
pub enum Source {
    /// One Unicode emoji sequence at an exact edge in device pixels.
    Emoji { text: SharedString, pixels: u32 },
    /// A local picture, scaled down to 1280 at most.
    File(Arc<Path>),
    /// A small picture on Discord's CDN: an avatar, a server icon or a server's emoji.
    Icon(SharedString),
    /// A picture somewhere else. Only [`fetch`] fills it in: this module has no way to
    /// reach the network.
    Remote(SharedString),
}

/// Text, paths and addresses are never printed.
impl std::fmt::Debug for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Source::Emoji { .. } => "Emoji",
            Source::File(_) => "File",
            Source::Icon(_) => "Icon",
            Source::Remote(_) => "Remote",
        })
    }
}

impl Source {
    pub fn emoji(text: &str, device_pixels: u32) -> Self {
        Source::Emoji {
            text: text.to_string().into(),
            pixels: device_pixels.clamp(8, GLYPH),
        }
    }

    /// A local picture. Network shares and relative paths are refused: opening a share
    /// named by someone else would hand it this account's Windows credentials.
    pub fn file(path: &str) -> Option<Self> {
        #[cfg(windows)]
        let bytes = path.as_bytes();
        #[cfg(windows)]
        let local = bytes.len() > 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && matches!(bytes[2], b'\\' | b'/');
        #[cfg(not(windows))]
        let local = Path::new(path).is_absolute() && !path.starts_with("//");
        (local && Path::new(path).is_file()).then(|| Source::File(Path::new(path).into()))
    }

    fn small(&self) -> bool {
        matches!(self, Source::Emoji { .. } | Source::Icon(_))
    }
}

struct Entry {
    /// `None` remembers a picture that cannot be decoded.
    image: Option<Arc<RenderImage>>,
    bytes: usize,
    used: u64,
    at: Instant,
    /// When it was last asked for.
    seen: Instant,
}

/// A least-recently-used set bounded by count and decoded bytes.
struct Pool {
    entries: HashMap<Source, Entry>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl Pool {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    /// Adds a picture and returns those pushed out.
    fn insert(
        &mut self,
        source: Source,
        image: Option<Arc<RenderImage>>,
        used: u64,
    ) -> Vec<Arc<RenderImage>> {
        let bytes = image.as_ref().map_or(0, |image| decoded_bytes(image));
        let entry = Entry {
            image,
            bytes,
            used,
            at: Instant::now(),
            seen: Instant::now(),
        };
        if let Some(old) = self.entries.insert(source.clone(), entry) {
            self.bytes -= old.bytes;
        }
        self.bytes += bytes;
        let mut dropped = Vec::new();
        while self.entries.len() > self.max_entries || self.bytes > self.max_bytes {
            let oldest = self
                .entries
                .iter()
                .filter(|(key, _)| **key != source)
                .min_by_key(|(_, entry)| entry.used)
                .map(|(key, _)| key.clone());
            let Some(entry) = oldest.and_then(|key| self.entries.remove(&key)) else {
                break;
            };
            self.bytes -= entry.bytes;
            dropped.extend(entry.image);
        }
        dropped
    }
}

struct State {
    small: Pool,
    large: Pool,
    moving: Pool,
    /// Decodes in flight, so a second request does not start another.
    pending: HashSet<Source>,
    clock: u64,
    decodes: u64,
    dirty: bool,
}

impl State {
    /// The entry of a source, marked as used now. `Some(None)` is a remembered failure.
    fn touch(&mut self, source: &Source) -> Option<Option<Arc<RenderImage>>> {
        self.clock += 1;
        if let Some(entry) = self.moving.entries.get_mut(source) {
            (entry.used, entry.seen) = (self.clock, Instant::now());
            return Some(entry.image.clone());
        }
        let pool = if source.small() {
            &mut self.small
        } else {
            &mut self.large
        };
        let entry = pool.entries.get_mut(source)?;
        if entry.image.is_none()
            && matches!(source, Source::Icon(_))
            && entry.at.elapsed() > ICON_RETRY
        {
            pool.entries.remove(source);
            return None;
        }
        (entry.used, entry.seen) = (self.clock, Instant::now());
        Some(entry.image.clone())
    }
}

impl State {
    /// Keeps an animation, or its first frame while those in view leave no room for it.
    /// Returns what was pushed out.
    fn keep_moving(
        &mut self,
        source: Source,
        image: Arc<RenderImage>,
        used: u64,
    ) -> Vec<Arc<RenderImage>> {
        let bytes = decoded_bytes(&image);
        let (mut free, mut places) = (
            self.moving.max_bytes.saturating_sub(self.moving.bytes),
            self.moving.max_entries - self.moving.entries.len(),
        );
        for entry in self.moving.entries.values() {
            if entry.seen.elapsed() > IN_VIEW {
                (free, places) = (free + entry.bytes, places + 1);
            }
        }
        if bytes <= free && places > 0 {
            return self.moving.insert(source, Some(image), used);
        }
        let size = image.size(0).map(|side| side.0.max(0) as u32);
        let still = image
            .as_bytes(0)
            .and_then(|first| image::RgbaImage::from_raw(size.width, size.height, first.to_vec()))
            .map(|first| Arc::new(RenderImage::new(vec![image::Frame::new(first)])));
        self.small.insert(source, still, used)
    }
}

#[derive(Clone)]
struct Media(Rc<RefCell<State>>);

impl Global for Media {}

fn media(cx: &mut App) -> Media {
    if let Some(found) = cx.try_global::<Media>() {
        return found.clone();
    }
    let media = Media(Rc::new(RefCell::new(State {
        small: Pool::new(SMALL_ENTRIES, SMALL_BYTES),
        large: Pool::new(LARGE_ENTRIES, LARGE_BYTES),
        moving: Pool::new(MOVING_ENTRIES, MOVING_BYTES),
        pending: HashSet::new(),
        clock: 0,
        decodes: 0,
        dirty: false,
    })));
    cx.set_global(media.clone());
    media
}

/// Whether the bundled Twemoji archive is present and can decode `"🐾"`.
pub fn twemoji_available() -> bool {
    archive().is_some() && decode(&Source::emoji("🐾", DEFAULT_EMOJI)).is_some()
}

/// Twemoji artwork for one Unicode emoji sequence, from the bundled archive.
pub fn emoji(emoji: &str, cx: &mut App) -> Option<Arc<RenderImage>> {
    get(&Source::emoji(emoji, DEFAULT_EMOJI), cx)
}

/// The picture if it is ready. Otherwise starts decoding it once and returns `None`. A
/// remote source is only looked up: see [`fetch`].
pub fn get(source: &Source, cx: &mut App) -> Option<Arc<RenderImage>> {
    if let Source::Icon(address) = source {
        return icon(source, address, cx);
    }
    if matches!(source, Source::Remote(_)) {
        return match peek(source, cx) {
            Remote::Ready(image) => Some(image),
            _ => None,
        };
    }
    let media = media(cx);
    {
        let mut state = media.0.borrow_mut();
        if let Some(found) = state.touch(source) {
            return found;
        }
        if !state.pending.insert(source.clone()) {
            return None;
        }
        state.decodes += 1;
    }
    let source = source.clone();
    cx.spawn(async move |cx| {
        let wanted = source.clone();
        let image = cx
            .background_executor()
            .spawn(async move { decode(&wanted) })
            .await;
        cx.update(|cx| arrived(media, source, image, cx));
    })
    .detach();
    None
}

/// Whether avatars, server icons and server emoji may be fetched: "Manual only" turns
/// them off.
#[derive(Clone, Copy, PartialEq)]
struct Icons {
    /// Real accounts: no drawn portraits in place of a missing picture.
    signed_in: bool,
    allowed: bool,
}

impl Global for Icons {}

pub(crate) fn allow_icons(signed_in: bool, allowed: bool, cx: &mut App) {
    let next = Icons { signed_in, allowed };
    if cx.try_global::<Icons>() != Some(&next) {
        cx.set_global(next);
        cx.refresh_windows();
    }
}

/// Whether the people shown are real accounts rather than the demo's.
pub(crate) fn signed_in(cx: &App) -> bool {
    cx.try_global::<Icons>()
        .is_some_and(|icons| icons.signed_in)
}

fn icon(source: &Source, address: &str, cx: &mut App) -> Option<Arc<RenderImage>> {
    if !cx.try_global::<Icons>().is_some_and(|icons| icons.allowed) {
        return None;
    }
    match peek(source, cx) {
        Remote::Ready(image) => return Some(image),
        Remote::Unasked => {}
        Remote::Loading | Remote::Failed => return None,
    }
    // While the loader is busy this is not a failure: the next picture to arrive redraws
    // the window, which asks again.
    let loader = MediaServices::of(cx).loader.filter(|l| l.has_room())?;
    let task = loader.picture(address, cx);
    let task = cx.spawn(async move |cx| {
        let loaded = task.await?;
        let Some(file) = loaded.original.filter(|file| file.starts_with(b"GIF8")) else {
            return Some(loaded.image);
        };
        let moving = cx
            .background_executor()
            .spawn(async move { crate::messages::animation::decode_emoji(&file) })
            .await;
        Some(moving.unwrap_or(loaded.image))
    });
    fetch(source.clone(), task, cx);
    None
}

/// Whether an icon that is not ready can still arrive, rather than having failed or being
/// turned off.
pub(crate) fn awaited(source: &Source, cx: &mut App) -> bool {
    let fetched = cx
        .try_global::<Icons>()
        .is_some_and(|icons| icons.signed_in && icons.allowed)
        && MediaServices::of(cx).loader.is_some();
    fetched && matches!(peek(source, cx), Remote::Loading | Remote::Unasked)
}

/// How far a remote picture has got.
pub(crate) enum Remote {
    Ready(Arc<RenderImage>),
    Loading,
    Failed,
    Unasked,
}

pub(crate) fn peek(source: &Source, cx: &mut App) -> Remote {
    let media = media(cx);
    let mut state = media.0.borrow_mut();
    match state.touch(source) {
        Some(Some(image)) => Remote::Ready(image),
        Some(None) => Remote::Failed,
        None if state.pending.contains(source) => Remote::Loading,
        None => Remote::Unasked,
    }
}

/// Keeps what `task` brings as the picture of `source`, unless one is already on its way.
pub(crate) fn fetch(source: Source, task: Task<Option<Arc<RenderImage>>>, cx: &mut App) {
    let media = media(cx);
    if !media.0.borrow_mut().pending.insert(source.clone()) {
        return;
    }
    cx.spawn(async move |cx| {
        let image = task.await;
        cx.update(|cx| arrived(media, source, image, cx));
    })
    .detach();
}

/// Forgets a failure, so the picture can be asked for again.
pub(crate) fn forget(source: &Source, cx: &mut App) {
    let media = media(cx);
    let mut state = media.0.borrow_mut();
    if state
        .large
        .entries
        .get(source)
        .is_some_and(|entry| entry.image.is_none())
    {
        state.large.entries.remove(source);
    }
}

/// Puts a picture that has been decoded into its pool and redraws.
fn arrived(media: Media, source: Source, image: Option<Arc<RenderImage>>, cx: &mut App) {
    let dropped = {
        let mut state = media.0.borrow_mut();
        state.pending.remove(&source);
        state.clock += 1;
        let clock = state.clock;
        match image {
            Some(image) if source.small() && image.frame_count() > 1 => {
                state.keep_moving(source, image, clock)
            }
            image if source.small() => state.small.insert(source, image, clock),
            image => state.large.insert(source, image, clock),
        }
    };
    // Frees the copy on the graphics card too.
    for image in dropped {
        cx.drop_image(image, None);
    }
    let schedule = {
        let mut state = media.0.borrow_mut();
        let need = !state.dirty;
        state.dirty = true;
        need
    };
    if schedule {
        cx.defer(move |cx| {
            media.0.borrow_mut().dirty = false;
            cx.refresh_windows();
        });
    }
}

/// Whether a picture was ever asked for, so tests can tell what was never loaded.
#[cfg(test)]
pub(crate) fn requested(source: &Source, cx: &App) -> bool {
    cx.try_global::<Media>().is_some_and(|media| {
        let state = media.0.borrow();
        state.pending.contains(source)
            || state.small.entries.contains_key(source)
            || state.moving.entries.contains_key(source)
            || state.large.entries.contains_key(source)
    })
}

fn decoded_bytes(image: &RenderImage) -> usize {
    (0..image.frame_count())
        .filter_map(|frame| image.as_bytes(frame))
        .map(<[u8]>::len)
        .sum()
}

fn decode(source: &Source) -> Option<Arc<RenderImage>> {
    match source {
        Source::Emoji { text, pixels } => {
            let png = archive()?.lock().ok()?.png(text)?;
            let picture = bounded(Cursor::new(png), 256)?;
            Some(scaled(picture, *pixels))
        }
        Source::File(path) => {
            let file = File::open(path).ok()?;
            if file.metadata().ok()?.len() > MAX_FILE {
                return None;
            }
            let picture = bounded(BufReader::new(file), MAX_SIDE)?;
            Some(scaled(picture, PICTURE_EDGE))
        }
        Source::Icon(_) | Source::Remote(_) => None,
    }
}

/// Decodes a picture after checking the size its header claims, before allocating for it.
fn bounded<R: std::io::BufRead + std::io::Seek>(
    reader: R,
    max_side: u32,
) -> Option<image::RgbaImage> {
    decode_bounded(reader, max_side, false)
}

fn decode_bounded<R: std::io::BufRead + std::io::Seek>(
    mut reader: R,
    max_side: u32,
    wallpaper: bool,
) -> Option<image::RgbaImage> {
    let mut probe = image::ImageReader::new(&mut reader)
        .with_guessed_format()
        .ok()?;
    let format = probe.format()?;
    if wallpaper
        && !matches!(
            format,
            image::ImageFormat::Png
                | image::ImageFormat::Jpeg
                | image::ImageFormat::WebP
                | image::ImageFormat::Bmp
        )
    {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_alloc = Some(MAX_PIXELS * 6);
    if wallpaper {
        limits.max_image_width = Some(max_side);
        limits.max_image_height = Some(max_side);
        probe.limits(limits.clone());
    }
    let (width, height) = probe.into_dimensions().ok()?;
    if width == 0
        || height == 0
        || width > max_side
        || height > max_side
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return None;
    }
    reader.rewind().ok()?;
    let mut full = image::ImageReader::with_format(reader, format);
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    full.limits(limits);
    Some(full.decode().ok()?.into_rgba8())
}

/// The file behind a local path, following folder links one step at a time so that no
/// step can reach a network share. Windows never sees a path that was not checked first.
#[cfg(windows)]
fn local_file(path: &Path) -> Option<PathBuf> {
    use windows::{Win32::Storage::FileSystem::GetDriveTypeW, core::PCWSTR};
    let (mut at, mut names) = local_parts(path)?;
    let mut links = 0;
    loop {
        if at.parent().is_none() {
            let letter = *at.to_str()?.as_bytes().first()?;
            let drive = [u16::from(letter), b':' as u16, b'\\' as u16, 0];
            // SAFETY: the NUL-terminated drive root lives through the call.
            // Permit local removable/fixed drives, optical discs and RAM disks only.
            if !matches!(
                unsafe { GetDriveTypeW(PCWSTR(drive.as_ptr())) },
                2 | 3 | 5 | 6
            ) {
                return None;
            }
        }
        let Some(name) = names.pop_front() else {
            return Some(at);
        };
        let next = at.join(name);
        // True for symbolic links and junctions, not for synced cloud files.
        if !std::fs::symlink_metadata(&next).ok()?.is_symlink() {
            at = next;
            continue;
        }
        links += 1;
        if links > 16 {
            return None;
        }
        let mut target = at.join(std::fs::read_link(&next).ok()?);
        target.extend(names);
        (at, names) = local_parts(&target)?;
    }
}

/// A drive root and the plain names below it. `None` for shares, devices and volumes.
#[cfg(windows)]
fn local_parts(path: &Path) -> Option<(PathBuf, std::collections::VecDeque<std::ffi::OsString>)> {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    let Component::Prefix(prefix) = parts.next()? else {
        return None;
    };
    let (Prefix::Disk(letter) | Prefix::VerbatimDisk(letter)) = prefix.kind() else {
        return None;
    };
    if parts.next()? != Component::RootDir {
        return None;
    }
    let mut names = std::collections::VecDeque::new();
    for part in parts {
        match part {
            Component::Normal(name) => names.push_back(name.to_owned()),
            Component::ParentDir => drop(names.pop_back()),
            Component::CurDir => {}
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }
    Some((format!("{}:\\", char::from(letter)).into(), names))
}

/// Only an ordinary file: opening a pipe or a device could block for good.
#[cfg(not(windows))]
fn local_file(path: &Path) -> Option<PathBuf> {
    std::fs::metadata(path)
        .ok()?
        .is_file()
        .then(|| path.to_owned())
}

/// Read on the background executor only. A 4K BMP is about 24 MiB. Keep
/// wallpaper out of both media pools so changing it releases the old pixels.
pub(crate) fn wallpaper(path: &str) -> Option<image::RgbaImage> {
    if !aaacord_state::settings::Background::local_image(path) {
        return None;
    }
    let file = File::open(local_file(Path::new(path))?).ok()?;
    let info = file.metadata().ok()?;
    if !info.is_file() || info.len() > 32 * 1024 * 1024 {
        return None;
    }
    decode_bounded(BufReader::new(file), MAX_SIDE, true)
}

/// Scales down so neither side exceeds `edge`, on premultiplied pixels so transparent
/// borders do not darken the outline.
fn scaled(picture: image::RgbaImage, edge: u32) -> Arc<RenderImage> {
    let (width, height) = picture.dimensions();
    let longest = width.max(height);
    if longest <= edge {
        return crate::art::from_rgba(picture);
    }
    let fit = |side: u32| ((u64::from(side) * u64::from(edge)) / u64::from(longest)).max(1) as u32;
    resized(picture, (fit(width), fit(height)))
}

pub(crate) fn resized(mut picture: image::RgbaImage, size: (u32, u32)) -> Arc<RenderImage> {
    if picture.dimensions() != size {
        for pixel in picture.pixels_mut() {
            let alpha = u32::from(pixel.0[3]);
            for channel in &mut pixel.0[..3] {
                *channel = ((u32::from(*channel) * alpha + 127) / 255) as u8;
            }
        }
        picture = image::imageops::resize(
            &picture,
            size.0,
            size.1,
            image::imageops::FilterType::CatmullRom,
        );
        for pixel in picture.pixels_mut() {
            let alpha = u32::from(pixel.0[3]);
            if alpha == 0 {
                continue;
            }
            for channel in &mut pixel.0[..3] {
                *channel = ((u32::from(*channel) * 255 + alpha / 2) / alpha).min(255) as u8;
            }
        }
    }
    crate::art::from_rgba(picture)
}

/// Where the Twemoji archive is, given the executable's path. See the module notes.
fn locate(executable: &Path) -> Option<PathBuf> {
    let beside = executable.parent()?;
    let mut candidates = vec![beside.join(ARCHIVE), beside.join("assets").join(ARCHIVE)];
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    if let (Some(workspace), Some(repository)) =
        (manifest.ancestors().nth(2), manifest.ancestors().nth(3))
        && (executable.starts_with(workspace.join("target"))
            || option_env!("CARGO_TARGET_DIR")
                .filter(|dir| !dir.is_empty())
                .is_some_and(|dir| Path::new(dir).is_absolute() && executable.starts_with(dir)))
    {
        candidates.push(repository.join("assets").join(ARCHIVE));
    }
    candidates.into_iter().find(|path| path.is_file())
}

type Archive = Mutex<TwemojiArchive<BufReader<File>>>;

/// Opened once, on the first decode, off the UI thread.
fn archive() -> Option<&'static Archive> {
    static ARCHIVE_FILE: OnceLock<Option<Archive>> = OnceLock::new();
    ARCHIVE_FILE
        .get_or_init(|| {
            let path = locate(&std::env::current_exe().ok()?)?;
            let file = BufReader::new(File::open(path).ok()?);
            TwemojiArchive::open(file).ok().map(Mutex::new)
        })
        .as_ref()
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;

    fn picture(width: u32, height: u32) -> Arc<RenderImage> {
        crate::art::from_rgba(image::RgbaImage::new(width, height))
    }

    fn key(n: u32) -> Source {
        Source::emoji(&n.to_string(), 36)
    }

    #[test]
    fn the_cache_drops_the_least_recently_used_by_bytes_and_count() {
        // Room for two 10 x 10 pictures (400 bytes each).
        let mut pool = Pool::new(10, 800);
        assert!(pool.insert(key(1), Some(picture(10, 10)), 1).is_empty());
        assert!(pool.insert(key(2), Some(picture(10, 10)), 2).is_empty());
        pool.entries.get_mut(&key(1)).expect("kept").used = 3;
        assert_eq!(pool.insert(key(3), Some(picture(10, 10)), 4).len(), 1);
        assert!(!pool.entries.contains_key(&key(2)));
        assert_eq!(pool.bytes, 800);

        let mut counted = Pool::new(2, 1 << 20);
        for n in 0..5 {
            counted.insert(key(n), None, u64::from(n));
        }
        assert_eq!(counted.entries.len(), 2);
        assert_eq!(counted.bytes, 0);
    }

    #[gpui::test]
    fn icons_are_fetched_once_allowed_and_there_is_room(cx: &mut TestAppContext) {
        use crate::video::{Loaded, MediaLoader};
        use std::{cell::Cell, path::PathBuf};
        #[derive(Default)]
        struct Fake {
            room: Cell<bool>,
            asked: Cell<usize>,
        }
        impl MediaLoader for Fake {
            fn picture(&self, _: &str, _: &mut App) -> Task<Option<Loaded>> {
                self.asked.set(self.asked.get() + 1);
                Task::ready(Some(Loaded {
                    image: picture(8, 8),
                    original: None,
                }))
            }
            fn has_room(&self) -> bool {
                self.room.get()
            }
            fn file(&self, _: &str, _: &mut App) -> Task<Option<PathBuf>> {
                Task::ready(None)
            }
        }
        let fake = Rc::new(Fake::default());
        let icon = Source::Icon("https://cdn.discordapp.com/icons/1/a.png".into());
        cx.update(|cx| {
            MediaServices {
                loader: Some(fake.clone()),
                engine: None,
            }
            .install(cx);
        });
        let show = |cx: &mut TestAppContext| {
            cx.update(|cx| get(&icon, cx));
            cx.run_until_parked();
            (cx.update(|cx| get(&icon, cx)).is_some(), fake.asked.get())
        };
        assert_eq!(show(cx), (false, 0), "not signed in");
        cx.update(|cx| allow_icons(true, false, cx));
        assert_eq!(show(cx), (false, 0), "saving data");
        cx.update(|cx| allow_icons(true, true, cx));
        assert_eq!(
            show(cx),
            (false, 0),
            "the loader is busy, which is no failure"
        );
        fake.room.set(true);
        assert_eq!(show(cx), (true, 1));
        assert_eq!(show(cx), (true, 1), "kept");
    }

    #[test]
    fn a_claimed_size_is_checked_before_decoding() {
        let png = |width: u32, height: u32| {
            let mut bytes = Vec::new();
            image::RgbaImage::new(width, height)
                .write_to(&mut Cursor::new(&mut bytes), image::ImageFormat::Png)
                .expect("encodes");
            bytes
        };
        assert!(bounded(Cursor::new(png(64, 64)), 256).is_some());
        assert!(bounded(Cursor::new(png(300, 4)), 256).is_none());
        assert!(bounded(Cursor::new(b"not a picture".to_vec()), 256).is_none());
    }

    #[test]
    fn background_refuses_false_formats_corruption_and_excessive_sizes() {
        use image::{ImageFormat, Rgb, RgbImage};
        let path = std::env::temp_dir().join(format!("aaacord-wall-{}.png", std::process::id()));
        let load = || wallpaper(path.to_str().expect("temporary path"));
        let image = RgbImage::from_pixel(36, 18, Rgb([0x12, 0x77, 0xbc]));
        for format in [
            ImageFormat::Png,
            ImageFormat::Jpeg,
            ImageFormat::Bmp,
            ImageFormat::WebP,
        ] {
            image.save_with_format(&path, format).unwrap();
            assert_eq!(load().unwrap().dimensions(), (36, 18));
        }
        // File length is an independent guard, including a valid image with junk appended.
        File::options()
            .write(true)
            .open(&path)
            .unwrap()
            .set_len(32 * 1024 * 1024 + 1)
            .unwrap();
        assert!(load().is_none());
        image.save_with_format(&path, ImageFormat::Gif).unwrap();
        assert!(load().is_none(), "renaming a GIF must not enable animation");
        std::fs::write(&path, b"corrupt").unwrap();
        assert!(load().is_none());
        RgbImage::new(12_001, 1).save(&path).unwrap();
        assert!(load().is_none());
        // A small BMP claiming 6400 x 6000 pixels must not reach the pixel decoder.
        image.save_with_format(&path, ImageFormat::Bmp).unwrap();
        let mut bytes = std::fs::read(&path).unwrap();
        bytes[18..22].copy_from_slice(&6400_u32.to_le_bytes());
        bytes[22..26].copy_from_slice(&6000_u32.to_le_bytes());
        std::fs::write(&path, bytes).unwrap();
        assert!(load().is_none());
        std::fs::remove_file(&path).unwrap();
        assert!(load().is_none());
    }

    #[cfg(windows)]
    #[test]
    fn background_follows_local_folder_links_but_never_to_a_share() {
        let folder = std::env::temp_dir().join(format!("houki-links-{}", std::process::id()));
        let (real, link) = (folder.join("real"), folder.join("Pictures"));
        std::fs::create_dir_all(real.join("wp")).unwrap();
        image::RgbImage::new(21, 13)
            .save(real.join("wp/sea.png"))
            .unwrap();
        let made = std::process::Command::new("cmd")
            .args(["/C", "mklink", "/J"])
            .args([&link, &real])
            .output()
            .unwrap();
        assert!(made.status.success());
        let picture = link.join("wp").join("sea.png");
        assert_eq!(
            wallpaper(picture.to_str().unwrap()).unwrap().dimensions(),
            (21, 13)
        );
        // Unlink first, so clearing the folder can't walk through the junction.
        std::fs::remove_dir(&link).unwrap();
        std::fs::remove_dir_all(&folder).unwrap();

        for refused in [
            r"\\server\art\x.png",
            r"\\?\UNC\server\art\x.png",
            r"\\.\pipe\x.png",
            r"C:x.png",
            r"\x.png",
        ] {
            assert!(local_parts(Path::new(refused)).is_none(), "{refused}");
        }
        let (root, names) = local_parts(Path::new(r"\\?\D:\a\..\b\x.png")).unwrap();
        assert_eq!(root, Path::new(r"D:\"));
        assert_eq!(names, ["b", "x.png"]);
    }

    #[test]
    fn scaling_keeps_the_shape_and_transparent_edges_clean() {
        let mut source = image::RgbaImage::new(72, 36);
        for (x, _, pixel) in source.enumerate_pixels_mut() {
            // Transparent black beside opaque white.
            *pixel = image::Rgba(if x < 36 { [255; 4] } else { [0; 4] });
        }
        let small = scaled(source, 36);
        assert_eq!((small.size(0).width.0, small.size(0).height.0), (36, 18));
        let bytes = small.as_bytes(0).expect("one frame");
        assert!(
            bytes
                .chunks(4)
                .filter(|p| p[3] > 0)
                .all(|p| p[0] > 240 && p[1] > 240),
            "no dark fringe"
        );
    }

    #[test]
    fn local_files_refuse_shares_and_relative_paths() {
        assert!(Source::file(r"\\host\share\cat.png").is_none());
        assert!(Source::file("//host/share/cat.png").is_none());
        assert!(Source::file("cat.png").is_none());
        assert!(Source::file("https://cdn.discordapp.com/x.png").is_none());
    }

    #[test]
    fn the_archive_is_found_beside_the_program_or_in_the_source_tree_for_builds() {
        let folder = std::env::temp_dir().join(format!("aaacord-emoji-{}", std::process::id()));
        std::fs::create_dir_all(&folder).expect("temp folder");
        // An installed program elsewhere never reads the source tree.
        assert_eq!(locate(&folder.join("houki.exe")), None);
        std::fs::write(folder.join(ARCHIVE), b"").expect("writes");
        assert_eq!(
            locate(&folder.join("houki.exe")),
            Some(folder.join(ARCHIVE))
        );
        let _ = std::fs::remove_dir_all(&folder);
        let own = std::env::current_exe().expect("test binary");
        assert!(locate(&own).is_some(), "development runs find {ARCHIVE}");
        assert!(twemoji_available(), "Twemoji archive decodes 🐾");
    }

    #[gpui::test]
    fn two_requests_share_one_decode(cx: &mut TestAppContext) {
        assert!(cx.update(|cx| emoji("🔥", cx)).is_none());
        assert!(cx.update(|cx| emoji("🔥", cx)).is_none());
        assert_eq!(cx.update(|cx| media(cx).0.borrow().decodes), 1);
        cx.run_until_parked();
        let ready = cx.update(|cx| emoji("🔥", cx)).expect("decoded");
        assert_eq!(ready.size(0).width.0, 36);
        // Something with no artwork is remembered and not retried.
        cx.update(|cx| emoji("x", cx));
        cx.run_until_parked();
        assert!(cx.update(|cx| emoji("x", cx)).is_none());
        assert_eq!(cx.update(|cx| media(cx).0.borrow().decodes), 2);
    }
}
