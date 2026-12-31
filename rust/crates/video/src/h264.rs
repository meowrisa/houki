//! Just enough Annex B and sequence parameter set reading to enforce size limits before the
//! decoder allocates, and to learn the colour convention. Pure; never panics on any input.

/// Largest coded picture, as `WindowsH264.Validate`.
pub(crate) const MAX_SIDE: u32 = 4096;
pub(crate) const MAX_AREA: u64 = 4096 * 2304;

const SPS: u8 = 7;

/// The payload of each NAL unit, header byte included.
pub(crate) fn units(mut data: &[u8]) -> impl Iterator<Item = &[u8]> {
    fn start(data: &[u8]) -> Option<usize> {
        data.windows(3).position(|w| w == [0, 0, 1])
    }
    std::iter::from_fn(move || {
        loop {
            let at = start(data)?;
            let rest = &data[at + 3..];
            let end = start(rest).unwrap_or(rest.len());
            data = &rest[end..];
            // A four-byte start code leaves its first zero on the previous unit.
            let mut unit = &rest[..end];
            while let [head @ .., 0] = unit {
                unit = head;
            }
            if !unit.is_empty() {
                return Some(unit);
            }
        }
    })
}

/// The NAL unit types of an access unit, in order.
pub fn unit_types(access_unit: &[u8]) -> impl Iterator<Item = u8> {
    units(access_unit).map(|unit| unit[0] & 31)
}

/// Whether the access unit holds a NAL unit of this type (5 is an IDR slice, 7 an SPS).
pub fn contains_unit(access_unit: &[u8], kind: u8) -> bool {
    unit_types(access_unit).any(|found| found == kind)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Sps {
    /// Allocated size, in whole macroblocks.
    pub coded: (u32, u32),
    /// Visible size after cropping.
    pub visible: (u32, u32),
    /// `matrix_coefficients` when the stream names one.
    pub matrix: Option<u8>,
    pub full_range: bool,
}

impl Sps {
    pub fn supported(&self) -> bool {
        let (w, h) = self.coded;
        w <= MAX_SIDE && h <= MAX_SIDE && u64::from(w) * u64::from(h) <= MAX_AREA
    }
}

struct Bits<'a> {
    data: &'a [u8],
    at: usize,
}

/// Where the optional parts of a parameter set start, in bits after the header byte.
#[derive(Default)]
struct Marks {
    vui: usize,
    signal: Option<usize>,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.at / 8)?;
        let bit = (byte >> (7 - self.at % 8)) & 1;
        self.at += 1;
        Some(u32::from(bit))
    }
    fn flag(&mut self) -> Option<bool> {
        self.bit().map(|b| b == 1)
    }
    fn take(&mut self, count: u32) -> Option<u32> {
        (0..count).try_fold(0u32, |value, _| Some((value << 1) | self.bit()?))
    }
    /// Unsigned Exp-Golomb.
    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        Some(((1u32 << zeros) - 1) + self.take(zeros)?)
    }
    fn se(&mut self) -> Option<i64> {
        let code = i64::from(self.ue()?);
        Some(if code % 2 == 1 {
            (code + 1) / 2
        } else {
            -(code / 2)
        })
    }
    fn scaling_list(&mut self, size: u32) -> Option<()> {
        let (mut last, mut next) = (8i64, 8i64);
        for _ in 0..size {
            if next != 0 {
                next = (last + self.se()?).rem_euclid(256);
            }
            if next != 0 {
                last = next;
            }
        }
        Some(())
    }
}

