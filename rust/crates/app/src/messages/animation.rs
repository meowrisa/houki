//! Animated `.gif` pictures, with the limits of `MessageMedia.DecodeGif`. A view moves
//! only while it is drawn in an active window: each frame that is painted books the next
//! one, so nothing ticks for a picture that nobody sees.

use super::inline::FAILED;
use crate::video::{Loaded, Loader, Location};
use gpui::{
    App, AppContext as _, Bounds, Context, Corners, Global, IntoElement, ParentElement as _,
    Pixels, Render, RenderImage, Styled as _, Subscription, Task, Window, canvas, div, point,
    prelude::FluentBuilder as _, px, size,
};
use image::AnimationDecoder as _;
use std::{io::Cursor, sync::Arc, time::Duration};

const MAX_FRAMES: usize = 300;
const MAX_SIDE: u32 = 12_000;
const MAX_PIXELS: u64 = 32_000_000;
const EDGE: u32 = 1280;
const MAX_DECODED: usize = 96 * 1024 * 1024;
/// Emoji are asked for at this size, and [`MAX_FRAMES`] of them fit in the bytes.
const EMOJI_EDGE: u32 = 64;
const EMOJI_DECODED: usize = 5 * 1024 * 1024;
/// A local GIF file; a downloaded one is limited by the loader.
const MAX_LOCAL: u64 = 8 * 1024 * 1024;
/// Decoded animations kept, by count and bytes.
const CACHED: usize = 16;
const CACHED_BYTES: usize = 48 * 1024 * 1024;

/// Every frame composited onto the canvas, or the one picture of a still file.
pub(crate) struct Animation {
    pub image: Arc<RenderImage>,
    pub delays: Vec<Duration>,
    bytes: usize,
}

impl Animation {
    pub fn still(image: Arc<RenderImage>) -> Self {
        let size = image.size(0);
        let bytes = size.width.0.max(0) as usize * size.height.0.max(0) as usize * 4;
        Self {
            image,
            delays: Vec::new(),
            bytes,
        }
    }

    pub fn frames(&self) -> usize {
        self.image.frame_count()
    }
}

/// A delay of 10 ms or less means "unset" and is shown as browsers do.
fn delay(milliseconds: u32) -> Duration {
    Duration::from_millis(u64::from(if milliseconds <= 10 {
        100
    } else {
        milliseconds.clamp(20, 1000)
    }))
}

/// `None` for anything that is not an animation within the limits: the still picture is
/// then decoded the usual way.
pub(crate) fn decode(bytes: &[u8]) -> Option<Animation> {
    decode_within(bytes, EDGE, MAX_DECODED)
}

/// Every frame of an animated emoji, each of which knows how long it shows.
pub(crate) fn decode_emoji(bytes: &[u8]) -> Option<Arc<RenderImage>> {
    Some(decode_within(bytes, EMOJI_EDGE, EMOJI_DECODED)?.image)
}

fn decode_within(bytes: &[u8], edge: u32, max_decoded: usize) -> Option<Animation> {
    if !(bytes.starts_with(b"GIF89a") || bytes.starts_with(b"GIF87a")) {
        return None;
    }
    let mut decoder = image::codecs::gif::GifDecoder::new(Cursor::new(bytes)).ok()?;
    let (width, height) = image::ImageDecoder::dimensions(&decoder);
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return None;
    }
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(width);
    limits.max_image_height = Some(height);
    limits.max_alloc = Some(MAX_PIXELS * 6);
    image::ImageDecoder::set_limits(&mut decoder, limits).ok()?;
    let mut frames = Vec::new();
    let mut delays = Vec::new();
    let mut total = 0;
    for frame in decoder.into_frames().take(MAX_FRAMES) {
        let frame = frame.ok()?;
        let (numerator, denominator) = frame.delay().numer_denom_ms();
        let shown = delay(numerator / denominator.max(1));
        let mut picture = frame.into_buffer();
        let longest = picture.width().max(picture.height());
        if longest > edge {
            let fit =
                |side: u32| (u64::from(side) * u64::from(edge) / u64::from(longest)).max(1) as u32;
            picture =
                image::imageops::thumbnail(&picture, fit(picture.width()), fit(picture.height()));
        }
        total += picture.as_raw().len();
        if total > max_decoded {
            return None;
        }
        for pixel in picture.pixels_mut() {
            pixel.0.swap(0, 2);
        }
        let shown_for = image::Delay::from_saturating_duration(shown);
        frames.push(image::Frame::from_parts(picture, 0, 0, shown_for));
        delays.push(shown);
    }
    if frames.len() <= 1 {
        return None;
    }
    Some(Animation {
        image: Arc::new(RenderImage::new(frames)),
        delays,
        bytes: total,
    })
}

