//! Picture sizes, BGRA and NV12 conversion and box scaling. Pure.
//!
//! On x86-64 with AVX2 the inner loops use it, with results identical to the scalar code.

use aaacord_types::media::{MAX_PIXELS, Picture};
use std::sync::Arc;

/// Proof that this processor has AVX2: only [`Avx2::detect`] makes one.
#[derive(Clone, Copy)]
pub(crate) struct Avx2(());

impl Avx2 {
    pub fn detect() -> Option<Self> {
        #[cfg(target_arch = "x86_64")]
        if std::arch::is_x86_feature_detected!("avx2") {
            return Some(Self(()));
        }
        None
    }
}

/// Which YCbCr matrix and range a video uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Colour {
    pub bt709: bool,
    pub full: bool,
}

impl Colour {
    /// The convention for video that does not say: BT.709 for HD, BT.601 below, limited range.
    pub fn for_height(height: u32) -> Self {
        Self {
            bt709: height >= 720,
            full: false,
        }
    }

    fn weights(self) -> (f64, f64, f64) {
        let (r, b) = if self.bt709 {
            (0.2126, 0.0722)
        } else {
            (0.299, 0.114)
        };
        (r, 1.0 - r - b, b)
    }

    /// Luma offset, luma scale and chroma scale relative to 8-bit full range.
    fn range(self) -> (i32, f64, f64) {
        if self.full {
            (0, 1.0, 1.0)
        } else {
            (16, 219.0 / 255.0, 224.0 / 255.0)
        }
    }
}

fn fixed(value: f64) -> i32 {
    (value * 65536.0).round() as i32
}

fn byte(value: i32) -> u8 {
    value.clamp(0, 255) as u8
}

/// `Sharing.Frames.Fit`: no upscaling, at most `max_height` tall and 16:9 of it wide.
/// `None` for an empty or oversized picture.
pub fn fit(width: u32, height: u32, max_height: u32) -> Option<(u32, u32)> {
    let count = u64::from(width) * u64::from(height);
    if count == 0 || count > MAX_PIXELS || max_height == 0 {
        return None;
    }
    let (w, h, max) = (f64::from(width), f64::from(height), f64::from(max_height));
    let scale = (max / h).min(max * 16.0 / 9.0 / w).min(1.0);
    Some((
        (w * scale).round_ties_even().max(1.0) as u32,
        (h * scale).round_ties_even().max(1.0) as u32,
    ))
}

/// `Sharing.VideoImage.Size`: [`fit`], then even, and never below the 34 pixels the inbox
/// H.264 encoder needs.
pub fn share_size(width: u32, height: u32, max_height: u32) -> Option<(u32, u32)> {
    let (w, h) = fit(width, height, max_height)?;
    Some(((w & !1).max(34), (h & !1).max(34)))
}

/// A shared buffer filled in place, so a picture is never copied on its way out.
pub(crate) fn picture_with(
    width: u32,
    height: u32,
    fill: impl FnOnce(&mut [u8]),
) -> Option<Picture> {
    let count = u64::from(width) * u64::from(height);
    if count == 0 || count > MAX_PIXELS {
        return None;
    }
    let mut pixels: Arc<[u8]> = std::iter::repeat_n(0u8, count as usize * 4).collect();
    fill(Arc::get_mut(&mut pixels)?);
    Picture::new(width, height, pixels)
}

/// Picture buffers of one producer, used again once every other holder has let go. A new
/// 1080p buffer costs about a millisecond of page faults and zeroing.
#[derive(Default)]
pub(crate) struct Pool(Vec<Arc<[u8]>>);

impl Pool {
    /// One on screen, one waiting and one being filled.
    const KEPT: usize = 3;

    /// Like [`picture_with`], but `fill` may be handed an earlier picture's bytes, so it
    /// must overwrite every one of them.
    pub fn picture(
        &mut self,
        width: u32,
        height: u32,
        fill: impl FnOnce(&mut [u8]),
    ) -> Option<Picture> {
        let length = (u64::from(width) * u64::from(height)).saturating_mul(4);
        self.0.retain(|buffer| buffer.len() as u64 == length);
        // `get_mut` succeeds only when no picture holds the buffer any more.
        if let Some(at) = self.0.iter_mut().position(|b| Arc::get_mut(b).is_some()) {
            let buffer = &mut self.0[at];
            fill(Arc::get_mut(buffer)?);
            return Picture::new(width, height, buffer.clone());
        }
        let picture = picture_with(width, height, fill)?;
        if self.0.len() == Self::KEPT {
            self.0.remove(0);
        }
        self.0.push(picture.bgra().clone());
        Some(picture)
    }
}

#[cfg(any(windows, test))]
/// The picture turned clockwise by 90, 180 or 270 degrees; anything else leaves it.
pub(crate) fn turned(picture: Picture, degrees: u32) -> Option<Picture> {
    if !matches!(degrees, 90 | 180 | 270) {
        return Some(picture);
    }
    let (w, h) = (picture.width as isize, picture.height as isize);
    let (width, height) = if degrees == 180 { (w, h) } else { (h, w) };
    let source = picture.bgra().as_chunks::<4>().0;
    picture_with(width as u32, height as u32, |out| {
        for (y, row) in (0..).zip(out.chunks_exact_mut(width as usize * 4)) {
            // The source pixel under the row's first, and the step to the next one.
            let (start, step) = match degrees {
                90 => ((h - 1) * w + y, -w),
                180 => ((h - y) * w - 1, -1),
                _ => (w - 1 - y, w),
            };
            for (x, pixel) in (0..).zip(row.as_chunks_mut::<4>().0) {
                *pixel = source[(start + x * step) as usize];
            }
        }
    })
}

/// The two source rows or columns either side of each destination pixel's centre, and how
/// far towards the second it lies, in 256ths.
fn taps(source: usize, target: usize) -> Vec<(usize, usize, u16)> {
    (0..target)
        .map(|i| {
            let at = (((2 * i + 1) * source * 128) / target).saturating_sub(128);
            let first = (at >> 8).min(source - 1);
            (first, (first + 1).min(source - 1), (at & 255) as u16)
        })
        .collect()
}

fn mix(a: u8, b: u8, weight: u16) -> u8 {
    ((u16::from(a) * (256 - weight) + u16::from(b) * weight + 128) >> 8) as u8
}

#[inline(always)]
fn blend(out: &mut [u8], first: &[u8], second: &[u8], weight: u16) {
    for ((out, &a), &b) in out.iter_mut().zip(first).zip(second) {
        *out = mix(a, b, weight);
    }
}

/// For a reduction of less than half, where two taps each way cover every source pixel.
fn bilinear(
    simd: Option<Avx2>,
    source: &[u8],
    stride: usize,
    (sw, sh): (usize, usize),
    dw: usize,
    out: &mut [u8],
) {
    let dh = out.len() / (dw * 4);
    let columns = taps(sw, dw);
    let (lefts, weights): (Vec<usize>, Vec<[u16; 8]>) = columns
        .iter()
        .map(|&(left, _, w)| {
            let k = 256 - w;
            (left, [k, k, k, k, w, w, w, w])
        })
        .unzip();
    // One pixel past the row, so that each pair of columns can be read at once.
    let mut blended = vec![0u8; sw * 4 + 4];
    for ((top, bottom, weight), row) in taps(sh, dh).into_iter().zip(out.chunks_exact_mut(dw * 4)) {
        let first = &source[top * stride..][..sw * 4];
        let second = &source[bottom * stride..][..sw * 4];
        let line = &mut blended[..sw * 4];
        match simd {
            Some(simd) => avx2::run(simd, || blend(line, first, second, weight)),
            None => blend(line, first, second, weight),
        }
        blended.copy_within((sw - 1) * 4..sw * 4, sw * 4);
        let done = simd.map_or(0, |s| avx2::across(s, &blended, &lefts, &weights, row));
        for (&(left, right, weight), pixel) in columns[done..]
            .iter()
            .zip(row[done * 4..].as_chunks_mut::<4>().0.iter_mut())
        {
            for c in 0..3 {
                pixel[c] = mix(blended[left * 4 + c], blended[right * 4 + c], weight);
            }
            pixel[3] = 255;
        }
    }
}

