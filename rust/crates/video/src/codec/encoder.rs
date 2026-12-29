//! H.264 encoding through the inbox software transform or a
//! hardware transform, which is asynchronous.

use super::mf::{self, Output, mf};
use super::{MAX_BITRATE, MIN_BITRATE, encoded_size};
use crate::com::Apartment;
use crate::h264;
use crate::pixels::{self, Colour};
use crate::{fail, os_error};
use aaacord_types::media::{AccessUnit, EncoderSettings, MediaError, Picture, VideoEncoder};
use std::collections::VecDeque;
use std::time::{Duration, Instant};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264EncoderMFT, CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncMPVDefaultBPictureCount,
    CODECAPI_AVEncMPVGOPSize, CODECAPI_AVEncVideoForceKeyFrame, CODECAPI_AVLowLatencyMode,
    ICodecAPI, IMFActivate, IMFMediaEventGenerator, IMFTransform, METransformHaveOutput,
    METransformNeedInput, MF_E_NO_EVENTS_AVAILABLE, MF_EVENT_FLAG_NO_WAIT, MF_LOW_LATENCY,
    MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE,
    MF_MT_MPEG_SEQUENCE_HEADER, MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_TRANSFORM_ASYNC,
    MF_TRANSFORM_ASYNC_UNLOCK, MFMediaType_Video, MFT_CATEGORY_VIDEO_ENCODER,
    MFT_ENUM_FLAG_HARDWARE, MFT_ENUM_FLAG_SORTANDFILTER, MFT_MESSAGE_COMMAND_FLUSH,
    MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, MFT_MESSAGE_NOTIFY_END_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_STREAM_INFO, MFT_REGISTER_TYPE_INFO, MFTEnumEx,
    MFVideoFormat_H264, MFVideoFormat_NV12, MFVideoInterlace_Progressive,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance, CoTaskMemFree};
use windows::Win32::System::Variant::VARIANT;
use windows::core::Interface;

const UNAVAILABLE: &str = "The H.264 encoder is unavailable.";
/// `eAVEncH264VProfile_Base`: constrained baseline on these encoders, no B-frames.
const BASELINE: u32 = 66;
const STALL: Duration = Duration::from_secs(2);

/// Releases a hardware transform's resources when the encoder goes away.
struct Activation(IMFActivate);

impl Drop for Activation {
    fn drop(&mut self) {
        // SAFETY: shutting down the object this activation created.
        let _ = unsafe { self.0.ShutdownObject() };
    }
}

struct Events {
    generator: IMFMediaEventGenerator,
    need_input: u32,
}

pub(crate) struct Encoder {
    transform: IMFTransform,
    api: ICodecAPI,
    events: Option<Events>,
    _activation: Option<Activation>,
    ids: (u32, u32),
    info: MFT_OUTPUT_STREAM_INFO,
    width: u32,
    height: u32,
    duration: i64,
    time: i64,
    colour: Colour,
    header: Vec<u8>,
    ready: VecDeque<AccessUnit>,
    force_next: bool,
    // Last, so every interface is released first.
    _apartment: Apartment,
}

pub(crate) fn check(settings: EncoderSettings) -> Result<(u32, u32), MediaError> {
    let size = encoded_size(settings.width, settings.height)
        .ok_or_else(|| fail("Unsupported stream dimensions."))?;
    if !(1..=120).contains(&settings.fps)
        || !(MIN_BITRATE..=MAX_BITRATE).contains(&settings.bitrate)
    {
        return Err(fail("Unsupported stream settings."));
    }
    Ok(size)
}

/// Activation objects for the hardware H.264 encoders, best first.
pub(crate) fn hardware_activations() -> Vec<IMFActivate> {
    let input = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_NV12,
    };
    let output = MFT_REGISTER_TYPE_INFO {
        guidMajorType: MFMediaType_Video,
        guidSubtype: MFVideoFormat_H264,
    };
    let mut list: *mut Option<IMFActivate> = std::ptr::null_mut();
    let mut count = 0;
    // SAFETY: MFTEnumEx returns a task-allocated array of `count` owned entries, which
    // are moved out before the array is freed.
    unsafe {
        if MFTEnumEx(
            MFT_CATEGORY_VIDEO_ENCODER,
            MFT_ENUM_FLAG_HARDWARE | MFT_ENUM_FLAG_SORTANDFILTER,
            Some(&input),
            Some(&output),
            &mut list,
            &mut count,
        )
        .is_err()
            || list.is_null()
        {
            return Vec::new();
        }
        let found = (0..count as usize)
            .filter_map(|i| std::ptr::read(list.add(i)))
            .collect();
        CoTaskMemFree(Some(list.cast()));
        found
    }
}

