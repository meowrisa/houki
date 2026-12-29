//! Plain QR matrix data and pixel-sharp rendering (integer device-pixel modules, no smoothing).

use crate::{art, theme::theme};
use gpui::{
    App, ImageSource, IntoElement, ParentElement as _, Pixels, RenderImage, Styled as _, div, img,
    px, white,
};
use std::sync::Arc;

/// Quiet zone width in modules around the QR code (ISO/IEC 18004 recommends 4).
pub const QUIET_ZONE: usize = 4;

/// A plain square boolean matrix representing a QR code (`true` = dark/black module).
///
/// The shell maps `aaacord_net::qr::QrMatrix` directly into this struct so views
/// stays decoupled from `aaacord-net`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct QrGrid {
    pub size: usize,
    pub modules: Vec<bool>,
}

impl QrGrid {
    /// Creates a validated QR grid. Returns `None` if `size == 0` or `modules.len() != size * size`.
    pub fn new(size: usize, modules: Vec<bool>) -> Option<Self> {
        if size == 0 || size.checked_mul(size)? != modules.len() {
            return None;
        }
        Some(Self { size, modules })
    }

    /// Returns whether the module at `(x, y)` is dark. Out-of-bounds coordinates are light.
    pub fn is_dark(&self, x: usize, y: usize) -> bool {
        if x >= self.size || y >= self.size {
            return false;
        }
        self.modules
            .get(y.saturating_mul(self.size).saturating_add(x))
            .copied()
            .unwrap_or(false)
    }

    /// Side length in modules including the 4-module quiet zone on both sides.
    pub fn total_modules(&self) -> usize {
        self.size.saturating_add(QUIET_ZONE * 2)
    }
}

/// Lifecycle stage for QR remote-auth sign-in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum QrStage {
    /// Initial state before the user clicks **Show QR code**.
    /// No connection has been initiated.
    Idle,
    /// User explicitly requested QR sign-in; waiting for fingerprint/matrix.
    Connecting,
    /// Matrix is ready to scan with the Discord mobile app.
    WaitingForScan,
    /// Phone scanned the QR code; awaiting user approval.
    Scanned { username: String },
    /// User approved on phone; finishing sign-in.
    Approved,
    /// QR code expired; user can refresh.
    Expired { detail: String },
    /// Sign-in was canceled from the phone or locally.
    Canceled { detail: String },
    /// Sign-in failed (e.g. network error, challenge, or cooldown).
    Failed { detail: String },
}

impl QrStage {
    /// Default user-facing status text for this stage.
    pub fn default_message(&self) -> String {
        match self {
            QrStage::Idle => "Use the Discord app on your phone to sign in.".into(),
            QrStage::Connecting => "Starting QR sign-in…".into(),
            QrStage::WaitingForScan => "Scan with the Discord mobile app.".into(),
            QrStage::Scanned { username } => {
                if username.is_empty() {
                    "Scanned. Approve on your phone.".into()
                } else {
                    format!("Scanned as @{username}. Approve on your phone.")
                }
            }
            QrStage::Approved => "Approved. Finishing sign-in…".into(),
            QrStage::Expired { detail } => {
                if detail.is_empty() {
                    "QR code expired.".into()
                } else {
                    detail.clone()
                }
            }
            QrStage::Canceled { detail } => {
                if detail.is_empty() {
                    "Sign-in canceled.".into()
                } else {
                    detail.clone()
                }
            }
            QrStage::Failed { detail } => {
                if detail.is_empty() {
                    "QR sign-in could not start.".into()
                } else {
                    detail.clone()
                }
            }
        }
    }

    /// Semantic status tone for this stage.
    pub fn tone(&self) -> super::StatusTone {
        match self {
            QrStage::Idle | QrStage::WaitingForScan => super::StatusTone::Neutral,
            QrStage::Connecting | QrStage::Scanned { .. } => super::StatusTone::Progress,
            QrStage::Approved => super::StatusTone::Good,
            QrStage::Expired { .. } | QrStage::Canceled { .. } | QrStage::Failed { .. } => {
                super::StatusTone::Error
            }
        }
    }

    /// Whether the user has started (or attempted) a QR session.
    pub fn is_started(&self) -> bool {
        !matches!(self, QrStage::Idle)
    }

    /// Whether the QR session is currently active (connecting, waiting, scanned, or approved).
    pub fn is_active(&self) -> bool {
        matches!(
            self,
            QrStage::Connecting
                | QrStage::WaitingForScan
                | QrStage::Scanned { .. }
                | QrStage::Approved
        )
    }

    /// Label for the QR action button.
    pub fn button_label(&self) -> &'static str {
        if self.is_started() {
            "Refresh QR code"
        } else {
            "Show QR code"
        }
    }
}

/// Computes an integer device-pixel module size so the rendered QR image aligns cleanly to
/// physical pixels with no blurry resampling at 96, 120, 144, or 192 DPI.
pub fn integer_module_px(grid: &QrGrid, target_logical: f32, scale_factor: f32) -> u32 {
    let total = grid.total_modules().max(1) as f32;
    let scale = if scale_factor.is_finite() && scale_factor > 0. {
        scale_factor
    } else {
        1.0
    };
    let desired_device = target_logical.max(45.) * scale;
    (desired_device / total).floor().max(1.0) as u32
}

