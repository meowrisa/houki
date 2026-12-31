//! Reading pixels out of the X server, and the little geometry that says which of them
//! may be shown.

use crate::fail;
use aaacord_types::media::MediaError;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use x11rb::connection::{Connection, RequestConnection};
use x11rb::protocol::shm::{self, ConnectionExt as _};
use x11rb::protocol::xproto::{ConnectionExt as _, ImageFormat, ImageOrder, Visualid};
use x11rb::rust_connection::RustConnection;

const BAD_DEPTH: &str = "This display's colour depth can't be captured.";
pub(super) const UNREADABLE: &str = "The screen couldn't be read.";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct Rect {
    pub x: i32,
    pub y: i32,
    pub width: i32,
    pub height: i32,
}

impl Rect {
    pub fn new(x: i32, y: i32, width: i32, height: i32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    pub fn empty(self) -> bool {
        self.width <= 0 || self.height <= 0
    }

    pub fn intersect(self, other: Self) -> Self {
        let (x, y) = (self.x.max(other.x), self.y.max(other.y));
        let right = (self.x + self.width).min(other.x + other.width);
        let bottom = (self.y + self.height).min(other.y + other.height);
        Self::new(x, y, (right - x).max(0), (bottom - y).max(0))
    }

    pub fn translate(self, x: i32, y: i32) -> Self {
        Self::new(self.x + x, self.y + y, self.width, self.height)
    }

    /// Adds what of `self` lies outside `hole` to `out`, as up to four pieces.
    fn without(self, hole: Self, out: &mut Vec<Self>) {
        let cut = self.intersect(hole);
        if cut.empty() {
            out.push(self);
            return;
        }
        let (bottom, right) = (self.y + self.height, self.x + self.width);
        let pieces = [
            Self::new(self.x, self.y, self.width, cut.y - self.y),
            Self::new(
                self.x,
                cut.y + cut.height,
                self.width,
                bottom - cut.y - cut.height,
            ),
            Self::new(self.x, cut.y, cut.x - self.x, cut.height),
            Self::new(
                cut.x + cut.width,
                cut.y,
                right - cut.x - cut.width,
                cut.height,
            ),
        ];
        out.extend(pieces.into_iter().filter(|p| !p.empty()));
    }
}

/// Past this many pieces nothing more is uncovered: showing less is the safe side.
const MAX_PIECES: usize = 4096;

/// Takes `hole` out of every rectangle.
pub(super) fn subtract(region: &mut Vec<Rect>, hole: Rect) {
    if region.len() > MAX_PIECES {
        return;
    }
    let mut rest = Vec::with_capacity(region.len());
    for rect in region.drain(..) {
        rect.without(hole, &mut rest);
    }
    *region = rest;
}

/// Paints the parts of a BGRA picture that must not be shown black.
pub(super) fn blank(data: &mut [u8], stride: usize, size: (u32, u32), region: &[Rect]) {
    let whole = Rect::new(0, 0, size.0 as i32, size.1 as i32);
    for rect in region {
        let rect = rect.intersect(whole);
        if rect.empty() {
            continue;
        }
        for y in rect.y..rect.y + rect.height {
            let start = y as usize * stride + rect.x as usize * 4;
            data[start..start + rect.width as usize * 4].fill(0);
        }
    }
}

/// How one visual lays out a pixel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Format {
    pub bits: u8,
    pub pad: u8,
    pub msb: bool,
    pub masks: [u32; 3],
}

impl Format {
    /// Only visuals whose pixels are colours; palettes are refused.
    pub fn of(conn: &RustConnection, visual: Visualid, depth: u8) -> Result<Self, MediaError> {
        let setup = conn.setup();
        let layout = setup.pixmap_formats.iter().find(|f| f.depth == depth);
        let masks = setup
            .roots
            .iter()
            .flat_map(|screen| &screen.allowed_depths)
            .flat_map(|depth| &depth.visuals)
            .find(|v| v.visual_id == visual)
            .map(|v| [v.red_mask, v.green_mask, v.blue_mask]);
        match (layout, masks) {
            (Some(layout), Some(masks))
                if matches!(layout.bits_per_pixel, 16 | 24 | 32)
                    && masks.iter().all(|&m| m != 0) =>
            {
                Ok(Self {
                    bits: layout.bits_per_pixel,
                    pad: layout.scanline_pad,
                    msb: setup.image_byte_order == ImageOrder::MSB_FIRST,
                    masks,
                })
            }
            _ => Err(fail(BAD_DEPTH)),
        }
    }

    /// Already what the engine takes.
    pub fn is_bgrx(self) -> bool {
        self.bits == 32 && !self.msb && self.masks == [0x00FF_0000, 0x0000_FF00, 0x0000_00FF]
    }

    pub fn stride(self, width: u32) -> usize {
        let pad = usize::from(self.pad.max(8));
        (width as usize * usize::from(self.bits)).div_ceil(pad) * pad / 8
    }