impl Encoder {
    pub fn software(settings: EncoderSettings) -> Result<Self, MediaError> {
        let apartment = Apartment::media()?;
        // SAFETY: standard activation of an inbox transform.
        let transform: IMFTransform =
            unsafe { CoCreateInstance(&CLSID_MSH264EncoderMFT, None, CLSCTX_INPROC_SERVER) }
                .map_err(|e| os_error(UNAVAILABLE, &e))?;
        Self::configure(apartment, transform, None, settings)
    }

    pub fn hardware(settings: EncoderSettings) -> Result<Self, MediaError> {
        check(settings)?;
        let mut last = fail("No hardware H.264 encoder was found.");
        let apartment = Apartment::media()?;
        for activate in hardware_activations() {
            // SAFETY: activating a transform the system just listed.
            let transform: IMFTransform = match unsafe { activate.ActivateObject() } {
                Ok(transform) => transform,
                Err(e) => {
                    last = os_error(UNAVAILABLE, &e);
                    continue;
                }
            };
            match Self::configure(
                Apartment::media()?,
                transform,
                Some(Activation(activate)),
                settings,
            )
            .and_then(Self::probe)
            {
                Ok(encoder) => {
                    drop(apartment);
                    return Ok(encoder);
                }
                Err(e) => last = e,
            }
        }
        Err(last)
    }

    /// A hardware transform can accept every setting and still produce nothing.
    fn probe(mut self) -> Result<Self, MediaError> {
        let grey = pixels::picture_with(self.width, self.height, |p| p.fill(128))
            .ok_or_else(|| fail(UNAVAILABLE))?;
        let mut unit = AccessUnit::default();
        for _ in 0..8 {
            if self.encode(&grey, true, &mut unit)? {
                self.ready.clear();
                self.force_next = true;
                return Ok(self);
            }
        }
        Err(fail("The hardware H.264 encoder produced nothing."))
    }

    fn configure(
        apartment: Apartment,
        transform: IMFTransform,
        activation: Option<Activation>,
        settings: EncoderSettings,
    ) -> Result<Self, MediaError> {
        let (width, height) = check(settings)?;
        let colour = Colour::for_height(height);
        // SAFETY: attribute and type negotiation on a transform owned here.
        unsafe {
            let mut events = None;
            if let Ok(attributes) = transform.GetAttributes() {
                if attributes.GetUINT32(&MF_TRANSFORM_ASYNC).unwrap_or(0) != 0 {
                    attributes
                        .SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1)
                        .map_err(mf)?;
                    events = Some(Events {
                        generator: transform.cast().map_err(mf)?,
                        need_input: 0,
                    });
                }
                let _ = attributes.SetUINT32(&MF_LOW_LATENCY, 1);
            }
            let api: ICodecAPI = transform.cast().map_err(|e| os_error(UNAVAILABLE, &e))?;
            let low = api.SetValue(&CODECAPI_AVLowLatencyMode, &VARIANT::from(true));
            // A hardware encoder that lacks the switch is caught by the probe.
            if activation.is_none() {
                low.map_err(|e| os_error("Low-latency H.264 is unavailable.", &e))?;
            }
            let _ = api.SetValue(&CODECAPI_AVEncMPVGOPSize, &VARIANT::from(settings.fps * 2));
            let _ = api.SetValue(&CODECAPI_AVEncMPVDefaultBPictureCount, &VARIANT::from(0u32));

            let mut input_ids = [0u32];
            let mut output_ids = [0u32];
            let ids = match transform.GetStreamIDs(&mut input_ids, &mut output_ids) {
                Ok(()) => (input_ids[0], output_ids[0]),
                Err(_) => (0, 0),
            };

            let describe = |subtype| -> Result<_, MediaError> {
                let format = mf::video_type(subtype)?;
                format
                    .SetUINT64(&MF_MT_FRAME_SIZE, mf::pair(width, height))
                    .map_err(mf)?;
                format
                    .SetUINT64(&MF_MT_FRAME_RATE, mf::pair(settings.fps, 1))
                    .map_err(mf)?;
                format
                    .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, mf::pair(1, 1))
                    .map_err(mf)?;
                format
                    .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                    .map_err(mf)?;
                mf::set_colour(&format, colour)?;
                Ok(format)
            };
            let output = describe(&MFVideoFormat_H264)?;
            output
                .SetUINT32(&MF_MT_AVG_BITRATE, settings.bitrate)
                .map_err(mf)?;
            output
                .SetUINT32(&MF_MT_MPEG2_PROFILE, BASELINE)
                .map_err(mf)?;
            transform.SetOutputType(ids.1, &output, 0).map_err(mf)?;
            let input = describe(&MFVideoFormat_NV12)?;
            transform.SetInputType(ids.0, &input, 0).map_err(mf)?;