/// The source span each destination pixel covers, never empty.
fn spans(source: usize, target: usize) -> Vec<(usize, usize)> {
    (0..target)
        .map(|i| {
            let start = i * source / target;
            let end = ((i + 1) * source / target).max(start + 1);
            (start.min(source - 1), end.min(source))
        })
        .collect()
}

/// Scales BGRA rows `stride` bytes apart into `out` (`dw * dh * 4`): area averaging from
/// half size down, bilinear for smaller reductions. Alpha is forced opaque. Returns false when the slices do not fit the sizes.
pub(crate) fn scale_bgra(
    source: &[u8],
    stride: usize,
    from: (u32, u32),
    to: (u32, u32),
    out: &mut [u8],
) -> bool {
    scale_with(Avx2::detect(), source, stride, from, to, out)
}

fn scale_with(
    simd: Option<Avx2>,
    source: &[u8],
    stride: usize,
    (sw, sh): (u32, u32),
    (dw, dh): (u32, u32),
    out: &mut [u8],
) -> bool {
    let (sw, sh, dw, dh) = (sw as usize, sh as usize, dw as usize, dh as usize);
    if sw == 0
        || sh == 0
        || dw == 0
        || dh == 0
        || stride < sw * 4
        || source.len() < stride * (sh - 1) + sw * 4
        || out.len() != dw * dh * 4
    {
        return false;
    }
    if (sw, sh) == (dw, dh) {
        for (y, row) in out.chunks_exact_mut(dw * 4).enumerate() {
            row.copy_from_slice(&source[y * stride..y * stride + sw * 4]);
            for pixel in row.as_chunks_mut::<4>().0 {
                pixel[3] = 255;
            }
        }
        return true;
    }
    if sw == dw * 2 && sh == dh * 2 {
        for (y, row) in out.chunks_exact_mut(dw * 4).enumerate() {
            let top = &source[2 * y * stride..][..sw * 4];
            let bottom = &source[(2 * y + 1) * stride..][..sw * 4];
            let done = simd.map_or(0, |s| avx2::halve(s, top, bottom, row));
            for ((pixel, a), b) in row[done * 4..]
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(top[done * 8..].as_chunks::<8>().0.iter())
                .zip(bottom[done * 8..].as_chunks::<8>().0.iter())
            {
                for c in 0..3 {
                    let sum = u16::from(a[c])
                        + u16::from(a[c + 4])
                        + u16::from(b[c])
                        + u16::from(b[c + 4]);
                    pixel[c] = ((sum + 2) >> 2) as u8;
                }
                pixel[3] = 255;
            }
        }
        return true;
    }
    if sw < dw * 2 && sh < dh * 2 {
        bilinear(simd, source, stride, (sw, sh), dw, out);
        return true;
    }
    let columns = spans(sw, dw);
    let mut sums = vec![0u32; dw * 3];
    for ((top, bottom), row) in spans(sh, dh).into_iter().zip(out.chunks_exact_mut(dw * 4)) {
        sums.fill(0);
        for y in top..bottom {
            let line = &source[y * stride..][..sw * 4];
            for (&(left, right), sum) in columns.iter().zip(sums.as_chunks_mut::<3>().0.iter_mut())
            {
                for pixel in line[left * 4..right * 4].as_chunks::<4>().0 {
                    sum[0] += u32::from(pixel[0]);
                    sum[1] += u32::from(pixel[1]);
                    sum[2] += u32::from(pixel[2]);
                }
            }
        }
        for ((&(left, right), sum), pixel) in columns
            .iter()
            .zip(sums.as_chunks::<3>().0.iter())
            .zip(row.as_chunks_mut::<4>().0.iter_mut())
        {
            let count = ((right - left) * (bottom - top)) as u32;
            for c in 0..3 {
                pixel[c] = ((sum[c] + count / 2) / count) as u8;
            }
            pixel[3] = 255;
        }
    }
    true
}

/// Fixed-point BGRA to YCbCr. The weights are for red, green and blue.
struct ToNv12 {
    y: [i32; 3],
    u: [i32; 3],
    v: [i32; 3],
    y_round: i32,
    c_round: i32,
}

impl ToNv12 {
    fn new(colour: Colour) -> Self {
        let (kr, kg, kb) = colour.weights();
        let (offset, sy, sc) = colour.range();
        let cb = sc / (2.0 * (1.0 - kb));
        let cr = sc / (2.0 * (1.0 - kr));
        Self {
            y: [fixed(kr * sy), fixed(kg * sy), fixed(kb * sy)],
            u: [fixed(-kr * cb), fixed(-kg * cb), fixed((1.0 - kb) * cb)],
            v: [fixed((1.0 - kr) * cr), fixed(-kg * cr), fixed(-kb * cr)],
            y_round: (offset << 16) + (1 << 15),
            // The four chroma samples are summed first, so two more bits are shifted out.
            c_round: (128 << 18) + (1 << 17),
        }
    }
}

/// BGRA to NV12 at the same, even size. `out` is `width * height * 3 / 2`; chroma is the
/// average of each 2x2 block. Extra source columns and rows beyond the size are ignored.
pub(crate) fn bgra_to_nv12(
    source: &[u8],
    stride: usize,
    width: u32,
    height: u32,
    colour: Colour,
    out: &mut [u8],
) -> bool {
    nv12_from(Avx2::detect(), source, stride, (width, height), colour, out)
}

fn nv12_from(
    simd: Option<Avx2>,
    source: &[u8],
    stride: usize,
    (width, height): (u32, u32),
    colour: Colour,
    out: &mut [u8],
) -> bool {
    let (w, h) = (width as usize, height as usize);
    if w < 2
        || h < 2
        || w % 2 != 0
        || h % 2 != 0
        || stride < w * 4
        || source.len() < stride * (h - 1) + w * 4
        || out.len() != w * h * 3 / 2
    {
        return false;
    }
    let k = ToNv12::new(colour);
    let [yr, yg, yb] = k.y;
    let [ur, ug, ub] = k.u;
    let [vr, vg, vb] = k.v;
    let (luma, chroma) = out.split_at_mut(w * h);
    for (block, (ys, uv)) in luma
        .chunks_exact_mut(w * 2)
        .zip(chroma.chunks_exact_mut(w))
        .enumerate()
    {
        let top = &source[block * 2 * stride..][..w * 4];
        let bottom = &source[(block * 2 + 1) * stride..][..w * 4];
        let (first, second) = ys.split_at_mut(w);
        let done = simd.map_or(0, |s| {
            avx2::bgra_rows(s, &k, [top, bottom], [&mut *first, &mut *second], uv)
        });
        for (line, target) in [(top, first), (bottom, second)] {
            for (pixel, y) in line[done * 4..]
                .as_chunks::<4>()
                .0
                .iter()
                .zip(&mut target[done..])
            {
                let value = yr * i32::from(pixel[2])
                    + yg * i32::from(pixel[1])
                    + yb * i32::from(pixel[0])
                    + k.y_round;
                *y = byte(value >> 16);
            }
        }
        for ((a, b), pair) in top[done * 4..]
            .as_chunks::<8>()
            .0
            .iter()
            .zip(bottom[done * 4..].as_chunks::<8>().0.iter())
            .zip(uv[done..].as_chunks_mut::<2>().0.iter_mut())
        {
            let sum = |c: usize| {
                i32::from(a[c]) + i32::from(a[c + 4]) + i32::from(b[c]) + i32::from(b[c + 4])
            };
            let (blue, green, red) = (sum(0), sum(1), sum(2));
            pair[0] = byte((ur * red + ug * green + ub * blue + k.c_round) >> 18);
            pair[1] = byte((vr * red + vg * green + vb * blue + k.c_round) >> 18);
        }
    }
    true
}

