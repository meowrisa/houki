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
    let mut bytes = picture.bgra().to_vec();
    for pixel in bytes.as_chunks_mut::<4>().0 {
        pixel[3] = 255;
    }
    // `RenderImage` holds BGRA already, so no channel swap.
    let buffer = image::RgbaImage::from_raw(picture.width, picture.height, bytes)?;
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
    /// The picture on the graphics card and what it was made from.
    shown: Option<(Arc<[u8]>, Arc<RenderImage>)>,
    visible: bool,
    window: WindowId,
    visibility: Option<Subscription>,
    uploads: u64,
}

impl PictureView {
    /// `name` is what a screen reader calls the picture.
    pub fn new(name: impl Into<SharedString>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.on_release(|this: &mut Self, cx| {
            if let Some((_, image)) = this.shown.take() {
                cx.drop_image(image, None);
            }
        })
        .detach();
        let mut view = Self {
            name: name.into(),
            next: None,
            shown: None,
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
        if blanked && let Some((_, image)) = self.shown.take() {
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
        self.shown.as_ref().map(|(_, image)| image)
    }

    /// Brings the image up to date with the newest picture, releasing the replaced one.
    fn refresh(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(picture) = &self.next else {
            if let Some((_, old)) = self.shown.take() {
                cx.drop_image(old, Some(window));
            }
            return;
        };
        if self
            .shown
            .as_ref()
            .is_some_and(|(pixels, _)| Arc::ptr_eq(pixels, picture.bgra()))
        {
            return;
        }
        let Some(image) = render_image(picture) else {
            return;
        };
        self.uploads += 1;
        if let Some((_, old)) = self.shown.replace((picture.bgra().clone(), image)) {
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
        let image = self.shown.as_ref().map(|(_, image)| image.clone());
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
    fn alpha_is_ignored() {
        let picture = Picture::new(1, 1, vec![1, 2, 3, 0]).expect("one pixel");
        let image = render_image(&picture).expect("image");
        assert_eq!(image.as_bytes(0), Some(&[1u8, 2, 3, 255][..]));
    }
}