/// The payload without emulation prevention bytes; a real SPS is far shorter than the cap.
fn payload(unit: &[u8]) -> Vec<u8> {
    let mut bytes = Vec::with_capacity(unit.len().min(1024));
    let mut zeros = 0;
    for &byte in unit.iter().skip(1).take(1024) {
        if zeros >= 2 && byte == 3 {
            zeros = 0;
            continue;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        bytes.push(byte);
    }
    bytes
}

/// Parses one SPS NAL unit (header byte included). `None` when it is damaged.
pub(crate) fn parse_sps(unit: &[u8]) -> Option<Sps> {
    read_sps(unit).map(|(sps, _)| sps)
}

fn read_sps(unit: &[u8]) -> Option<(Sps, Marks)> {
    if unit.first()? & 31 != SPS {
        return None;
    }
    let bytes = payload(unit);
    let mut bits = Bits {
        data: &bytes,
        at: 0,
    };
    let profile = bits.take(8)?;
    bits.take(16)?; // constraint flags and level
    bits.ue()?; // sps id
    let mut chroma = 1;
    if [100, 110, 122, 244, 44, 83, 86, 118, 128, 138, 139, 134, 135].contains(&profile) {
        chroma = bits.ue()?;
        if chroma > 3 {
            return None;
        }
        if chroma == 3 {
            bits.bit()?;
        }
        bits.ue()?;
        bits.ue()?;
        bits.bit()?;
        if bits.flag()? {
            for i in 0..if chroma == 3 { 12 } else { 8 } {
                if bits.flag()? {
                    bits.scaling_list(if i < 6 { 16 } else { 64 })?;
                }
            }
        }
    }
    bits.ue()?; // log2_max_frame_num
    match bits.ue()? {
        0 => {
            bits.ue()?;
        }
        1 => {
            bits.bit()?;
            bits.se()?;
            bits.se()?;
            let cycle = bits.ue()?;
            if cycle > 255 {
                return None;
            }
            for _ in 0..cycle {
                bits.se()?;
            }
        }
        2 => {}
        _ => return None,
    }
    bits.ue()?; // max_num_ref_frames
    bits.bit()?;
    let width_mbs = bits.ue()?.checked_add(1)?;
    let map_units = bits.ue()?.checked_add(1)?;
    let frame_only = bits.flag()?;
    if !frame_only {
        bits.bit()?;
    }
    bits.bit()?; // direct_8x8_inference
    let factor = if frame_only { 1 } else { 2 };
    let coded = (
        width_mbs.checked_mul(16)?,
        map_units.checked_mul(16 * factor)?,
    );
    let mut visible = coded;
    if bits.flag()? {
        let (left, right, top, bottom) = (bits.ue()?, bits.ue()?, bits.ue()?, bits.ue()?);
        let unit_x = if chroma == 1 || chroma == 2 { 2 } else { 1 };
        let unit_y = factor * if chroma == 1 { 2 } else { 1 };
        visible = (
            coded
                .0
                .checked_sub(left.checked_add(right)?.checked_mul(unit_x)?)?,
            coded
                .1
                .checked_sub(top.checked_add(bottom)?.checked_mul(unit_y)?)?,
        );
        if visible.0 == 0 || visible.1 == 0 {
            return None;
        }
    }
    let mut sps = Sps {
        coded,
        visible,
        matrix: None,
        full_range: false,
    };
    let mut marks = Marks {
        vui: bits.at,
        signal: None,
    };
    // The colour fields are optional; a short VUI leaves the defaults.
    let _ = colour(&mut bits, &mut sps, &mut marks);
    Some((sps, marks))
}

fn colour(bits: &mut Bits<'_>, sps: &mut Sps, marks: &mut Marks) -> Option<()> {
    if !bits.flag()? {
        return Some(());
    }
    if bits.flag()? && bits.take(8)? == 255 {
        bits.take(32)?;
    }
    if bits.flag()? {
        bits.bit()?;
    }
    marks.signal = Some(bits.at);
    if !bits.flag()? {
        return Some(());
    }
    bits.take(3)?;
    sps.full_range = bits.flag()?;
    if bits.flag()? {
        bits.take(16)?;
        sps.matrix = Some(bits.take(8)? as u8);
    }
    Some(())
}

/// Names the colour matrix in any parameter set of an access unit that leaves it open, so
/// viewers need not guess.
pub(crate) fn tagged(data: Vec<u8>, bt709: bool, full: bool) -> Vec<u8> {
    if !contains_unit(&data, SPS) {
        return data;
    }
    let mut out = Vec::with_capacity(data.len() + 16);
    for unit in units(&data) {
        out.extend_from_slice(&[0, 0, 0, 1]);
        match with_colour(unit, bt709, full) {
            Some(named) => out.extend(named),
            None => out.extend_from_slice(unit),
        }
    }
    out
}

/// The same parameter set saying which matrix and range it uses. `None` when it already
/// names one, or cannot be rewritten; the original is then the thing to send.
pub(crate) fn with_colour(unit: &[u8], bt709: bool, full: bool) -> Option<Vec<u8>> {
    let (sps, marks) = read_sps(unit)?;
    if sps.matrix.is_some() {
        return None;
    }
    let bytes = payload(unit);
    let mut bits: Vec<u8> = bytes
        .iter()
        .flat_map(|byte| (0..8).rev().map(move |i| (byte >> i) & 1))
        .collect();
    // Drop the stop bit and alignment zeros.
    let stop = bits.iter().rposition(|&b| b == 1)?;
    bits.truncate(stop);
    let push = |out: &mut Vec<u8>, count: u32, value: u32| {
        out.extend((0..count).rev().map(|i| ((value >> i) & 1) as u8));
    };
    let code = if bt709 { 1 } else { 6 };
    let mut signal = Vec::new();
    push(&mut signal, 1, 1); // video_signal_type_present
    push(&mut signal, 3, 5); // unspecified video format
    push(&mut signal, 1, u32::from(full));
    push(&mut signal, 1, 1); // colour_description_present
    for value in [code, if bt709 { 1 } else { 6 }, code] {
        push(&mut signal, 8, value);
    }
    let has_vui = *bits.get(marks.vui)? == 1;
    let out = if has_vui {
        let at = marks.signal?;
        // A signal type without a colour description is left as it is.
        if *bits.get(at)? != 0 {
            return None;
        }
        [&bits[..at], &signal, &bits[at + 1..]].concat()
    } else {
        let mut out = bits[..marks.vui].to_vec();
        push(&mut out, 3, 0b100); // VUI present, no aspect ratio, no overscan
        out.extend(signal);
        // No chroma location, timing, HRD, picture structure or restrictions.
        push(&mut out, 6, 0);
        out
    };
    let mut out = out;
    out.push(1);
    while out.len() % 8 != 0 {
        out.push(0);
    }
    let mut result = vec![unit[0]];
    let mut zeros = 0;
    for byte in out
        .chunks(8)
        .map(|c| c.iter().fold(0, |v, &b| (v << 1) | b))
    {
        if zeros >= 2 && byte <= 3 {
            result.push(3);
            zeros = 0;
        }
        zeros = if byte == 0 { zeros + 1 } else { 0 };
        result.push(byte);
    }
    Some(result)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::testing::Random;

    /// Writes a baseline SPS for `mbs` macroblocks with `crop` (right, bottom) units.
    pub(crate) fn sps(mbs: (u32, u32), crop: (u32, u32)) -> Vec<u8> {
        let mut bits = Vec::new();
        let ue = |bits: &mut Vec<u8>, value: u32| {
            let code = u64::from(value) + 1;
            let length = 64 - code.leading_zeros();
            for _ in 1..length {
                bits.push(0);
            }
            for i in (0..length).rev() {
                bits.push(((code >> i) & 1) as u8);
            }
        };
        for byte in [66u8, 0xc0, 0x28] {
            for i in (0..8).rev() {
                bits.push((byte >> i) & 1);
            }
        }
        ue(&mut bits, 0); // id
        ue(&mut bits, 0); // log2_max_frame_num
        ue(&mut bits, 2); // poc type
        ue(&mut bits, 1); // refs
        bits.push(0);
        ue(&mut bits, mbs.0 - 1);
        ue(&mut bits, mbs.1 - 1);
        bits.push(1); // frame only
        bits.push(1); // direct 8x8
        if crop == (0, 0) {
            bits.push(0);
        } else {
            bits.push(1);
            ue(&mut bits, 0);
            ue(&mut bits, crop.0);
            ue(&mut bits, 0);
            ue(&mut bits, crop.1);
        }
        bits.push(0); // no VUI
        bits.push(1); // stop bit
        while bits.len() % 8 != 0 {
            bits.push(0);
        }
        let mut unit = vec![0x67];
        let mut zeros = 0;
        for byte in bits
            .chunks(8)
            .map(|c| c.iter().fold(0, |v, &b| (v << 1) | b))
        {
            if zeros >= 2 && byte <= 3 {
                unit.push(3);
                zeros = 0;
            }
            zeros = if byte == 0 { zeros + 1 } else { 0 };
            unit.push(byte);
        }
        unit
    }

    #[test]
    fn units_split_on_both_start_codes() {
        let data = [0, 0, 0, 1, 7, 5, 0, 0, 0, 1, 8, 0, 0, 1, 0x65, 10, 0, 0];
        let found: Vec<_> = units(&data).collect();
        assert_eq!(found, [&[7, 5][..], &[8], &[0x65, 10]]);
        assert!(contains_unit(&data, 5) && contains_unit(&data, 7) && !contains_unit(&data, 1));
        assert_eq!(unit_types(&[1, 2, 3]).count(), 0);
        assert_eq!(unit_types(&[0, 0, 1]).count(), 0);
    }

    #[test]
    fn sizes_come_from_the_parameter_set() {
        let hd = parse_sps(&sps((120, 68), (0, 4))).unwrap();
        assert_eq!(hd.coded, (1920, 1088));
        assert_eq!(hd.visible, (1920, 1080));
        assert_eq!((hd.matrix, hd.full_range), (None, false));
        assert!(hd.supported());
        for huge in [(257, 1), (1, 257), (256, 145), (100_000, 100_000)] {
            let parsed = parse_sps(&sps(huge, (0, 0)));
            assert!(parsed.is_none_or(|p| !p.supported()), "{huge:?}");
        }
        assert!(parse_sps(&sps((256, 144), (0, 0))).unwrap().supported());
        // Cropping everything away is damage.
        assert_eq!(parse_sps(&sps((1, 1), (8, 0))), None);
    }

    #[test]
    fn colour_is_added_without_touching_the_sizes() {
        let plain = sps((120, 68), (0, 4));
        for (bt709, full) in [(true, false), (false, false), (true, true)] {
            let tagged = with_colour(&plain, bt709, full).unwrap();
            let (before, after) = (parse_sps(&plain).unwrap(), parse_sps(&tagged).unwrap());
            assert_eq!((after.coded, after.visible), (before.coded, before.visible));
            assert_eq!(after.matrix, Some(if bt709 { 1 } else { 6 }));
            assert_eq!(after.full_range, full);
            assert_eq!(with_colour(&tagged, bt709, full), None, "already named");
        }
        assert_eq!(with_colour(&plain[..3], true, false), None);
    }

    #[test]
    fn damaged_parameter_sets_never_panic() {
        let good = sps((120, 68), (0, 4));
        for length in 0..good.len() {
            let _ = parse_sps(&good[..length]);
        }
        let mut random = Random::new(0x5eed_0001);
        for _ in 0..20_000 {
            let mut bytes = good.clone();
            for _ in 0..1 + random.below(4) {
                let at = 1 + random.below(bytes.len() - 1);
                bytes[at] = random.byte();
            }
            let _ = parse_sps(&bytes);
            let _ = with_colour(&bytes, true, false);
            let mut noise = vec![0x67];
            noise.extend((0..random.below(64)).map(|_| random.byte()));
            let _ = parse_sps(&noise);
        }
        assert_eq!(parse_sps(&[0x67; 4000]).map(|p| p.supported()), None);
    }
}