/// An NV12 surface: luma rows `stride` apart, then chroma rows `surface` rows further on.
#[derive(Clone, Copy)]
pub(crate) struct Nv12<'a> {
    pub data: &'a [u8],
    pub stride: usize,
    pub surface: usize,
    /// Even offset of the visible area.
    pub left: usize,
    pub top: usize,
    pub width: usize,
    pub height: usize,
}

impl Nv12<'_> {
    fn fits(&self) -> bool {
        self.width > 0
            && self.height > 0
            && self.left % 2 == 0
            && self.top % 2 == 0
            && self.left + self.width.next_multiple_of(2) <= self.stride
            && self.top + self.height <= self.surface
            && self
                .data
                .len()
                .checked_sub(self.stride * self.surface)
                .is_some_and(|chroma| chroma >= self.stride * (self.top + self.height).div_ceil(2))
    }
}

/// Fixed-point YCbCr to BGRA.
struct ToBgr {
    offset: i32,
    gain: i32,
    rv: i32,
    gu: i32,
    gv: i32,
    bu: i32,
}

impl ToBgr {
    fn new(colour: Colour) -> Self {
        let (kr, kg, kb) = colour.weights();
        let (offset, sy, sc) = colour.range();
        Self {
            offset,
            gain: fixed(1.0 / sy),
            rv: fixed(2.0 * (1.0 - kr) / sc),
            bu: fixed(2.0 * (1.0 - kb) / sc),
            gu: fixed(-2.0 * kb * (1.0 - kb) / kg / sc),
            gv: fixed(-2.0 * kr * (1.0 - kr) / kg / sc),
        }
    }

    #[inline]
    fn write(&self, pixel: &mut [u8], y: u8, u: u8, v: u8) {
        let c = (i32::from(y) - self.offset) * self.gain + (1 << 15);
        let (d, e) = (i32::from(u) - 128, i32::from(v) - 128);
        pixel[0] = byte((c + self.bu * d) >> 16);
        pixel[1] = byte((c + self.gu * d + self.gv * e) >> 16);
        pixel[2] = byte((c + self.rv * e) >> 16);
        pixel[3] = 255;
    }
}

/// A row with one chroma pair to every two pixels, as NV12 stores it.
fn row_shared(simd: Option<Avx2>, k: &ToBgr, luma: &[u8], uv: &[u8], out: &mut [u8]) {
    let done = simd.map_or(0, |s| avx2::nv12_shared(s, k, luma, uv, out));
    for ((lumas, pixels), &[u, v]) in luma[done..]
        .chunks(2)
        .zip(out[done * 4..].chunks_mut(8))
        .zip(uv[done..].as_chunks::<2>().0)
    {
        for (&y, pixel) in lumas.iter().zip(pixels.as_chunks_mut::<4>().0) {
            k.write(pixel, y, u, v);
        }
    }
}

/// A row with a chroma pair to every pixel, as scaling produces.
fn row_full(simd: Option<Avx2>, k: &ToBgr, luma: &[u8], uv: &[u8], out: &mut [u8]) {
    let done = simd.map_or(0, |s| avx2::nv12_full(s, k, luma, uv, out));
    for ((&y, pixel), &[u, v]) in luma[done..]
        .iter()
        .zip(out[done * 4..].as_chunks_mut::<4>().0)
        .zip(uv[done * 2..].as_chunks::<2>().0)
    {
        k.write(pixel, y, u, v);
    }
}

/// The rounded mean of each 2x2 block of two luma rows.
#[inline(always)]
fn halve_luma(out: &mut [u8], top: &[u8], bottom: &[u8]) {
    for ((out, a), b) in out
        .iter_mut()
        .zip(top.as_chunks::<2>().0)
        .zip(bottom.as_chunks::<2>().0)
    {
        let sum = u16::from(a[0]) + u16::from(a[1]) + u16::from(b[0]) + u16::from(b[1]);
        *out = ((sum + 2) >> 2) as u8;
    }
}

/// Converts the visible area to BGRA, scaled to `dw * dh`, into a buffer of `pool`. Luma is
/// area-averaged.
pub(crate) fn nv12_picture(
    pool: &mut Pool,
    source: Nv12<'_>,
    colour: Colour,
    dw: u32,
    dh: u32,
) -> Option<Picture> {
    if !source.fits() || dw == 0 || dh == 0 {
        return None;
    }
    pool.picture(dw, dh, |out| {
        convert(Avx2::detect(), source, colour, dw as usize, out);
    })
}

/// [`nv12_picture`] into a new buffer.
#[cfg(test)]
pub(crate) fn nv12_to_bgra(source: Nv12<'_>, colour: Colour, dw: u32, dh: u32) -> Option<Picture> {
    nv12_picture(&mut Pool::default(), source, colour, dw, dh)
}

/// Writes every byte of `out`, rows of `dw` pixels. `source` must fit.
fn convert(simd: Option<Avx2>, source: Nv12<'_>, colour: Colour, dw: usize, out: &mut [u8]) {
    let k = ToBgr::new(colour);
    let dh = out.len() / (dw * 4);
    let chroma = &source.data[source.stride * source.surface..];
    if (dw, dh) == (source.width, source.height) {
        for (y, row) in out.chunks_exact_mut(dw * 4).enumerate() {
            let at = source.top + y;
            let luma = &source.data[at * source.stride + source.left..][..dw];
            let uv = &chroma[at / 2 * source.stride + source.left..][..dw.next_multiple_of(2)];
            row_shared(simd, &k, luma, uv, row);
        }
        return;
    }
    // Exactly half size has a shorter way to the same averages and chroma pairs.
    let halved = simd.filter(|_| source.width == dw * 2 && source.height == dh * 2);
    let columns = spans(source.width, dw);
    let mut lumas = vec![0u8; dw];
    let mut pairs = vec![0u8; dw * 2];
    for ((top, bottom), row) in spans(source.height, dh)
        .into_iter()
        .zip(out.chunks_exact_mut(dw * 4))
    {
        let middle = source.top + (top + bottom - 1) / 2;
        let uv = &chroma[middle / 2 * source.stride..];
        let line = |y: usize| &source.data[(source.top + y) * source.stride + source.left..];
        if let Some(simd) = halved {
            let (first, second) = (&line(top)[..dw * 2], &line(top + 1)[..dw * 2]);
            avx2::run(simd, || halve_luma(&mut lumas, first, second));
            row_full(Some(simd), &k, &lumas, &uv[source.left..][..dw * 2], row);
            continue;
        }
        for ((&(left, right), luma), pair) in columns
            .iter()
            .zip(&mut lumas)
            .zip(pairs.as_chunks_mut::<2>().0)
        {
            let mut sum = 0u32;
            for y in top..bottom {
                sum += line(y)[left..right]
                    .iter()
                    .map(|&v| u32::from(v))
                    .sum::<u32>();
            }
            let count = ((right - left) * (bottom - top)) as u32;
            let x = (source.left + (left + right - 1) / 2) & !1;
            *luma = ((sum + count / 2) / count) as u8;
            *pair = [uv[x], uv[x + 1]];
        }
        row_full(simd, &k, &lumas, &pairs, row);
    }
}

