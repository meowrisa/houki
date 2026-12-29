//! One decoded, cover-fitted wallpaper, owned only by the main window.
//! A load is triggered by a file change or a substantial resize, never a paint.

use super::Shell;
use crate::{
    media,
    theme::{self, Sample},
};
use gpui::{AppContext as _, Context, RenderImage, Task, Window};
use std::sync::Arc;

type Size = (u32, u32);
pub(super) const LOAD_FAILED: &str = "Couldn’t load background";

fn viewport(window: &Window) -> Size {
    let size = window.viewport_size();
    let scale = window.scale_factor();
    (
        ((size.width.as_f32() * scale).round() as u32).clamp(1, 2560),
        ((size.height.as_f32() * scale).round() as u32).clamp(1, 1440),
    )
}

/// Keep the aspect ratio. The short side must still cover the viewport, unless
/// that would require upscaling or retaining more than a 2560 × 1440 texture.
fn cover((w, h): Size, (vw, vh): Size) -> Size {
    let (w, h) = (f64::from(w), f64::from(h));
    let scale = (f64::from(vw) / w)
        .max(f64::from(vh) / h)
        .min(1.)
        .min(2560. / w)
        .min(1440. / h);
    (
        (w * scale).round().max(1.) as u32,
        (h * scale).round().max(1.) as u32,
    )
}

struct Picture {
    image: Arc<RenderImage>,
    sample: Sample,
    source: Size,
    size: Size,
}

impl Picture {
    fn read(path: &str, viewport: Size) -> Option<Self> {
        let pixels = media::wallpaper(path)?;
        let sample = Sample::extract(&pixels);
        let source = pixels.dimensions();
        let size = cover(source, viewport);
        Some(Self {
            image: media::resized(pixels, size),
            sample,
            source,
            size,
        })
    }

    fn needs_resize(&self, viewport: Size) -> bool {
        let wanted = cover(self.source, viewport);
        let old = self.size.0.max(self.size.1);
        let new = wanted.0.max(wanted.1);
        // Hysteresis keeps a drag from starting a decode for each mouse move.
        new * 5 > old * 6 || new * 3 < old * 2
    }
}

pub(super) struct Wallpaper {
    // Allocation identity distinguishes even A -> B -> A while A is loading.
    path: Arc<str>,
    picture: Option<Picture>,
    // Dropping this cancels pending work on replacement, disable or close.
    loading: Option<Task<()>>,
}

impl Wallpaper {
    fn new(path: &str) -> Self {
        Self {
            path: path.into(),
            picture: None,
            loading: None,
        }
    }

    fn accepts(&self, request: &Arc<str>) -> bool {
        self.loading.is_some() && Arc::ptr_eq(&self.path, request)
    }
}

impl Shell {
    /// A probe for the offscreen examples and benchmark. No file access.
    pub fn wallpaper_size(&self) -> Option<(u32, u32)> {
        self.wallpaper.as_ref()?.picture.as_ref().map(|p| p.size)
    }

    pub(super) fn wallpaper_image(&self) -> Option<Arc<RenderImage>> {
        Some(self.wallpaper.as_ref()?.picture.as_ref()?.image.clone())
    }

    pub(super) fn sync_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let options = &self.store.read(cx).settings().background;
        let wanted = options.enabled.then_some(options.path.as_str());
        if self.wallpaper.as_ref().map(|w| w.path.as_ref()) == wanted {
            return;
        }
        let next = wanted.map(|path| Box::new(Wallpaper::new(path)));
        if self.status.read(cx).notice() == Some(LOAD_FAILED) {
            self.status.update(cx, |status, cx| status.clear_notice(cx));
        }
        if let Some(old) = self.wallpaper.take().and_then(|w| w.picture) {
            cx.drop_image(old.image, Some(window));
        }
        self.wallpaper = next;
        if let Some(wall) = &mut self.wallpaper {
            Self::request_picture(wall, window, cx);
        }
    }

    pub(super) fn resize_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(wall) = &mut self.wallpaper
            && wall.loading.is_none()
            && let Some(current) = &wall.picture
            && current.needs_resize(viewport(window))
        {
            Self::request_picture(wall, window, cx);
        }
    }

    /// Explicitly reselecting a file is also how to retry a corrected image.
    pub(super) fn reload_wallpaper(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(wall) = &mut self.wallpaper
            && wall.loading.is_none()
        {
            Self::request_picture(wall, window, cx);
        }
    }

    fn request_picture(wall: &mut Wallpaper, window: &mut Window, cx: &mut Context<Self>) {
        let path = wall.path.clone();
        let size = viewport(window);
        let task = cx.background_spawn(async move {
            let picture = Picture::read(&path, size);
            (path, picture)
        });
        wall.loading = Some(cx.spawn_in(window, async move |this, cx| {
            let (path, picture) = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.picture_ready(&path, picture, window, cx);
            });
        }));
    }

    fn picture_ready(
        &mut self,
        path: &Arc<str>,
        picture: Option<Picture>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(wall) = &mut self.wallpaper else {
            return;
        };
        if !wall.accepts(path) {
            return;
        }
        wall.loading = None;
        if let Some(old) = wall.picture.take() {
            cx.drop_image(old.image, Some(window));
        }
        let sample = picture.as_ref().map(|p| p.sample);
        wall.picture = picture;
        let settings = self.store.read(cx).settings().clone();
        theme::apply_picture(cx, &settings, sample);
        if sample.is_none() {
            // Leave the failure parked until an explicit file choice or toggle.
            self.tell(LOAD_FAILED, cx);
        } else {
            if self.status.read(cx).notice() == Some(LOAD_FAILED) {
                self.status.update(cx, |status, cx| status.clear_notice(cx));
            }
            // A resize while the worker was busy only needs the final size.
            self.resize_wallpaper(window, cx);
        }
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cover_keeps_shape_without_upscaling_and_caps_both_axes() {
        assert_eq!(cover((3840, 2160), (1920, 1080)), (1920, 1080));
        assert_eq!(cover((1920, 1080), (640, 720)), (1280, 720));
        assert_eq!(cover((3840, 2160), (3840, 2160)), (2560, 1440));
        assert_eq!(cover((2160, 3840), (1920, 1080)), (810, 1440));
        assert_eq!(cover((96, 64), (1024, 754)), (96, 64));
        assert_eq!(cover((12000, 1), (400, 900)), (2560, 1));
    }

    #[test]
    fn stale_completion_cannot_replace_a_reselected_file() {
        let first = Wallpaper::new("C:/wall.png").path;
        let mut current = Wallpaper::new("C:/wall.png");
        current.loading = Some(Task::ready(()));
        assert!(!current.accepts(&first));
        assert!(current.accepts(&current.path.clone()));
        current.loading = None;
        assert!(!current.accepts(&current.path));
    }
}
