//! The inbox synchronous H.264 decoder, one Annex B access unit per sample.

use super::mf::{self, Output, mf};
use crate::com::Apartment;
use crate::h264::{self, Sps};
use crate::pixels::{self, Colour, Nv12, Pool};
use crate::{fail, os_error};
use aaacord_types::media::{AccessUnit, MediaError, Picture, VideoDecoder};
use std::time::Duration;
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFTransform,
    MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE,
    MFT_MESSAGE_COMMAND_FLUSH, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_END_STREAMING, MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_STREAM_INFO,
    MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::core::Interface;

/// Far above any access unit a 4096x2304 stream produces.
pub(crate) const MAX_UNIT: usize = 8 * 1024 * 1024;
const UNREADABLE: &str = "The video data is damaged.";
const SIZE: &str = "Unsupported stream dimensions.";
/// A new decoder occasionally answers its first unit before its own thread has finished
/// with it, and then that picture never appears. Asking again this often, this far apart,
/// gets it. Draining would too, but loses the references the following frames need.
const FIRST_TRIES: u32 = 20;
const FIRST_PAUSE: Duration = Duration::from_millis(2);

#[derive(Clone, Copy)]
struct Layout {
    stride: usize,
    surface: usize,
    left: usize,
    top: usize,
    width: usize,
    height: usize,
    colour: Colour,
}

struct Session {
    transform: IMFTransform,
    info: MFT_OUTPUT_STREAM_INFO,
    layout: Option<Layout>,
    time: i64,
}

impl Session {
    fn new() -> Result<Self, MediaError> {
        // SAFETY: standard activation of an inbox transform and attribute calls on it.
        unsafe {
            let transform: IMFTransform =
                CoCreateInstance(&CLSID_MSH264DecoderMFT, None, CLSCTX_INPROC_SERVER)
                    .map_err(|e| os_error("The H.264 decoder is unavailable.", &e))?;
            // The inbox decoder wants VT_UI4 here; a bool silently queued 36 frames.
            transform
                .cast::<ICodecAPI>()
                .and_then(|api| api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(1u32)))
                .map_err(|e| os_error("Low-latency H.264 is unavailable.", &e))?;
            let input = mf::video_type(&MFVideoFormat_H264)?;
            transform.SetInputType(0, &input, 0).map_err(mf)?;
            let mut session = Self {
                transform,
                info: MFT_OUTPUT_STREAM_INFO::default(),
                layout: None,
                time: 0,
            };
            // Set even the placeholder output type before feeding the SPS. The decoder
            // renegotiates it on the first frame and every resize.
            session.select_output(None)?;
            session
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(mf)?;
            session
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(mf)?;
            Ok(session)
        }
    }

    fn select_output(&mut self, sps: Option<Sps>) -> Result<(), MediaError> {
        for index in 0..32 {
            // SAFETY: enumerating this transform's own output types.
            unsafe {
                let format = self
                    .transform
                    .GetOutputAvailableType(0, index)
                    .map_err(mf)?;
                if format.GetGUID(&MF_MT_SUBTYPE).map_err(mf)? != MFVideoFormat_NV12 {
                    continue;
                }
                let size = format.GetUINT64(&MF_MT_FRAME_SIZE).map_err(mf)?;
                let (width, surface) = ((size >> 32) as u32, size as u32);
                if !(2..=h264::MAX_SIDE).contains(&width)
                    || !(2..=h264::MAX_SIDE).contains(&surface)
                    || u64::from(width) * u64::from(surface) > h264::MAX_AREA
                {
                    return Err(fail(SIZE));
                }
                let stride = format.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width);
                if stride < width || stride > 8192 {
                    return Err(fail("Unsupported video row size."));
                }
                let (mut left, mut top, mut w, mut h) = (0, 0, width, surface);
                // MFVideoArea: two 16.16 offsets then a SIZE.
                let mut area = [0u8; 16];
                if format
                    .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)
                    .is_ok()
                {
                    let int = |at: usize| {
                        i32::from_le_bytes([area[at], area[at + 1], area[at + 2], area[at + 3]])
                    };
                    let offset = |at: usize| i16::from_le_bytes([area[at + 2], area[at + 3]]);
                    let (x, y) = (i32::from(offset(0)), i32::from(offset(4)));
                    let (cx, cy) = (int(8), int(12));
                    if x >= 0
                        && y >= 0
                        && cx > 0
                        && cy > 0
                        && i64::from(x) + i64::from(cx) <= i64::from(width)
                        && i64::from(y) + i64::from(cy) <= i64::from(surface)
                    {
                        (left, top) = ((x as u32) & !1, (y as u32) & !1);
                        (w, h) = (cx as u32, cy as u32);
                    }
                }
                let mut colour = mf::colour_of(&format, h);
                if let Some(sps) = sps {
                    colour.full = sps.full_range;
                    match sps.matrix {
                        Some(1) => colour.bt709 = true,
                        Some(5 | 6) => colour.bt709 = false,
                        _ => {}
                    }
                }
                self.transform.SetOutputType(0, &format, 0).map_err(mf)?;
                self.info = mf::output_info(&self.transform, 0)?;
                self.layout = Some(Layout {
                    stride: stride as usize,
                    surface: surface as usize,
                    left: left as usize,
                    top: top as usize,
                    width: w as usize,
                    height: h as usize,
                    colour,
                });
                return Ok(());
            }
        }
        Err(fail("This video format is unavailable."))
    }

    fn feed(
        &mut self,
        data: &[u8],
        sps: Option<Sps>,
        pool: &mut Pool,
    ) -> Result<Option<Picture>, MediaError> {
        let sample = mf::sample_with(data.len(), |target| {
            target.copy_from_slice(data);
            true
        })?;
        // SAFETY: the sample is complete and the stream id is the only one.
        unsafe {
            sample.SetSampleTime(self.time).map_err(mf)?;
            sample.SetSampleDuration(333_333).map_err(mf)?;
            self.time += 333_333;
            self.transform.ProcessInput(0, &sample, 0).map_err(mf)?;
        }
        let first = self.time == 333_333;
        let mut tries = 0;
        let mut picture = None;
        for _ in 0..8 + FIRST_TRIES {
            match mf::process_output(&self.transform, 0, &self.info)? {
                Output::NeedInput => {
                    if !first || picture.is_some() || tries == FIRST_TRIES {
                        return Ok(picture);
                    }
                    tries += 1;
                    std::thread::sleep(FIRST_PAUSE);
                }
                Output::Changed => self.select_output(sps)?,
                Output::Empty => {}
                Output::Sample(sample) => {
                    let layout = self.layout.ok_or_else(|| fail(UNREADABLE))?;
                    picture = Some(mf::with_bytes(&sample, |bytes| {
                        let view = Nv12 {
                            data: bytes,
                            stride: layout.stride,
                            surface: layout.surface,
                            left: layout.left,
                            top: layout.top,
                            width: layout.width,
                            height: layout.height,
                        };
                        pixels::nv12_picture(
                            pool,
                            view,
                            layout.colour,
                            layout.width as u32,
                            layout.height as u32,
                        )
                        .ok_or_else(|| fail("Truncated video frame."))
                    })?);
                }
            }
        }
        Err(fail("The video codec did not finish the frame."))
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: a transform that never took a frame may reject these; that is fine.
        unsafe {
            let _ = self.transform.ProcessMessage(MFT_MESSAGE_COMMAND_FLUSH, 0);
            let _ = self
                .transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_END_STREAMING, 0);
        }
    }
}