/// The AVX2 inner loops. Each does a whole number of blocks and returns how many
/// destination pixels it wrote; the scalar loop beside the caller finishes the row. Block
/// sizes come from array types, so no caller can make a load or store leave its slice.
#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::{Avx2, ToBgr, ToNv12};
    use std::arch::x86_64::*;

    #[target_feature(enable = "avx2")]
    fn load8(from: &[u8; 8]) -> __m128i {
        // SAFETY: the array has the 8 readable bytes; no alignment is needed.
        unsafe { _mm_loadl_epi64(from.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    fn load16(from: &[u8; 16]) -> __m128i {
        // SAFETY: the array has the 16 readable bytes; no alignment is needed.
        unsafe { _mm_loadu_si128(from.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    fn load32(from: &[u8; 32]) -> __m256i {
        // SAFETY: the array has the 32 readable bytes; no alignment is needed.
        unsafe { _mm256_loadu_si256(from.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    fn load_weights(from: &[[u16; 8]; 2]) -> __m256i {
        // SAFETY: the array has the 32 readable bytes; no alignment is needed.
        unsafe { _mm256_loadu_si256(from.as_ptr().cast()) }
    }

    #[target_feature(enable = "avx2")]
    fn store16(to: &mut [u8; 16], value: __m128i) {
        // SAFETY: the array has the 16 writable bytes; no alignment is needed.
        unsafe { _mm_storeu_si128(to.as_mut_ptr().cast(), value) }
    }

    #[target_feature(enable = "avx2")]
    fn store32(to: &mut [u8; 32], value: __m256i) {
        // SAFETY: the array has the 32 writable bytes; no alignment is needed.
        unsafe { _mm256_storeu_si256(to.as_mut_ptr().cast(), value) }
    }

    /// The luma terms of 16 pixels, as 0..4 and 8..12, then 4..8 and 12..16.
    #[target_feature(enable = "avx2")]
    fn luma_terms(k: &ToBgr, luma: &[u8; 16]) -> (__m256i, __m256i) {
        let wide = _mm256_cvtepu8_epi16(load16(luma));
        let term = |half: __m256i| {
            let raised = _mm256_sub_epi32(half, _mm256_set1_epi32(k.offset));
            _mm256_add_epi32(
                _mm256_mullo_epi32(raised, _mm256_set1_epi32(k.gain)),
                _mm256_set1_epi32(1 << 15),
            )
        };
        let zero = _mm256_setzero_si256();
        (
            term(_mm256_unpacklo_epi16(wide, zero)),
            term(_mm256_unpackhi_epi16(wide, zero)),
        )
    }

    /// The blue, green and red terms of eight chroma pairs held one to a 32-bit lane.
    #[target_feature(enable = "avx2")]
    fn chroma_terms(k: &ToBgr, pairs: __m256i) -> [__m256i; 3] {
        let middle = _mm256_set1_epi32(128);
        let d = _mm256_sub_epi32(_mm256_and_si256(pairs, _mm256_set1_epi32(255)), middle);
        let e = _mm256_sub_epi32(_mm256_srli_epi32::<8>(pairs), middle);
        [
            _mm256_mullo_epi32(d, _mm256_set1_epi32(k.bu)),
            _mm256_add_epi32(
                _mm256_mullo_epi32(d, _mm256_set1_epi32(k.gu)),
                _mm256_mullo_epi32(e, _mm256_set1_epi32(k.gv)),
            ),
            _mm256_mullo_epi32(e, _mm256_set1_epi32(k.rv)),
        ]
    }

    /// Adds, clamps and interleaves 16 pixels. `low` and `high` are the chroma terms for the
    /// same pixels as the two luma halves.
    #[target_feature(enable = "avx2")]
    fn store_bgra(
        out: &mut [u8; 64],
        luma: (__m256i, __m256i),
        low: [__m256i; 3],
        high: [__m256i; 3],
    ) {
        let channel = |n: usize| {
            // In range for the signed pack; saturation there cannot change the clamp.
            let value = _mm256_packs_epi32(
                _mm256_srai_epi32::<16>(_mm256_add_epi32(luma.0, low[n])),
                _mm256_srai_epi32::<16>(_mm256_add_epi32(luma.1, high[n])),
            );
            let value = _mm256_max_epi16(value, _mm256_setzero_si256());
            _mm256_min_epi16(value, _mm256_set1_epi16(255))
        };
        let blue_green = _mm256_or_si256(channel(0), _mm256_slli_epi16::<8>(channel(1)));
        let red_alpha = _mm256_or_si256(channel(2), _mm256_set1_epi16(-256));
        let first = _mm256_unpacklo_epi16(blue_green, red_alpha);
        let second = _mm256_unpackhi_epi16(blue_green, red_alpha);
        if let ([front, back], []) = out.as_chunks_mut::<32>() {
            store32(front, _mm256_permute2x128_si256::<0x20>(first, second));
            store32(back, _mm256_permute2x128_si256::<0x31>(first, second));
        }
    }

    /// 4:2:0 chroma: pixels `2i` and `2i + 1` share the pair at `uv[2i]`.
    pub(super) fn nv12_shared(_: Avx2, k: &ToBgr, luma: &[u8], uv: &[u8], out: &mut [u8]) -> usize {
        // SAFETY: an `Avx2` exists only when the processor reported the feature.
        unsafe { nv12_shared_blocks(k, luma, uv, out) }
    }

    #[target_feature(enable = "avx2")]
    fn nv12_shared_blocks(k: &ToBgr, luma: &[u8], uv: &[u8], out: &mut [u8]) -> usize {
        let mut done = 0;
        for ((out, luma), uv) in out
            .as_chunks_mut::<64>()
            .0
            .iter_mut()
            .zip(luma.as_chunks::<16>().0)
            .zip(uv.as_chunks::<16>().0)
        {
            let terms = chroma_terms(k, _mm256_cvtepu16_epi32(load16(uv)));
            let low = terms.map(|t| _mm256_unpacklo_epi32(t, t));
            let high = terms.map(|t| _mm256_unpackhi_epi32(t, t));
            store_bgra(out, luma_terms(k, luma), low, high);
            done += 16;
        }
        done
    }

    /// One chroma pair for every pixel, as scaling produces.
    pub(super) fn nv12_full(_: Avx2, k: &ToBgr, luma: &[u8], uv: &[u8], out: &mut [u8]) -> usize {
        // SAFETY: an `Avx2` exists only when the processor reported the feature.
        unsafe { nv12_full_blocks(k, luma, uv, out) }
    }

    #[target_feature(enable = "avx2")]
    fn nv12_full_blocks(k: &ToBgr, luma: &[u8], uv: &[u8], out: &mut [u8]) -> usize {
        let mut done = 0;
        for ((out, luma), uv) in out
            .as_chunks_mut::<64>()
            .0
            .iter_mut()
            .zip(luma.as_chunks::<16>().0)
            .zip(uv.as_chunks::<32>().0)
        {
            let pairs = load32(uv);
            let zero = _mm256_setzero_si256();
            let low = chroma_terms(k, _mm256_unpacklo_epi16(pairs, zero));
            let high = chroma_terms(k, _mm256_unpackhi_epi16(pairs, zero));
            store_bgra(out, luma_terms(k, luma), low, high);
            done += 16;
        }
        done
    }

    /// Blue, green and red of eight BGRA pixels, each widened to 32 bits.
    #[target_feature(enable = "avx2")]
    fn split(pixels: &[u8; 32]) -> [__m256i; 3] {
        let pixels = load32(pixels);
        let byte = _mm256_set1_epi32(255);
        [
            _mm256_and_si256(pixels, byte),
            _mm256_and_si256(_mm256_srli_epi32::<8>(pixels), byte),
            _mm256_and_si256(_mm256_srli_epi32::<16>(pixels), byte),
        ]
    }

    #[target_feature(enable = "avx2")]
    fn weigh([b, g, r]: [__m256i; 3], [wr, wg, wb]: [i32; 3], round: i32) -> __m256i {
        _mm256_add_epi32(
            _mm256_add_epi32(
                _mm256_mullo_epi32(r, _mm256_set1_epi32(wr)),
                _mm256_mullo_epi32(g, _mm256_set1_epi32(wg)),
            ),
            _mm256_add_epi32(
                _mm256_mullo_epi32(b, _mm256_set1_epi32(wb)),
                _mm256_set1_epi32(round),
            ),
        )
    }

    /// Two rows of BGRA to two rows of luma and one of chroma.
    pub(super) fn bgra_rows(
        _: Avx2,
        k: &ToNv12,
        rows: [&[u8]; 2],
        luma: [&mut [u8]; 2],
        uv: &mut [u8],
    ) -> usize {
        // SAFETY: an `Avx2` exists only when the processor reported the feature.
        unsafe { bgra_blocks(k, rows, luma, uv) }
    }

    #[target_feature(enable = "avx2")]
    fn bgra_blocks(
        k: &ToNv12,
        [top, bottom]: [&[u8]; 2],
        [first, second]: [&mut [u8]; 2],
        uv: &mut [u8],
    ) -> usize {
        let mut done = 0;
        for ((((top, bottom), first), second), uv) in top
            .as_chunks::<64>()
            .0
            .iter()
            .zip(bottom.as_chunks::<64>().0)
            .zip(first.as_chunks_mut::<16>().0)
            .zip(second.as_chunks_mut::<16>().0)
            .zip(uv.as_chunks_mut::<16>().0)
        {
            let (([a, b], []), ([c, d], [])) = (top.as_chunks::<32>(), bottom.as_chunks::<32>())
            else {
                break;
            };
            let (a, b, c, d) = (split(a), split(b), split(c), split(d));
            for (left, right, out) in [(a, b, first), (c, d, second)] {
                let words = _mm256_packs_epi32(
                    _mm256_srai_epi32::<16>(weigh(left, k.y, k.y_round)),
                    _mm256_srai_epi32::<16>(weigh(right, k.y, k.y_round)),
                );
                let words = _mm256_permute4x64_epi64::<0xd8>(words);
                store16(
                    out,
                    _mm_packus_epi16(
                        _mm256_castsi256_si128(words),
                        _mm256_extracti128_si256::<1>(words),
                    ),
                );
            }
            // Vertical then horizontal sums leave each 2x2 block's total.
            let sums = [0, 1, 2].map(|n| {
                let pairs =
                    _mm256_hadd_epi32(_mm256_add_epi32(a[n], c[n]), _mm256_add_epi32(b[n], d[n]));
                _mm256_permute4x64_epi64::<0xd8>(pairs)
            });
            let chroma = |weights| {
                let value = _mm256_srai_epi32::<18>(weigh(sums, weights, k.c_round));
                let value = _mm256_max_epi32(value, _mm256_setzero_si256());
                _mm256_min_epi32(value, _mm256_set1_epi32(255))
            };
            let both = _mm256_or_si256(chroma(k.u), _mm256_slli_epi32::<8>(chroma(k.v)));
            store16(
                uv,
                _mm_packus_epi32(
                    _mm256_castsi256_si128(both),
                    _mm256_extracti128_si256::<1>(both),
                ),
            );
            done += 16;
        }
        done
    }

    /// The rounded mean of each 2x2 block of BGRA, alpha forced opaque.
    pub(super) fn halve(_: Avx2, top: &[u8], bottom: &[u8], out: &mut [u8]) -> usize {
        // SAFETY: an `Avx2` exists only when the processor reported the feature.
        unsafe { halve_blocks(top, bottom, out) }
    }

    #[target_feature(enable = "avx2")]
    fn halve_blocks(top: &[u8], bottom: &[u8], out: &mut [u8]) -> usize {
        // Four destination pixels as 16-bit channels, in order.
        let four = |top: &[u8; 32], bottom: &[u8; 32]| {
            let (a, b) = (load32(top), load32(bottom));
            let zero = _mm256_setzero_si256();
            let low =
                _mm256_add_epi16(_mm256_unpacklo_epi8(a, zero), _mm256_unpacklo_epi8(b, zero));
            let high =
                _mm256_add_epi16(_mm256_unpackhi_epi8(a, zero), _mm256_unpackhi_epi8(b, zero));
            let sum = _mm256_add_epi16(
                _mm256_unpacklo_epi64(low, high),
                _mm256_unpackhi_epi64(low, high),
            );
            _mm256_srli_epi16::<2>(_mm256_add_epi16(sum, _mm256_set1_epi16(2)))
        };
        let mut done = 0;
        for ((out, top), bottom) in out
            .as_chunks_mut::<32>()
            .0
            .iter_mut()
            .zip(top.as_chunks::<64>().0)
            .zip(bottom.as_chunks::<64>().0)
        {
            let (([a, b], []), ([c, d], [])) = (top.as_chunks::<32>(), bottom.as_chunks::<32>())
            else {
                break;
            };
            let bytes = _mm256_packus_epi16(four(a, c), four(b, d));
            let bytes = _mm256_permute4x64_epi64::<0xd8>(bytes);
            store32(out, _mm256_or_si256(bytes, _mm256_set1_epi32(!0x00ff_ffff)));
            done += 8;
        }
        done
    }

    /// The horizontal half of bilinear scaling. `blended` carries one pixel past the row, a
    /// copy of its last, so the pair starting at any `lefts` entry can be read whole.
    /// `weights` holds `256 - w` four times and then `w` four times for each column.
    pub(super) fn across(
        _: Avx2,
        blended: &[u8],
        lefts: &[usize],
        weights: &[[u16; 8]],
        out: &mut [u8],
    ) -> usize {
        // SAFETY: an `Avx2` exists only when the processor reported the feature.
        unsafe { across_blocks(blended, lefts, weights, out) }
    }

    #[target_feature(enable = "avx2")]
    fn across_blocks(
        blended: &[u8],
        lefts: &[usize],
        weights: &[[u16; 8]],
        out: &mut [u8],
    ) -> usize {
        // A slice index, so a wrong `left` panics rather than reads outside.
        let pair = |left: usize| match blended[left * 4..].first_chunk::<8>() {
            Some(bytes) => load8(bytes),
            None => _mm_setzero_si128(),
        };
        // Two pixels, each result in the low half of its 128-bit lane.
        let two = |a: usize, b: usize, w: &[[u16; 8]; 2]| {
            let wide = _mm256_cvtepu8_epi16(_mm_unpacklo_epi64(pair(a), pair(b)));
            let parts = _mm256_mullo_epi16(wide, load_weights(w));
            _mm256_add_epi16(parts, _mm256_bsrli_epi128::<8>(parts))
        };
        let mut done = 0;
        for ((out, left), weight) in out
            .as_chunks_mut::<16>()
            .0
            .iter_mut()
            .zip(lefts.as_chunks::<4>().0)
            .zip(weights.as_chunks::<4>().0)
        {
            let ([first, second], []) = weight.as_chunks::<2>() else {
                break;
            };
            let sums =
                _mm256_unpacklo_epi64(two(left[0], left[1], first), two(left[2], left[3], second));
            let sums = _mm256_permute4x64_epi64::<0xd8>(sums);
            let sums = _mm256_srli_epi16::<8>(_mm256_add_epi16(sums, _mm256_set1_epi16(128)));
            let bytes = _mm_packus_epi16(
                _mm256_castsi256_si128(sums),
                _mm256_extracti128_si256::<1>(sums),
            );
            store16(out, _mm_or_si128(bytes, _mm_set1_epi32(!0x00ff_ffff)));
            done += 4;
        }
        done
    }

    /// Compiles `work` with AVX2, for plain loops the compiler vectorises by itself. `work`
    /// must be inlined into this to gain anything.
    pub(super) fn run(_: Avx2, work: impl FnOnce()) {
        // SAFETY: an `Avx2` exists only when the processor reported the feature.
        unsafe { widened(work) }
    }

    #[target_feature(enable = "avx2")]
    fn widened(work: impl FnOnce()) {
        work();
    }
}

/// No other processor makes an [`Avx2`], so these are never reached.
#[cfg(not(target_arch = "x86_64"))]
mod avx2 {
    use super::{Avx2, ToBgr, ToNv12};

    pub(super) fn nv12_shared(_: Avx2, _: &ToBgr, _: &[u8], _: &[u8], _: &mut [u8]) -> usize {
        0
    }
    pub(super) fn nv12_full(_: Avx2, _: &ToBgr, _: &[u8], _: &[u8], _: &mut [u8]) -> usize {
        0
    }
    pub(super) fn bgra_rows(
        _: Avx2,
        _: &ToNv12,
        _: [&[u8]; 2],
        _: [&mut [u8]; 2],
        _: &mut [u8],
    ) -> usize {
        0
    }
    pub(super) fn halve(_: Avx2, _: &[u8], _: &[u8], _: &mut [u8]) -> usize {
        0
    }
    pub(super) fn across(_: Avx2, _: &[u8], _: &[usize], _: &[[u16; 8]], _: &mut [u8]) -> usize {
        0
    }
    pub(super) fn run(_: Avx2, work: impl FnOnce()) {
        work();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_matches_the_csharp_shapes() {
        for (source, max, expected) in [
            ((721, 1033), 540, (376, 540)),
            ((1080, 1920), 720, (404, 720)),
            ((1080, 1920), 1440, (810, 1440)),
            ((320, 200), 360, (320, 200)),
            ((320, 200), 1440, (320, 200)),
            ((5120, 1440), 720, (1280, 360)),
            ((5120, 1440), 1440, (2560, 720)),
            ((1080, 1080), 720, (720, 720)),
            ((34, 34), 720, (34, 34)),
            ((20, 20), 720, (34, 34)),
            ((200, 20), 720, (200, 34)),
            ((1920, 1080), 480, (852, 480)),
            ((1920, 1080), 1440, (1920, 1080)),
            ((3840, 2160), 360, (640, 360)),
        ] {
            assert_eq!(
                share_size(source.0, source.1, max),
                Some(expected),
                "{source:?} at {max}"
            );
        }
        assert_eq!(fit(560, 960, 720), Some((420, 720)));
        assert_eq!(fit(0, 10, 720), None);
        assert_eq!(fit(u32::MAX, u32::MAX, 720), None);
        assert_eq!(fit(10, 10, 0), None);
    }

    fn solid(width: usize, height: usize, bgr: [u8; 3]) -> Vec<u8> {
        [bgr[0], bgr[1], bgr[2], 255].repeat(width * height)
    }

    #[test]
    fn reference_colours_in_both_matrices() {
        // Published limited-range values for pure red, green, white and black.
        for (bgr, bt709, expected) in [
            ([0, 0, 255], false, [81, 90, 240]),
            ([0, 0, 255], true, [63, 102, 240]),
            ([0, 255, 0], false, [145, 54, 34]),
            ([0, 255, 0], true, [173, 42, 26]),
            ([255, 255, 255], true, [235, 128, 128]),
            ([0, 0, 0], false, [16, 128, 128]),
        ] {
            let colour = Colour { bt709, full: false };
            let mut nv12 = [0; 6];
            assert!(bgra_to_nv12(&solid(2, 2, bgr), 8, 2, 2, colour, &mut nv12));
            for (got, want) in [nv12[0], nv12[4], nv12[5]].into_iter().zip(expected) {
                assert!(got.abs_diff(want) <= 1, "{bgr:?} {bt709}: {got} != {want}");
            }
        }
    }

    #[test]
    fn colours_survive_a_round_trip() {
        for colour in [false, true]
            .into_iter()
            .flat_map(|bt709| [false, true].map(|full| Colour { bt709, full }))
        {
            for bgr in [[0, 0, 255], [255, 0, 0], [12, 200, 90], [128, 128, 128]] {
                let mut nv12 = vec![0; 8 * 6 * 3 / 2];
                assert!(bgra_to_nv12(&solid(8, 6, bgr), 32, 8, 6, colour, &mut nv12));
                let view = Nv12 {
                    data: &nv12,
                    stride: 8,
                    surface: 6,
                    left: 0,
                    top: 0,
                    width: 8,
                    height: 6,
                };
                for (w, h) in [(8, 6), (4, 3), (3, 5)] {
                    let back = nv12_to_bgra(view, colour, w, h).unwrap();
                    for pixel in back.bgra().as_chunks::<4>().0.iter() {
                        for c in 0..3 {
                            assert!(
                                pixel[c].abs_diff(bgr[c]) <= 3,
                                "{colour:?} {bgr:?} {w}x{h}: {pixel:?}"
                            );
                        }
                        assert_eq!(pixel[3], 255);
                    }
                }
            }
        }
    }

    #[test]
    fn scaling_averages_and_forces_opaque() {
        // Two black and two white columns become one of each.
        let row = [
            [0, 0, 0, 0],
            [0, 0, 0, 0],
            [255, 255, 255, 0],
            [255, 255, 255, 0],
        ]
        .concat();
        let source = row.repeat(4);
        for size in [(2, 2), (2, 1), (2, 4)] {
            let mut out = vec![0; size.0 as usize * size.1 as usize * 4];
            assert!(scale_bgra(&source, 16, (4, 4), size, &mut out));
            for pair in out.as_chunks::<8>().0.iter() {
                assert_eq!(*pair, [0, 0, 0, 255, 255, 255, 255, 255]);
            }
        }
        let mut one = [0; 4];
        assert!(scale_bgra(&source, 16, (4, 4), (1, 1), &mut one));
        assert_eq!(one, [128, 128, 128, 255]);
        // Padded rows, and a buffer whose last row has no padding.
        let mut same = [0; 4 * 4];
        assert!(scale_bgra(
            &source[..16 * 3 + 8],
            16,
            (2, 4),
            (1, 4),
            &mut same
        ));
        assert!(!scale_bgra(&source, 8, (4, 4), (2, 2), &mut [0; 16]));
        assert!(!scale_bgra(&source[..20], 16, (4, 4), (2, 2), &mut [0; 16]));
        assert!(!scale_bgra(&source, 16, (4, 4), (0, 2), &mut []));
    }

    #[test]
    fn small_reductions_interpolate_without_losing_pixels() {
        // A horizontal and vertical ramp stays a ramp, edges included.
        let source: Vec<u8> = (0..30 * 30)
            .flat_map(|i| [(i % 30 * 8) as u8, (i / 30 * 8) as u8, 200, 0])
            .collect();
        let mut out = vec![0; 20 * 20 * 4];
        assert!(scale_bgra(&source, 120, (30, 30), (20, 20), &mut out));
        for (i, pixel) in out.as_chunks::<4>().0.iter().enumerate() {
            // The centre of destination pixel n lies at source 1.5n + 0.25.
            for (got, at) in [(pixel[0], i % 20), (pixel[1], i / 20)] {
                let want = (at as f64 * 1.5 + 0.25) * 8.0;
                assert!((f64::from(got) - want).abs() <= 1.0, "{got} != {want}");
            }
            assert_eq!(pixel[2..], [200, 255]);
        }
        // One row or column of the source is enough.
        let mut thin = [0; 2 * 4];
        assert!(scale_bgra(&source, 120, (3, 1), (2, 1), &mut thin));
        assert_eq!([thin[0], thin[4]], [2, 14]);
    }

    #[test]
    fn turning_is_clockwise() {
        // 1 2 3
        // 4 5 6
        let picture = picture_with(3, 2, |out| {
            for (n, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                pixel.fill(n as u8 + 1);
            }
        })
        .unwrap();
        for (degrees, width, expected) in [
            (0, 3, [1, 2, 3, 4, 5, 6]),
            (90, 2, [4, 1, 5, 2, 6, 3]),
            (180, 3, [6, 5, 4, 3, 2, 1]),
            (270, 2, [3, 6, 2, 5, 1, 4]),
            (45, 3, [1, 2, 3, 4, 5, 6]),
        ] {
            let turned = turned(picture.clone(), degrees).unwrap();
            assert_eq!(turned.width, width, "{degrees}");
            let got: Vec<u8> = turned
                .bgra()
                .as_chunks::<4>()
                .0
                .iter()
                .map(|p| p[0])
                .collect();
            assert_eq!(got, expected, "{degrees}");
        }
    }

    #[test]
    fn short_or_crooked_buffers_are_refused() {
        let colour = Colour::for_height(480);
        let mut out = [0; 6];
        assert!(!bgra_to_nv12(&[0; 15], 8, 2, 2, colour, &mut out));
        assert!(!bgra_to_nv12(&[0; 36], 12, 3, 2, colour, &mut out));
        let view = Nv12 {
            data: &[0; 5],
            stride: 2,
            surface: 2,
            left: 0,
            top: 0,
            width: 2,
            height: 2,
        };
        assert!(nv12_to_bgra(view, colour, 2, 2).is_none());
        let data = [0; 6];
        for (left, width) in [(1, 1), (0, 3), (2, 2)] {
            let view = Nv12 {
                data: &data,
                left,
                width,
                ..view
            };
            assert!(nv12_to_bgra(view, colour, 2, 2).is_none());
        }
    }

    /// The first, plain form of the conversions. Both the scalar and the AVX2 loops must
    /// give exactly its bytes.
    mod reference {
        use super::*;

        pub fn nv12(source: Nv12<'_>, colour: Colour, dw: usize, dh: usize) -> Vec<u8> {
            let (kr, kg, kb) = colour.weights();
            let (offset, sy, sc) = colour.range();
            let gain = fixed(1.0 / sy);
            let rv = fixed(2.0 * (1.0 - kr) / sc);
            let bu = fixed(2.0 * (1.0 - kb) / sc);
            let gu = fixed(-2.0 * kb * (1.0 - kb) / kg / sc);
            let gv = fixed(-2.0 * kr * (1.0 - kr) / kg / sc);
            let chroma = &source.data[source.stride * source.surface..];
            let mut out = Vec::with_capacity(dw * dh * 4);
            let same = (dw, dh) == (source.width, source.height);
            let columns = spans(source.width, dw);
            for (top, bottom) in spans(source.height, dh) {
                let middle = source.top + (top + bottom - 1) / 2;
                for &(left, right) in &columns {
                    let mut sum = 0u32;
                    for y in top..bottom {
                        for x in left..right {
                            let at = (source.top + y) * source.stride + source.left + x;
                            sum += u32::from(source.data[at]);
                        }
                    }
                    let count = ((right - left) * (bottom - top)) as u32;
                    let y = ((sum + count / 2) / count) as i32;
                    let x = if same {
                        source.left + (left & !1)
                    } else {
                        (source.left + (left + right - 1) / 2) & !1
                    };
                    let at = middle / 2 * source.stride + x;
                    let (d, e) = (i32::from(chroma[at]) - 128, i32::from(chroma[at + 1]) - 128);
                    let c = (y - offset) * gain + (1 << 15);
                    out.extend([
                        byte((c + bu * d) >> 16),
                        byte((c + gu * d + gv * e) >> 16),
                        byte((c + rv * e) >> 16),
                        255,
                    ]);
                }
            }
            out
        }

        pub fn to_nv12(
            source: &[u8],
            stride: usize,
            (w, h): (usize, usize),
            colour: Colour,
        ) -> Vec<u8> {
            let (kr, kg, kb) = colour.weights();
            let (offset, sy, sc) = colour.range();
            let cb = sc / (2.0 * (1.0 - kb));
            let cr = sc / (2.0 * (1.0 - kr));
            let channel = |x: usize, y: usize, c: usize| i32::from(source[y * stride + x * 4 + c]);
            let mut out = Vec::with_capacity(w * h * 3 / 2);
            for y in 0..h {
                for x in 0..w {
                    let value = fixed(kr * sy) * channel(x, y, 2)
                        + fixed(kg * sy) * channel(x, y, 1)
                        + fixed(kb * sy) * channel(x, y, 0)
                        + (offset << 16)
                        + (1 << 15);
                    out.push(byte(value >> 16));
                }
            }
            for y in (0..h).step_by(2) {
                for x in (0..w).step_by(2) {
                    let sum = |c| {
                        channel(x, y, c)
                            + channel(x + 1, y, c)
                            + channel(x, y + 1, c)
                            + channel(x + 1, y + 1, c)
                    };
                    let (b, g, r) = (sum(0), sum(1), sum(2));
                    for (wr, wg, wb) in [
                        (-kr * cb, -kg * cb, (1.0 - kb) * cb),
                        ((1.0 - kr) * cr, -kg * cr, -kb * cr),
                    ] {
                        let value = fixed(wr) * r + fixed(wg) * g + fixed(wb) * b;
                        out.push(byte((value + (128 << 18) + (1 << 17)) >> 18));
                    }
                }
            }
            out
        }

        pub fn scale(
            source: &[u8],
            stride: usize,
            (sw, sh): (usize, usize),
            (dw, dh): (usize, usize),
        ) -> Vec<u8> {
            let at = |x: usize, y: usize, c: usize| source[y * stride + x * 4 + c];
            let mut out = Vec::with_capacity(dw * dh * 4);
            let interpolate =
                (sw, sh) != (dw, dh) && (sw, sh) != (dw * 2, dh * 2) && sw < dw * 2 && sh < dh * 2;
            if interpolate {
                for (top, bottom, down) in taps(sh, dh) {
                    for &(left, right, across) in &taps(sw, dw) {
                        for c in 0..3 {
                            out.push(mix(
                                mix(at(left, top, c), at(left, bottom, c), down),
                                mix(at(right, top, c), at(right, bottom, c), down),
                                across,
                            ));
                        }
                        out.push(255);
                    }
                }
                return out;
            }
            let columns = spans(sw, dw);
            for (top, bottom) in spans(sh, dh) {
                for &(left, right) in &columns {
                    let count = ((right - left) * (bottom - top)) as u32;
                    for c in 0..3 {
                        let sum: u32 = (top..bottom)
                            .flat_map(|y| (left..right).map(move |x| u32::from(at(x, y, c))))
                            .sum();
                        out.push(((sum + count / 2) / count) as u8);
                    }
                    out.push(255);
                }
            }
            out
        }
    }

    /// Noise with a good share of the extremes, to reach the clamps.
    fn noise(length: usize, seed: u64) -> Vec<u8> {
        let mut state = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
        (0..length)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 7;
                state ^= state << 17;
                match state >> 61 {
                    0 => 0,
                    1 => 255,
                    _ => (state >> 24) as u8,
                }
            })
            .collect()
    }

    fn colours() -> impl Iterator<Item = Colour> {
        [false, true]
            .into_iter()
            .flat_map(|bt709| [false, true].map(|full| Colour { bt709, full }))
    }

    /// The scalar path, and AVX2 where this machine has it.
    fn paths() -> Vec<Option<Avx2>> {
        let mut paths = vec![None];
        match Avx2::detect() {
            Some(simd) => paths.push(Some(simd)),
            None => eprintln!("NOTE: no AVX2, only the scalar path is tested"),
        }
        paths
    }

    // Sources below are exactly as long as the functions require, so a load past the
    // last row would be past the allocation and the slicing that guards it would panic.

    #[test]
    fn every_nv12_path_matches_the_reference() {
        let sizes =
            (1..=50)
                .map(|w| (w, 1 + w % 7))
                .chain([(1, 1), (2, 2), (64, 1), (97, 33), (320, 18)]);
        for (seed, (width, height)) in sizes.enumerate() {
            for (pad, left, top) in [(0, 0, 0), (5, 2, 4)] {
                let stride = left + usize::next_multiple_of(width, 2) + pad;
                let surface = top + usize::next_multiple_of(height, 2);
                let length = stride * surface + stride * (top + height).div_ceil(2);
                let data = noise(length, seed as u64 + pad as u64);
                let view = Nv12 {
                    data: &data,
                    stride,
                    surface,
                    left,
                    top,
                    width,
                    height,
                };
                assert!(view.fits());
                let half = (width.div_ceil(2), height.div_ceil(2));
                let targets = [
                    (width, height),
                    half,
                    (width.max(3) * 2 / 3, height),
                    (width / 3 + 1, height / 3 + 1),
                    (width + 17, height + 1),
                ];
                for (dw, dh) in targets {
                    for colour in colours() {
                        let want = reference::nv12(view, colour, dw, dh);
                        for simd in paths() {
                            let mut out = vec![7; dw * dh * 4];
                            convert(simd, view, colour, dw, &mut out);
                            assert!(
                                out == want,
                                "{width}x{height}+{pad} to {dw}x{dh} {colour:?} {}",
                                simd.is_some()
                            );
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn halved_nv12_matches_the_reference_at_every_width() {
        for dw in 1..=40usize {
            let (width, height) = (dw * 2, 6);
            let stride = width + 2;
            let data = noise(stride * 8 + stride * 4, dw as u64);
            let view = Nv12 {
                data: &data,
                stride,
                surface: 8,
                left: 2,
                top: 2,
                width,
                height,
            };
            assert!(view.fits());
            for colour in colours() {
                let want = reference::nv12(view, colour, dw, 3);
                for simd in paths() {
                    let mut out = vec![7; dw * 3 * 4];
                    convert(simd, view, colour, dw, &mut out);
                    assert!(out == want, "{dw} {colour:?} {}", simd.is_some());
                }
            }
        }
    }

    #[test]
    fn every_bgra_to_nv12_path_matches_the_reference() {
        let sizes = (1..=40)
            .map(|w| (w * 2, 2 + 2 * (w % 3)))
            .chain([(2, 2), (322, 18)]);
        for (seed, (w, h)) in sizes.enumerate() {
            for pad in [0, 3] {
                let stride = w * 4 + pad;
                let source = noise(stride * (h - 1) + w * 4, seed as u64 + pad as u64);
                for colour in colours() {
                    let want = reference::to_nv12(&source, stride, (w, h), colour);
                    for simd in paths() {
                        let mut out = vec![7; w * h * 3 / 2];
                        let size = (w as u32, h as u32);
                        assert!(nv12_from(simd, &source, stride, size, colour, &mut out));
                        assert!(out == want, "{w}x{h}+{pad} {colour:?} {}", simd.is_some());
                    }
                }
            }
        }
    }

    #[test]
    fn every_scaling_path_matches_the_reference() {
        let widths = (1..=48).chain([97, 160]);
        for (seed, sw) in widths.enumerate() {
            let sh = 1 + sw % 9;
            for pad in [0, 3] {
                let stride = sw * 4 + pad;
                let source = noise(stride * (sh - 1) + sw * 4, seed as u64 + pad as u64);
                let targets = [
                    (sw, sh),
                    (sw.div_ceil(2), sh.div_ceil(2)),
                    (sw * 2 / 3 + 1, sh),
                    (sw * 3 / 4 + 1, sh * 3 / 4 + 1),
                    (sw / 3 + 1, sh / 3 + 1),
                    (sw + 9, sh + 1),
                    // Exactly half, for the even sizes.
                    (sw / 2, sh / 2),
                ];
                for (dw, dh) in targets {
                    if dw == 0 || dh == 0 {
                        continue;
                    }
                    let want = reference::scale(&source, stride, (sw, sh), (dw, dh));
                    for simd in paths() {
                        let mut out = vec![7; dw * dh * 4];
                        let (from, to) = ((sw as u32, sh as u32), (dw as u32, dh as u32));
                        assert!(scale_with(simd, &source, stride, from, to, &mut out));
                        assert!(
                            out == want,
                            "{sw}x{sh}+{pad} to {dw}x{dh} {}",
                            simd.is_some()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn a_pool_reuses_a_buffer_only_after_its_pictures_are_gone() {
        let mut pool = Pool::default();
        let mut make = |width, value: u8| pool.picture(width, 2, |out| out.fill(value)).unwrap();
        let first = make(2, 1);
        let address = first.bgra().as_ptr();
        // Held, so the next one is elsewhere and the first is untouched.
        let second = make(2, 2);
        assert_ne!(second.bgra().as_ptr(), address);
        assert_eq!(first.bgra()[..], [1; 16]);
        drop(first);
        let third = make(2, 3);
        assert_eq!(third.bgra().as_ptr(), address);
        assert_eq!(third.bgra()[..], [3; 16]);
        assert_eq!(second.bgra()[..], [2; 16]);
        // More held than it keeps, and a change of size.
        let held: Vec<_> = (4..10).map(|v| make(2, v)).collect();
        for (picture, value) in held.iter().zip(4..) {
            assert_eq!(picture.bgra()[..], [value; 16]);
        }
        assert_eq!(make(3, 9).bgra()[..], [9; 24]);
        assert!(pool.picture(0, 2, |_| {}).is_none());
        assert!(pool.picture(u32::MAX, u32::MAX, |_| {}).is_none());
        assert!(pool.0.len() <= Pool::KEPT);
    }

    #[test]
    fn turning_noise_matches_pixel_by_pixel() {
        let (w, h) = (7usize, 5usize);
        let picture = picture_with(7, 5, |out| out.copy_from_slice(&noise(out.len(), 3))).unwrap();
        for degrees in [90, 180, 270] {
            let turned = turned(picture.clone(), degrees).unwrap();
            let width = turned.width as usize;
            for (i, pixel) in turned.bgra().as_chunks::<4>().0.iter().enumerate() {
                let (x, y) = (i % width, i / width);
                let (from_x, from_y) = match degrees {
                    90 => (y, h - 1 - x),
                    180 => (w - 1 - x, h - 1 - y),
                    _ => (w - 1 - y, x),
                };
                assert_eq!(pixel[..], picture.bgra()[(from_y * w + from_x) * 4..][..4]);
            }
        }
    }
}