    /// Converts rows in this format into packed BGRA.
    pub fn to_bgra(self, source: &[u8], size: (u32, u32), out: &mut Vec<u8>) {
        let (width, height) = (size.0 as usize, size.1 as usize);
        let (bytes, stride) = (usize::from(self.bits / 8), self.stride(size.0));
        out.clear();
        out.resize(width * height * 4, 0);
        let channel = |value: u32, mask: u32| {
            let top = mask >> mask.trailing_zeros();
            (((value & mask) >> mask.trailing_zeros()) * 255 / top) as u8
        };
        for (y, row) in out.chunks_exact_mut(width * 4).enumerate() {
            let line = &source[y * stride..][..width * bytes];
            for (pixel, out) in line.chunks_exact(bytes).zip(row.as_chunks_mut::<4>().0) {
                let mut word = [0; 4];
                let value = if self.msb {
                    word[4 - bytes..].copy_from_slice(pixel);
                    u32::from_be_bytes(word)
                } else {
                    word[..bytes].copy_from_slice(pixel);
                    u32::from_le_bytes(word)
                };
                let [r, g, b] = self.masks;
                *out = [channel(value, b), channel(value, g), channel(value, r), 255];
            }
        }
    }
}

/// A shared memory segment the server writes into.
struct Segment {
    id: u32,
    at: *mut u8,
    length: usize,
}

impl Segment {
    fn new(conn: &RustConnection, length: usize) -> Option<Self> {
        // SAFETY: a new anonymous file with a constant, terminated name.
        let fd = unsafe { libc::memfd_create(c"houki-capture".as_ptr(), libc::MFD_CLOEXEC) };
        if fd < 0 {
            return None;
        }
        // SAFETY: the descriptor was just made and is owned here.
        let fd = unsafe { OwnedFd::from_raw_fd(fd) };
        // SAFETY: sizes the file made above.
        if unsafe { libc::ftruncate(fd.as_raw_fd(), libc::off_t::try_from(length).ok()?) } != 0 {
            return None;
        }
        // SAFETY: a fresh shared mapping of the whole file.
        let at = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                length,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if at == libc::MAP_FAILED {
            return None;
        }
        let mut segment = Self {
            id: 0,
            at: at.cast(),
            length,
        };
        let id = conn.generate_id().ok()?;
        conn.shm_attach_fd(id, fd, false).ok()?.check().ok()?;
        segment.id = id;
        Some(segment)
    }
}

impl Drop for Segment {
    fn drop(&mut self) {
        // SAFETY: the mapping made in `new`; nothing borrows it once its owner is dropped.
        unsafe { libc::munmap(self.at.cast(), self.length) };
    }
}

/// Reads rectangles of a drawable, through shared memory where the server can.
#[derive(Default)]
pub(super) struct Grabber {
    segment: Option<Segment>,
    /// Shared memory failed once: this server is remote or refuses it.
    plain: bool,
    reply: Vec<u8>,
    converted: Vec<u8>,
}

impl Grabber {
    #[cfg(test)]
    pub fn without_shared_memory() -> Self {
        Self {
            plain: true,
            ..Self::default()
        }
    }

    fn shared(&mut self, conn: &RustConnection, length: usize) -> Option<&Segment> {
        if self.plain {
            return None;
        }
        if self.segment.as_ref().is_none_or(|s| s.length < length) {
            if let Some(old) = self.segment.take() {
                let _ = conn.shm_detach(old.id).map(|c| c.ignore_error());
            }
            let version = conn
                .extension_information(shm::X11_EXTENSION_NAME)
                .ok()
                .flatten()
                .and_then(|_| conn.shm_query_version().ok()?.reply().ok());
            // Passing a file descriptor arrived with 1.2.
            let new = version
                .is_some_and(|v| (v.major_version, v.minor_version) >= (1, 2))
                .then(|| Segment::new(conn, length))
                .flatten();
            self.plain = new.is_none();
            self.segment = new;
        }
        self.segment.as_ref()
    }

    /// The rectangle as BGRA rows of `area.width * 4` bytes, the fourth byte unused.
    /// The rectangle must lie inside the drawable.
    pub fn grab(
        &mut self,
        conn: &RustConnection,
        drawable: u32,
        area: Rect,
        format: Format,
    ) -> Result<&mut [u8], MediaError> {
        let size = (area.width as u32, area.height as u32);
        let length = format.stride(size.0) * size.1 as usize;
        let (x, y) = (area.x as i16, area.y as i16);
        let (width, height) = (size.0 as u16, size.1 as u16);
        let shared = self.shared(conn, length).map(|s| (s.id, s.at));
        let shared = match shared {
            Some((id, at)) => {
                conn.shm_get_image(
                    drawable,
                    x,
                    y,
                    width,
                    height,
                    !0,
                    ImageFormat::Z_PIXMAP.into(),
                    id,
                    0,
                )
                .map_err(|_| fail(UNREADABLE))?
                .reply()
                .map_err(|_| fail(UNREADABLE))?;
                // SAFETY: the segment holds at least `length` bytes, the server has finished
                // writing (it replied), and the borrow is tied to `self`, which owns it.
                Some(unsafe { std::slice::from_raw_parts_mut(at, length) })
            }
            None => None,
        };
        let data = match shared {
            Some(data) => data,
            None => {
                self.reply = conn
                    .get_image(ImageFormat::Z_PIXMAP, drawable, x, y, width, height, !0)
                    .map_err(|_| fail(UNREADABLE))?
                    .reply()
                    .map_err(|_| fail(UNREADABLE))?
                    .data;
                if self.reply.len() < length {
                    return Err(fail(UNREADABLE));
                }
                &mut self.reply[..length]
            }
        };
        if format.is_bgrx() {
            Ok(data)
        } else {
            format.to_bgra(data, size, &mut self.converted);
            Ok(&mut self.converted)
        }
    }
}

