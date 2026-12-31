//! A stream of [`Picture`]s on screen: newest only, fitted, with the replaced GPU image
//! released. The pixels are turned into an image only when the view is actually drawn, so
//! pictures that arrive faster than the display, or for a hidden window, cost nothing.

use aaacord_types::media::Picture;
use gpui::{
    Bounds, Context, Corners, InteractiveElement as _, IntoElement, ParentElement as _, Pixels,
    Render, RenderImage, Role, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, WindowId, canvas, div, point, px, size,
};
use std::sync::Arc;

/// Copies a picture into the form GPUI draws. Like the C# `Bgr32` bitmaps, alpha is
/// ignored: a decoder that leaves it at zero must not give an invisible picture.
pub(crate) fn render_image(picture: &Picture) -> Option<Arc<RenderImage>> {
    thinned(picture, 1)
}

/// [`render_image`] with only every `step`th pixel each way. A picture drawn small has
/// most of its pixels skipped on the graphics card anyway; this skips copying them there.
fn thinned(picture: &Picture, step: usize) -> Option<Arc<RenderImage>> {
    let (mut width, mut height) = (picture.width, picture.height);
    let mut bytes = if step <= 1 {
        picture.bgra().to_vec()
    } else {
        let row = width as usize * 4;
        let step_u32 = u32::try_from(step).ok()?;
        width = width.div_ceil(step_u32);
        height = height.div_ceil(step_u32);
        let mut bytes = Vec::with_capacity(width as usize * height as usize * 4);
        for line in picture.bgra().chunks_exact(row).step_by(step) {
            for pixel in line.as_chunks::<4>().0.iter().step_by(step) {
                bytes.extend_from_slice(pixel);
            }
        }
        bytes
    };
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    // `RenderImage` holds BGRA already, so no channel swap.
    let buffer = image::RgbaImage::from_raw(width, height, bytes)?;
    Some(Arc::new(RenderImage::new(vec![image::Frame::new(buffer)])))
}

/// The largest centred rectangle of the picture's shape inside `area`.
pub(crate) fn contain(area: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    fit(area, width, height, false)
}

/// The smallest centred rectangle of the picture's shape covering `area`.
pub(crate) fn cover(area: Bounds<Pixels>, width: u32, height: u32) -> Bounds<Pixels> {
    fit(area, width, height, true)
}

fn fit(area: Bounds<Pixels>, width: u32, height: u32, covering: bool) -> Bounds<Pixels> {
    if width == 0 || height == 0 {
        return area;
    }
    let across = area.size.width.as_f32() / width as f32;
    let down = area.size.height.as_f32() / height as f32;
    let scale = if covering {
        across.max(down)
    } else {
        across.min(down)
    };
    let fitted = size(px(width as f32 * scale), px(height as f32 * scale));
    Bounds::new(
        point(
            area.origin.x + (area.size.width - fitted.width) / 2.,
            area.origin.y + (area.size.height - fitted.height) / 2.,
        ),
        fitted,
    )
}

/// Draws the newest of the pictures given to [`PictureView::set`], filling its parent.
pub struct PictureView {
    name: SharedString,
    next: Option<Picture>,
    /// The picture on the graphics card, what it was made from and its [`thinned`] step.
    shown: Option<(Arc<[u8]>, Arc<RenderImage>, usize)>,
    /// How tall the view is on screen, in device pixels, when it is drawn small.
    small: Option<u32>,
    visible: bool,
    window: WindowId,
    visibility: Option<Subscription>,
    uploads: u64,
}