pub(crate) struct Decoder {
    session: Option<Session>,
    sps: Option<Sps>,
    pool: Pool,
    // Last, so every interface is released first.
    _apartment: Apartment,
}

impl Decoder {
    pub fn new() -> Result<Self, MediaError> {
        let apartment = Apartment::media()?;
        // Fail here, not on the first unit, when the component is missing.
        let session = Session::new()?;
        Ok(Self {
            session: Some(session),
            sps: None,
            pool: Pool::default(),
            _apartment: apartment,
        })
    }
}

impl VideoDecoder for Decoder {
    /// `Ok(None)` while waiting for a unit with parameter sets, at the start and after an
    /// error. After `Err` the caller should ask the sender for a keyframe.
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, MediaError> {
        let data = &unit.data;
        let reset = |decoder: &mut Self| {
            decoder.session = None;
            decoder.sps = None;
        };
        if data.len() > MAX_UNIT || h264::units(data).next().is_none() {
            reset(self);
            return Err(fail(UNREADABLE));
        }
        // Every parameter set is checked before the codec can allocate for it.
        let mut parameters = None;
        for unit in h264::units(data).filter(|u| u[0] & 31 == 7) {
            match h264::parse_sps(unit) {
                Some(sps) if sps.supported() => parameters = Some(sps),
                found => {
                    reset(self);
                    return Err(fail(if found.is_some() { SIZE } else { UNREADABLE }));
                }
            }
        }
        if parameters.is_some() {
            self.sps = parameters;
        } else if self.sps.is_none() {
            return Ok(None);
        }
        if self.session.is_none() {
            self.session = Some(Session::new()?);
        }
        let sps = self.sps;
        let Some(session) = self.session.as_mut() else {
            return Ok(None);
        };
        let result = session.feed(data, sps, &mut self.pool);
        if result.is_err() {
            reset(self);
        }
        result
    }
}