/// Where a GIF comes from.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct Origin(pub Location);

#[derive(Default)]
struct Cache {
    /// Oldest first.
    entries: Vec<(Origin, Arc<Animation>)>,
}

impl Global for Cache {}

impl Cache {
    fn get(&mut self, origin: &Origin) -> Option<Arc<Animation>> {
        let at = self.entries.iter().position(|(key, _)| key == origin)?;
        let entry = self.entries.remove(at);
        let found = entry.1.clone();
        self.entries.push(entry);
        Some(found)
    }

    /// Returns what was pushed out.
    fn insert(&mut self, origin: Origin, animation: Arc<Animation>) -> Vec<Arc<Animation>> {
        self.entries.retain(|(key, _)| *key != origin);
        self.entries.push((origin, animation));
        let mut dropped = Vec::new();
        while self.entries.len() > 1
            && (self.entries.len() > CACHED
                || self.entries.iter().map(|(_, a)| a.bytes).sum::<usize>() > CACHED_BYTES)
        {
            dropped.push(self.entries.remove(0).1);
        }
        dropped
    }
}

/// The picture of an animation already decoded, for the viewer.
pub(crate) fn cached(origin: &Origin, cx: &mut App) -> Option<Arc<RenderImage>> {
    cx.default_global::<Cache>()
        .get(origin)
        .map(|animation| animation.image.clone())
}

fn keep(origin: Origin, animation: Arc<Animation>, cx: &mut App) {
    let dropped = cx.default_global::<Cache>().insert(origin, animation);
    // Frees the frames on the graphics card too; one still on screen is sent again.
    for animation in dropped {
        cx.drop_image(animation.image.clone(), None);
    }
}

/// Fetches or reads the file and decodes it away from the UI thread. A still picture
/// comes back as one frame.
fn load(origin: &Origin, loader: &Loader, cx: &mut App) -> Task<Option<Animation>> {
    match &origin.0 {
        Location::Local(path) => {
            let path = path.clone();
            cx.background_spawn(async move {
                if !crate::video::openable(&path)
                    || std::fs::metadata(&path).ok()?.len() > MAX_LOCAL
                {
                    return None;
                }
                let bytes = std::fs::read(&path).ok()?;
                decode(&bytes).or_else(|| {
                    let picture = crate::video::decode(&bytes, EDGE)?;
                    Some(Animation::still(crate::art::from_rgba(picture)))
                })
            })
        }
        Location::Remote(address) => {
            let Some(loader) = loader else {
                return Task::ready(None);
            };
            // Dropping this task drops the download.
            let download = loader.picture(address, cx);
            cx.spawn(async move |cx| {
                let Loaded { image, original } = download.await?;
                let Some(bytes) = original else {
                    return Some(Animation::still(image));
                };
                Some(
                    cx.background_executor()
                        .spawn(async move { decode(&bytes) })
                        .await
                        .unwrap_or_else(|| Animation::still(image)),
                )
            })
        }
        Location::Missing => Task::ready(None),
    }
}

pub(crate) struct GifView {
    origin: Origin,
    loader: Loader,
    animation: Option<Arc<Animation>>,
    failed: bool,
    index: usize,
    /// The next frame, booked by the paint of this one.
    timer: Option<Task<()>>,
    loading: Option<Task<()>>,
    _activation: Subscription,
}

impl GifView {
    pub fn new(
        origin: Origin,
        loader: Loader,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            if window.is_window_active() {
                cx.notify();
            } else {
                this.timer = None;
            }
        });
        let mut view = Self {
            origin,
            loader,
            animation: None,
            failed: false,
            index: 0,
            timer: None,
            loading: None,
            _activation: activation,
        };
        view.start(cx);
        view
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.failed = false;
        if let Some(found) = cx.default_global::<Cache>().get(&self.origin) {
            self.animation = Some(found);
            return;
        }
        let task = load(&self.origin, &self.loader, cx);
        self.loading = Some(cx.spawn(async move |this, cx| {
            let animation = task.await.map(Arc::new);
            let _ = this.update(cx, |this, cx| {
                this.loading = None;
                this.failed = animation.is_none();
                if let Some(animation) = &animation {
                    keep(this.origin.clone(), animation.clone(), cx);
                }
                this.animation = animation;
                cx.notify();
            });
        }));
    }

    pub fn retry(&mut self, cx: &mut Context<Self>) {
        if self.failed {
            self.start(cx);
            cx.notify();
        }
    }

    pub fn is_ready(&self) -> bool {
        self.animation.is_some()
    }

    pub fn has_failed(&self) -> bool {
        self.failed
    }

    #[cfg(test)]
    pub fn frame(&self) -> usize {
        self.index
    }

    #[cfg(test)]
    pub fn is_ticking(&self) -> bool {
        self.timer.is_some()
    }

    fn painted(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(animation) = &self.animation else {
            return;
        };
        if self.timer.is_some()
            || animation.frames() < 2
            || !window.is_window_active()
            || !window.is_visible()
        {
            return;
        }
        let wait = animation.delays[self.index % animation.delays.len()];
        self.timer = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(wait).await;
            let _ = this.update(cx, |this, cx| {
                this.timer = None;
                if let Some(animation) = &this.animation {
                    this.index = (this.index + 1) % animation.frames();
                    cx.notify();
                }
            });
        }));
    }
}