impl PictureView {
    /// `name` is what a screen reader calls the picture.
    pub fn new(name: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this: &mut Self, cx| {
            if let Some((_, image, _)) = this.shown.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut view = Self {
            name: name.into(),
            next: None,
            shown: None,
            small: None,
            visible: true,
            window: window.window_handle().window_id(),
            visibility: None,
            uploads: 0,
        };
        view.watch(window, cx);
        view
    }

    fn watch(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.window = window.window_handle().window_id();
        self.visible = window.is_visible();
        let weak = cx.weak_entity();
        self.visibility = Some(window.observe_window_visibility(move |visibility, _, cx| {
            let _ = weak.update(cx, |this, cx| {
                this.visible = visibility.is_visible();
                if this.visible {
                    cx.notify();
                }
            });
        }));
    }

    /// Replaces the picture; `None` blanks the view and releases the image at once.
    pub fn set(&mut self, picture: Option<Picture>, cx: &mut Context<Self>) {
        let same = match (&self.next, &picture) {
            (Some(a), Some(b)) => Arc::ptr_eq(a.bgra(), b.bgra()),
            (None, None) => true,
            _ => false,
        };
        if same {
            return;
        }
        let blanked = picture.is_none();
        self.next = picture;
        if blanked && let Some((_, image, _)) = self.shown.take() {
            cx.drop_image(image, None);
        }
        if self.visible || blanked {
            cx.notify();
        }
    }

    pub fn set_name(&mut self, name: impl Into<SharedString>, cx: &mut Context<Self>) {
        let name = name.into();
        if name != self.name {
            self.name = name;
            cx.notify();
        }
    }

    /// Says how tall the view will be drawn, in device pixels, so that a small one costs
    /// less. `None` keeps every pixel. Takes effect with the next draw.
    pub(crate) fn draw_small(&mut self, height: Option<u32>) {
        self.small = height;
    }

    /// Leaves at least two pixels for each one on screen.
    fn step(&self, picture: &Picture) -> usize {
        self.small
            .map_or(1, |h| (picture.height / (h.max(1) * 2)).max(1) as usize)
    }

    /// The newest picture's size in pixels.
    pub fn picture_size(&self) -> Option<(u32, u32)> {
        self.next.as_ref().map(|p| (p.width, p.height))
    }

    /// How many pictures have been sent to the graphics card.
    pub fn uploads(&self) -> u64 {
        self.uploads
    }

    #[cfg(test)]
    pub(crate) fn image(&self) -> Option<&Arc<RenderImage>> {
        self.shown.as_ref().map(|(_, image, _)| image)
    }

    /// Brings the image up to date with the newest picture, releasing the replaced one.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picture) = &self.next else {
            if let Some((_, old, _)) = self.shown.take() {
                cx.drop_image(old, Some(window));
            }
            return;
        };
        let step = self.step(picture);
        if self
            .shown
            .as_ref()
            .is_some_and(|(pixels, _, had)| Arc::ptr_eq(pixels, picture.bgra()) && *had == step)
        {
            return;
        }
        let Some(image) = thinned(picture, step) else {
            return;
        };
        self.uploads += 1;
        let next = (picture.bgra().clone(), image, step);
        if let Some((_, old, _)) = self.shown.replace(next) {
            cx.drop_image(old, Some(window));
        }
    }
}

impl Render for PictureView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // A docked or popped-out view has moved to another window.
        if self.window != window.window_handle().window_id() {
            self.watch(window, cx);
        }
        self.refresh(window, cx);
        let image = self.shown.as_ref().map(|(_, image, _)| image.clone());
        let label: SharedString = match self.picture_size() {
            Some((w, h)) => format!("{}, {w} by {h}", self.name).into(),
            None => format!("{}, no picture", self.name).into(),
        };
        div()
            .id("picture")
            .role(Role::Image)
            .aria_label(label)
            .size_full()
            .child(
                canvas(
                    |_, _, _| {},
                    move |bounds, (), window, _| {
                        if let Some(image) = image {
                            let size = image.size(0);
                            let target = contain(
                                bounds,
                                size.width.0.max(0) as u32,
                                size.height.0.max(0) as u32,
                            );
                            let _ = window.paint_image(
                                bounds,
                                target,
                                Corners::default(),
                                image,
                                0,
                                false,
                            );
                        }
                    },
                )
                .size_full(),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pictures_keep_their_shape() {
        let area = Bounds::new(point(px(0.), px(0.)), size(px(200.), px(100.)));
        let tall = contain(area, 100, 200);
        assert_eq!(tall.size, size(px(50.), px(100.)));
        assert_eq!(tall.origin, point(px(75.), px(0.)));
        let wide = cover(area, 100, 200);
        assert_eq!(wide.size, size(px(200.), px(400.)));
        assert_eq!(wide.origin, point(px(0.), px(-150.)));
        assert_eq!(contain(area, 0, 5), area);
    }

    #[test]
    fn a_small_picture_keeps_every_nth_pixel() {
        // Five by three, each pixel its own column and row.
        let bytes: Vec<u8> = (0..15u8).flat_map(|n| [n % 5, n / 5, 9, 0]).collect();
        let picture = Picture::new(5, 3, bytes).expect("fifteen pixels");
        let image = thinned(&picture, 2).expect("image");
        assert_eq!((image.size(0).width.0, image.size(0).height.0), (3, 2));
        let kept: Vec<[u8; 4]> = image.as_bytes(0).unwrap().as_chunks::<4>().0.to_vec();
        let want = [[0, 0], [2, 0], [4, 0], [0, 2], [2, 2], [4, 2]];
        assert_eq!(kept, want.map(|[x, y]| [x, y, 9, 255]));
    }

    #[test]
    fn alpha_is_ignored() {
        let picture = Picture::new(1, 1, vec![1, 2, 3, 0]).expect("one pixel");
        let image = render_image(&picture).expect("image");
        assert_eq!(image.as_bytes(0), Some(&[1u8, 2, 3, 255][..]));
    }
}