/// The pointer as XFixes draws it: premultiplied ARGB.
pub(super) struct Cursor {
    pub size: (u32, u32),
    pub hot: (i32, i32),
    pub pixels: Vec<u32>,
}

impl Cursor {
    /// Draws the pointer with its hot spot at `at`.
    pub fn draw(&self, data: &mut [u8], stride: usize, size: (u32, u32), at: (i32, i32)) {
        let placed = Rect::new(
            at.0 - self.hot.0,
            at.1 - self.hot.1,
            self.size.0 as i32,
            self.size.1 as i32,
        );
        let shown = placed.intersect(Rect::new(0, 0, size.0 as i32, size.1 as i32));
        for y in shown.y..shown.y + shown.height {
            for x in shown.x..shown.x + shown.width {
                let index =
                    (y - placed.y) as usize * self.size.0 as usize + (x - placed.x) as usize;
                let Some(&colour) = self.pixels.get(index) else {
                    return;
                };
                let [b, g, r, a] = colour.to_le_bytes();
                let out = &mut data[y as usize * stride + x as usize * 4..][..3];
                for (out, over) in out.iter_mut().zip([b, g, r]) {
                    let under = u16::from(*out) * u16::from(255 - a) / 255;
                    *out = (u16::from(over) + under).min(255) as u8;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn area(region: &[Rect]) -> i32 {
        region.iter().map(|r| r.width * r.height).sum()
    }

    #[test]
    fn what_is_drawn_leaves_the_hidden_region() {
        let mut hidden = vec![Rect::new(0, 0, 10, 10)];
        subtract(&mut hidden, Rect::new(3, 3, 4, 4));
        assert_eq!((hidden.len(), area(&hidden)), (4, 84));
        assert!(
            hidden
                .iter()
                .all(|r| r.intersect(Rect::new(3, 3, 4, 4)).empty())
        );
        subtract(&mut hidden, Rect::new(-5, -5, 100, 8));
        assert_eq!(area(&hidden), 54);
        subtract(&mut hidden, Rect::new(20, 20, 5, 5));
        assert_eq!(area(&hidden), 54);
        subtract(&mut hidden, Rect::new(0, 0, 10, 10));
        assert!(hidden.is_empty());
    }

    #[test]
    fn hidden_parts_are_black_and_the_rest_untouched() {
        let mut data = vec![9; 4 * 3 * 4];
        blank(&mut data, 16, (4, 3), &[Rect::new(2, 1, 50, 1)]);
        let black: Vec<usize> = (0..12).filter(|p| data[p * 4] == 0).collect();
        assert_eq!(black, [6, 7]);
    }

    #[test]
    fn other_depths_become_bgra() {
        let deep = Format {
            bits: 32,
            pad: 32,
            msb: false,
            masks: [0x3FF0_0000, 0x000F_FC00, 0x0000_03FF],
        };
        let mut out = Vec::new();
        deep.to_bgra(&(0x3FFu32 << 20).to_le_bytes(), (1, 1), &mut out);
        assert_eq!(out, [0, 0, 255, 255]);
        let short = Format {
            bits: 16,
            pad: 32,
            msb: false,
            masks: [0xF800, 0x07E0, 0x001F],
        };
        assert_eq!(short.stride(3), 8);
        short.to_bgra(&[0x1F, 0x00, 0xE0, 0x07], (2, 1), &mut out);
        assert_eq!(out, [255, 0, 0, 255, 0, 255, 0, 255]);
        let swapped = Format {
            bits: 32,
            pad: 32,
            msb: true,
            masks: [0x00FF_0000, 0x0000_FF00, 0x0000_00FF],
        };
        assert!(!swapped.is_bgrx());
        swapped.to_bgra(&[0, 1, 2, 3], (1, 1), &mut out);
        assert_eq!(out, [3, 2, 1, 255]);
    }

    #[test]
    fn the_cursor_is_blended_and_clipped() {
        let cursor = Cursor {
            size: (2, 1),
            hot: (1, 0),
            pixels: vec![0xFF00_00FF, 0x8000_8000],
        };
        let mut data = vec![100; 2 * 4];
        // The first pixel falls off the left edge.
        cursor.draw(&mut data, 8, (2, 1), (0, 0));
        assert_eq!(data[..3], [49, 177, 49]);
        assert_eq!(data[4..7], [100, 100, 100]);
    }
}
