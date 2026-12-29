//! One GDI still for the picker. Never run by tests.

use super::super::Still;
use super::super::rules::surface_ok;
use super::sources::{Dpi, hwnd, monitor_rect};
use aaacord_types::media::{CaptureKind, CaptureSource};
use windows::Win32::Foundation::RECT;
use windows::Win32::Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, BITMAPINFOHEADER, BitBlt, CAPTUREBLT, CreateCompatibleDC, CreateDIBSection,
    DIB_RGB_COLORS, DeleteDC, DeleteObject, GdiFlush, GetDC, HBITMAP, HDC, HGDIOBJ, ReleaseDC,
    SRCCOPY, SelectObject,
};
use windows::Win32::Storage::Xps::{PRINT_WINDOW_FLAGS, PrintWindow};
use windows::Win32::UI::WindowsAndMessaging::{
    GetWindowRect, IsHungAppWindow, IsIconic, IsWindowVisible, PW_RENDERFULLCONTENT,
};

const MAX_SIDE: i32 = 8000;

/// A memory device context with a top-down 32-bit bitmap selected into it.
struct Canvas {
    dc: HDC,
    bitmap: HBITMAP,
    previous: HGDIOBJ,
    bits: *const u8,
    width: usize,
    height: usize,
}

impl Canvas {
    fn new(width: i32, height: i32) -> Option<Self> {
        if !(1..=MAX_SIDE).contains(&width)
            || !(1..=MAX_SIDE).contains(&height)
            || !surface_ok(width as u32, height as u32)
        {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: every object created here is released in Drop or on the failure path.
        unsafe {
            let dc = CreateCompatibleDC(None);
            if dc.is_invalid() {
                return None;
            }
            let mut bits = std::ptr::null_mut();
            let Ok(bitmap) = CreateDIBSection(Some(dc), &info, DIB_RGB_COLORS, &mut bits, None, 0)
            else {
                let _ = DeleteDC(dc);
                return None;
            };
            let previous = SelectObject(dc, bitmap.into());
            let canvas = Self {
                dc,
                bitmap,
                previous,
                bits: bits.cast_const().cast(),
                width: width as usize,
                height: height as usize,
            };
            (!canvas.bits.is_null() && !canvas.previous.is_invalid()).then_some(canvas)
        }
    }

    /// Copies out a crop of what was drawn.
    fn take(&self, left: usize, top: usize, width: usize, height: usize) -> Option<Still> {
        if width == 0 || height == 0 || left + width > self.width || top + height > self.height {
            return None;
        }
        // SAFETY: the section holds width * height BGRA pixels and drawing was flushed.
        let pixels = unsafe {
            let _ = GdiFlush();
            std::slice::from_raw_parts(self.bits, self.width * self.height * 4)
        };
        let mut data = Vec::with_capacity(width * height * 4);
        for y in top..top + height {
            data.extend_from_slice(&pixels[(y * self.width + left) * 4..][..width * 4]);
        }
        Some(Still {
            data,
            width: width as u32,
            height: height as u32,
        })
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        // SAFETY: objects owned by this canvas, released once.
        unsafe {
            if !self.previous.is_invalid() {
                SelectObject(self.dc, self.previous);
            }
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}

pub(super) fn still(source: &CaptureSource) -> Option<Still> {
    let _dpi = Dpi::physical();
    match source.kind {
        CaptureKind::Monitor => monitor(source.handle),
        CaptureKind::Window => window(source.handle),
    }
}

fn monitor(handle: isize) -> Option<Still> {
    let (rect, ..) = monitor_rect(handle)?;
    let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
    let canvas = Canvas::new(width, height)?;
    // SAFETY: the screen context is released before returning.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let copy = |operation| {
            BitBlt(
                canvas.dc,
                0,
                0,
                width,
                height,
                Some(screen),
                rect.left,
                rect.top,
                operation,
            )
        };
        let result = copy(SRCCOPY | CAPTUREBLT).or_else(|_| copy(SRCCOPY));
        ReleaseDC(None, screen);
        result.ok()?;
    }
    canvas.take(0, 0, width as usize, height as usize)
}

fn window(handle: isize) -> Option<Still> {
    let window = hwnd(handle);
    let mut rect = RECT::default();
    // SAFETY: queries and a synchronous PrintWindow into a context this function owns. A
    // hung window is skipped because PrintWindow waits for its thread.
    unsafe {
        if !IsWindowVisible(window).as_bool()
            || IsIconic(window).as_bool()
            || IsHungAppWindow(window).as_bool()
        {
            return None;
        }
        GetWindowRect(window, &mut rect).ok()?;
        let (width, height) = (rect.right - rect.left, rect.bottom - rect.top);
        let canvas = Canvas::new(width, height)?;
        if !PrintWindow(window, canvas.dc, PRINT_WINDOW_FLAGS(PW_RENDERFULLCONTENT)).as_bool()
            && !PrintWindow(window, canvas.dc, PRINT_WINDOW_FLAGS(0)).as_bool()
        {
            return None;
        }
        let mut crop = (0, 0, width, height);
        let mut frame = RECT::default();
        if DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            (&raw mut frame).cast(),
            size_of::<RECT>() as u32,
        )
        .is_ok()
        {
            let (x, y) = (frame.left - rect.left, frame.top - rect.top);
            let (w, h) = (frame.right - frame.left, frame.bottom - frame.top);
            if x >= 0 && y >= 0 && w > 0 && h > 0 && x + w <= width && y + h <= height {
                crop = (x, y, w, h);
            }
        }
        canvas.take(
            crop.0 as usize,
            crop.1 as usize,
            crop.2 as usize,
            crop.3 as usize,
        )
    }
}