            let info = mf::output_info(&transform, ids.1)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0)
                .map_err(mf)?;
            transform
                .ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0)
                .map_err(mf)?;
            let mut encoder = Self {
                transform,
                api,
                events,
                _activation: activation,
                ids,
                info,
                width,
                height,
                duration: 10_000_000 / i64::from(settings.fps),
                time: 0,
                colour,
                header: Vec::new(),
                ready: VecDeque::new(),
                force_next: false,
                _apartment: apartment,
            };
            encoder.read_header();
            Ok(encoder)
        }
    }

    /// SPS and PPS as the encoder published them with its output type.
    fn read_header(&mut self) {
        // SAFETY: reading a blob into a slice that bounds the write.
        unsafe {
            let Ok(format) = self.transform.GetOutputCurrentType(self.ids.1) else {
                return;
            };
            let Ok(size) = format.GetBlobSize(&MF_MT_MPEG_SEQUENCE_HEADER) else {
                return;
            };
            if size == 0 || size >= 65536 {
                return;
            }
            let mut header = vec![0; size as usize];
            if format
                .GetBlob(&MF_MT_MPEG_SEQUENCE_HEADER, &mut header, None)
                .is_ok()
            {
                self.header = header;
            }
        }
    }

    /// Names the colour matrix in any parameter set that leaves it open, so viewers need
    /// not guess. The software encoder writes none.
    fn tag(&self, data: Vec<u8>) -> Vec<u8> {
        if !h264::contains_unit(&data, 7) {
            return data;
        }
        let mut out = Vec::with_capacity(data.len() + 16);
        for unit in h264::units(&data) {
            out.extend_from_slice(&[0, 0, 0, 1]);
            match h264::with_colour(unit, self.colour.bt709, self.colour.full) {
                Some(tagged) => out.extend(tagged),
                None => out.extend_from_slice(unit),
            }
        }
        out
    }

    /// Takes finished output into `ready`, with parameter sets ahead of every IDR.
    fn take_output(&mut self) -> Result<bool, MediaError> {
        match mf::process_output(&self.transform, self.ids.1, &self.info)? {
            Output::NeedInput => Ok(false),
            Output::Empty => Ok(true),
            Output::Changed => {
                // SAFETY: accepting the type the encoder now offers.
                unsafe {
                    let format = self
                        .transform
                        .GetOutputAvailableType(self.ids.1, 0)
                        .map_err(mf)?;
                    self.transform
                        .SetOutputType(self.ids.1, &format, 0)
                        .map_err(mf)?;
                }
                self.info = mf::output_info(&self.transform, self.ids.1)?;
                self.read_header();
                Ok(true)
            }
            Output::Sample(sample) => {
                let data = mf::with_bytes(&sample, |bytes| Ok(bytes.to_vec()))?;
                let data = self.tag(data);
                let key = h264::contains_unit(&data, 5);
                let data = if key && !h264::contains_unit(&data, 7) {
                    if self.header.is_empty() {
                        self.read_header();
                    }
                    if !h264::contains_unit(&self.header, 7) {
                        return Err(fail("The encoder did not describe its stream."));
                    }
                    [self.tag(self.header.clone()), data].concat()
                } else {
                    data
                };
                self.ready.push_back(AccessUnit { data, key });
                // More than a short backlog means nobody can keep up with it.
                if self.ready.len() > 8 {
                    return Err(fail("The video codec fell behind."));
                }
                Ok(true)
            }
        }
    }

    /// Handles queued events of an asynchronous transform without blocking.
    fn pump(&mut self) -> Result<(), MediaError> {
        for _ in 0..64 {
            let Some(events) = self.events.as_mut() else {
                return Ok(());
            };
            // SAFETY: a non-blocking read of the transform's event queue.
            let event = match unsafe { events.generator.GetEvent(MF_EVENT_FLAG_NO_WAIT) } {
                Ok(event) => event,
                Err(e) if e.code() == MF_E_NO_EVENTS_AVAILABLE => return Ok(()),
                Err(e) => return Err(mf(e)),
            };
            // SAFETY: reading a delivered event.
            let (kind, status) = unsafe { (event.GetType(), event.GetStatus()) };
            status.map_err(mf)?.ok().map_err(mf)?;
            let kind = kind.map_err(mf)?;
            if kind == METransformNeedInput.0 as u32 {
                events.need_input += 1;
            } else if kind == METransformHaveOutput.0 as u32 {
                self.take_output()?;
            }
        }
        Ok(())
    }

    fn needs_input(&self) -> bool {
        self.events.as_ref().is_none_or(|e| e.need_input > 0)
    }

    fn submit(&mut self, picture: &Picture, key: bool) -> Result<(), MediaError> {
        let (width, height, colour) = (self.width, self.height, self.colour);
        let length = width as usize * height as usize * 3 / 2;
        let sample = mf::sample_with(length, |target| {
            pixels::bgra_to_nv12(
                picture.bgra(),
                picture.width as usize * 4,
                width,
                height,
                colour,
                target,
            )
        })?;
        // SAFETY: a complete sample for the only input stream.
        unsafe {
            sample.SetSampleTime(self.time).map_err(mf)?;
            sample.SetSampleDuration(self.duration).map_err(mf)?;
            self.time += self.duration;
            if key {
                self.api
                    .SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &VARIANT::from(1u32))
                    .map_err(|e| os_error("A keyframe could not be requested.", &e))?;
            }
            self.transform
                .ProcessInput(self.ids.0, &sample, 0)
                .map_err(mf)?;
        }
        Ok(())
    }

    fn step(&mut self, picture: &Picture, key: bool) -> Result<(), MediaError> {
        if self.events.is_none() {
            self.submit(picture, key)?;
            for _ in 0..8 {
                if !self.take_output()? {
                    return Ok(());
                }
            }
            return Err(fail("The video codec did not finish the frame."));
        }
        let start = Instant::now();
        loop {
            self.pump()?;
            if self.needs_input() {
                break;
            }
            if start.elapsed() > STALL {
                return Err(fail("The video codec stopped responding."));
            }
            std::thread::sleep(Duration::from_micros(500));
        }
        self.submit(picture, key)?;
        if let Some(events) = self.events.as_mut() {
            events.need_input -= 1;
        }
        let submitted = Instant::now();
        let patience =
            Duration::from_nanos(self.duration as u64 * 200).max(Duration::from_millis(20));
        loop {
            self.pump()?;
            if !self.ready.is_empty() || (self.needs_input() && submitted.elapsed() > patience) {
                return Ok(());
            }
            if submitted.elapsed() > STALL {
                return Err(fail("The video codec stopped responding."));
            }
            std::thread::sleep(Duration::from_micros(500));
        }
    }
}

impl VideoEncoder for Encoder {
    /// The picture must be the encoder's size, or one pixel more on an odd side.
    fn encode(
        &mut self,
        picture: &Picture,
        key: bool,
        out: &mut AccessUnit,
    ) -> Result<bool, MediaError> {
        if !(self.width..=self.width + 1).contains(&picture.width)
            || !(self.height..=self.height + 1).contains(&picture.height)
        {
            return Err(fail("The picture does not match the encoder size."));
        }
        let key = key || std::mem::take(&mut self.force_next);
        self.step(picture, key)?;
        match self.ready.pop_front() {
            Some(unit) => {
                *out = unit;
                Ok(true)
            }
            None => Ok(false),
        }
    }

    fn set_bitrate(&mut self, bitrate: u32) -> Result<(), MediaError> {
        let bitrate = bitrate.clamp(MIN_BITRATE, MAX_BITRATE);
        // SAFETY: a documented dynamic property with a VT_UI4 value.
        unsafe {
            self.api
                .SetValue(&CODECAPI_AVEncCommonMeanBitRate, &VARIANT::from(bitrate))
        }
        .map_err(|e| os_error("The bitrate could not be changed.", &e))
    }
}

impl Drop for Encoder {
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