/// The largest rectangle of the picture's shape inside `bounds`, never larger than it.
fn contain(bounds: Bounds<Pixels>, image: &RenderImage) -> Bounds<Pixels> {
    let natural = image.size(0);
    let (width, height) = (natural.width.0 as f32, natural.height.0 as f32);
    if width <= 0. || height <= 0. {
        return bounds;
    }
    let scale = (bounds.size.width.as_f32() / width)
        .min(bounds.size.height.as_f32() / height)
        .min(1.);
    let fitted = size(px(width * scale), px(height * scale));
    Bounds::new(
        point(
            bounds.origin.x + (bounds.size.width - fitted.width) / 2.,
            bounds.origin.y + (bounds.size.height - fitted.height) / 2.,
        ),
        fitted,
    )
}

impl Render for GifView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let view = cx.entity();
        let frame = self.animation.clone();
        let index = self.index;
        let failed = self.failed;
        div()
            .size_full()
            .when(frame.is_none() && !failed, |this| {
                this.child(super::inline::notice("Loading image…", cx))
            })
            .when(failed, |this| this.child(super::inline::notice(FAILED, cx)))
            .when_some(frame, |this, animation| {
                this.child(
                    canvas(
                        |_, _, _| {},
                        move |bounds, (), window, cx| {
                            if !window.content_mask().bounds.intersects(&bounds) {
                                return;
                            }
                            let _ = window.paint_image(
                                bounds,
                                contain(bounds, &animation.image),
                                Corners::all(px(4.)),
                                animation.image.clone(),
                                index.min(animation.frames() - 1),
                                false,
                            );
                            view.update(cx, |view, cx| view.painted(window, cx));
                        },
                    )
                    .size_full(),
                )
            })
    }
}

#[cfg(test)]
pub(crate) fn test_gif(frames: &[u16]) -> Vec<u8> {
    let mut bytes = Vec::new();
    {
        let mut encoder = image::codecs::gif::GifEncoder::new(&mut bytes);
        for (at, milliseconds) in frames.iter().enumerate() {
            let shade = (at * 90 % 256) as u8;
            let picture = image::RgbaImage::from_pixel(32, 16, image::Rgba([shade, 80, 160, 255]));
            let delay = image::Delay::from_numer_denom_ms(u32::from(*milliseconds), 1);
            encoder
                .encode_frame(image::Frame::from_parts(picture, 0, 0, delay))
                .expect("encodes");
        }
    }
    bytes
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frames_and_delays_follow_the_limits() {
        let animation = decode(&test_gif(&[0, 40, 5000])).expect("animated");
        assert_eq!(animation.frames(), 3);
        assert_eq!(animation.delays, [100, 40, 1000].map(Duration::from_millis));
        // Blue first, in the drawing order.
        assert_eq!(
            &animation.image.as_bytes(0).expect("a frame")[..4],
            [160, 80, 0, 255]
        );
        assert!(decode(&test_gif(&[40])).is_none(), "a still picture");
        assert!(decode(b"GIF89a but not one").is_none());
        assert_eq!(
            decode(&test_gif(&[20; 320])).expect("animated").frames(),
            300
        );
    }

    #[test]
    fn the_cache_holds_a_bounded_number_of_bytes() {
        let big = || {
            let mut one = Animation::still(crate::art::from_rgba(image::RgbaImage::new(1, 1)));
            one.bytes = CACHED_BYTES / 3;
            Arc::new(one)
        };
        let origin = |n: u32| Origin(Location::Remote(n.to_string().into()));
        let mut cache = Cache::default();
        for n in 0..3 {
            assert!(cache.insert(origin(n), big()).is_empty());
        }
        assert!(cache.get(&origin(0)).is_some());
        assert_eq!(cache.insert(origin(3), big()).len(), 1);
        assert!(cache.get(&origin(1)).is_none(), "the oldest went");
        assert!(cache.get(&origin(0)).is_some());
    }
}