/// Builds a crisp black-on-white RGBA buffer for `grid` with a 4-module quiet zone.
/// Each QR module occupies exactly `module_px × module_px` pixels.
pub fn rasterize_qr(grid: &QrGrid, module_px: u32) -> image::RgbaImage {
    let module_px = module_px.max(1);
    let total = grid.total_modules() as u32;
    let side = total.saturating_mul(module_px);
    let white_px = image::Rgba([255, 255, 255, 255]);
    let black_px = image::Rgba([0, 0, 0, 255]);
    let mut buffer = image::RgbaImage::from_pixel(side, side, white_px);
    for my in 0..grid.size {
        for mx in 0..grid.size {
            if !grid.is_dark(mx, my) {
                continue;
            }
            let x0 = ((mx + QUIET_ZONE) as u32).saturating_mul(module_px);
            let y0 = ((my + QUIET_ZONE) as u32).saturating_mul(module_px);
            for dy in 0..module_px {
                for dx in 0..module_px {
                    buffer.put_pixel(x0 + dx, y0 + dy, black_px);
                }
            }
        }
    }
    buffer
}

/// Caches the rendered `RenderImage` for a single QR view so frames do not re-rasterize.
#[derive(Default)]
pub struct QrImageCache {
    grid: Option<QrGrid>,
    module_px: u32,
    image: Option<Arc<RenderImage>>,
}

impl QrImageCache {
    pub fn clear(&mut self) {
        self.grid = None;
        self.module_px = 0;
        self.image = None;
    }

    pub fn image_for(&mut self, grid: &QrGrid, module_px: u32) -> Arc<RenderImage> {
        let module_px = module_px.max(1);
        if self.module_px == module_px
            && self.grid.as_ref() == Some(grid)
            && let Some(image) = &self.image
        {
            return image.clone();
        }
        let image = art::from_rgba(rasterize_qr(grid, module_px));
        self.grid = Some(grid.clone());
        self.module_px = module_px;
        self.image = Some(image.clone());
        image
    }
}

/// Renders the plain white 1 px bordered QR plate containing the pixel-sharp QR image.
/// Never tints or inverts the QR code in dark mode.
pub fn qr_plate(image: Arc<RenderImage>, logical_size: Pixels, cx: &App) -> impl IntoElement {
    let c = theme(cx).colors;
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .bg(white())
        .border_1()
        .border_color(c.line)
        .rounded(px(2.))
        .p(px(6.))
        .child(img(ImageSource::Render(image)).size(logical_size))
}

/// Renders the empty white QR plate slot with fixed size while connecting or waiting.
pub fn qr_empty_plate(logical_size: Pixels, cx: &App) -> impl IntoElement {
    let c = theme(cx).colors;
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .bg(white())
        .border_1()
        .border_color(c.line)
        .rounded(px(2.))
        .p(px(6.))
        .child(div().size(logical_size))
}

/// Builds a deterministic synthetic Version 5 (37×37) QR-shaped grid for offline tests and shots.
/// Contains real finder patterns, timing patterns, and the (30, 30) alignment pattern so renders
/// match the visual density of a real Discord remote-auth QR code without any network or secret.
pub fn synthetic_qr_grid(seed: u64) -> QrGrid {
    const SIZE: usize = 37;
    let mut modules = vec![false; SIZE * SIZE];
    let set = |m: &mut [bool], x: usize, y: usize, dark: bool| {
        if x < SIZE && y < SIZE {
            m[y * SIZE + x] = dark;
        }
    };
    let finder = |m: &mut [bool], ox: usize, oy: usize| {
        for y in 0..7 {
            for x in 0..7 {
                let outer = x == 0 || x == 6 || y == 0 || y == 6;
                let inner = (2..=4).contains(&x) && (2..=4).contains(&y);
                set(m, ox + x, oy + y, outer || inner);
            }
        }
    };
    finder(&mut modules, 0, 0);
    finder(&mut modules, SIZE - 7, 0);
    finder(&mut modules, 0, SIZE - 7);

    // Alignment pattern for Version 5 at (30, 30)
    for dy in -2isize..=2 {
        for dx in -2isize..=2 {
            let dark = dx.abs() == 2 || dy.abs() == 2 || (dx == 0 && dy == 0);
            set(&mut modules, (30 + dx) as usize, (30 + dy) as usize, dark);
        }
    }
    // Timing patterns
    for i in 8..(SIZE - 8) {
        let dark = i % 2 == 0;
        set(&mut modules, i, 6, dark);
        set(&mut modules, 6, i, dark);
    }
    // Dark module
    set(&mut modules, 8, SIZE - 8, true);

    // Deterministic data modules in the remaining area
    let mut state = seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
    for y in 0..SIZE {
        for x in 0..SIZE {
            let in_finder =
                (x < 8 && y < 8) || (x >= SIZE - 8 && y < 8) || (x < 8 && y >= SIZE - 8);
            let in_align = (28..=32).contains(&x) && (28..=32).contains(&y);
            let in_timing = x == 6 || y == 6;
            if in_finder || in_align || in_timing {
                continue;
            }
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            set(&mut modules, x, y, (state & 1) == 1);
        }
    }
    QrGrid {
        size: SIZE,
        modules,
    }
}
