//! A Media Foundation source reader: NV12 pictures and 48 kHz stereo PCM.

use super::bytes::Memory;
use super::{MAX_BYTES, MediaSource};
use crate::codec::mf;
use crate::pixels::{self, Colour, Nv12, Pool};
use crate::{fail, os_error};
use aaacord_types::media::{MAX_PIXELS, MediaError, Picture};
use std::io::Read;
use std::time::Duration;
use windows::Win32::Media::MediaFoundation::{
    IMFAttributes, IMFByteStream, IMFMediaType, IMFSample, IMFSourceReader, MF_ACCESSMODE_READ,
    MF_BYTESTREAM_CONTENT_TYPE, MF_FILEFLAGS_NONE, MF_MT_AUDIO_AVG_BYTES_PER_SECOND,
    MF_MT_AUDIO_BITS_PER_SAMPLE, MF_MT_AUDIO_BLOCK_ALIGNMENT, MF_MT_AUDIO_NUM_CHANNELS,
    MF_MT_AUDIO_SAMPLES_PER_SECOND, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_MT_VIDEO_ROTATION,
    MF_OPENMODE_FAIL_IF_NOT_EXIST, MF_PD_DURATION, MF_SOURCE_READER_ALL_STREAMS,
    MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING, MF_SOURCE_READER_FIRST_AUDIO_STREAM,
    MF_SOURCE_READER_FIRST_VIDEO_STREAM, MF_SOURCE_READER_MEDIASOURCE,
    MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED, MF_SOURCE_READERF_ENDOFSTREAM,
    MF_SOURCE_READERF_ERROR, MFAudioFormat_PCM, MFCreateAttributes, MFCreateFile,
    MFCreateMFByteStreamOnStream, MFCreateMediaType, MFCreateSourceReaderFromByteStream,
    MFMediaType_Audio, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::StructuredStorage::PROPVARIANT;
use windows::core::{GUID, HSTRING, Interface};

const UNAVAILABLE: &str = "Video unavailable.";
const TOO_LARGE: &str = "The video is too large to play.";
const VIDEO: u32 = MF_SOURCE_READER_FIRST_VIDEO_STREAM.0 as u32;
const AUDIO: u32 = MF_SOURCE_READER_FIRST_AUDIO_STREAM.0 as u32;
const MAX_SIDE: u32 = 8192;

fn failed(error: windows::core::Error) -> MediaError {
    os_error(UNAVAILABLE, &error)
}

/// The container, from its first bytes. Only the MP4 family and Matroska/WebM reach the
/// system parsers.
pub(crate) fn content_type(start: &[u8]) -> Option<&'static str> {
    if start.starts_with(&[0x1a, 0x45, 0xdf, 0xa3]) {
        return Some("video/webm");
    }
    let atom = start.get(4..8)?;
    // QuickTime files need not begin with `ftyp`.
    [b"ftyp", b"moov", b"mdat", b"wide", b"free", b"skip"]
        .iter()
        .any(|a| atom == *a)
        .then_some("video/mp4")
}

fn byte_stream(source: &MediaSource) -> Result<IMFByteStream, MediaError> {
    let unsupported = || fail("Unsupported video type.");
    let (stream, kind) = match source {
        MediaSource::Memory(data) => {
            if data.len() as u64 > MAX_BYTES {
                return Err(fail(TOO_LARGE));
            }
            let kind = content_type(data).ok_or_else(unsupported)?;
            // SAFETY: the stream owns its reference to the buffer.
            let stream = unsafe { MFCreateMFByteStreamOnStream(&Memory::stream(data.clone())) }
                .map_err(failed)?;
            (stream, kind)
        }
        MediaSource::File(path) => {
            let mut file = std::fs::File::open(path).map_err(|_| fail(UNAVAILABLE))?;
            let length = file.metadata().map_err(|_| fail(UNAVAILABLE))?.len();
            if length > MAX_BYTES {
                return Err(fail(TOO_LARGE));
            }
            let mut start = [0; 12];
            file.read_exact(&mut start).map_err(|_| unsupported())?;
            let kind = content_type(&start).ok_or_else(unsupported)?;
            drop(file);
            // SAFETY: opening an existing file for reading.
            let stream = unsafe {
                MFCreateFile(
                    MF_ACCESSMODE_READ,
                    MF_OPENMODE_FAIL_IF_NOT_EXIST,
                    MF_FILEFLAGS_NONE,
                    &HSTRING::from(path.as_path()),
                )
            }
            .map_err(failed)?;
            (stream, kind)
        }
    };
    if let Ok(attributes) = stream.cast::<IMFAttributes>() {
        // SAFETY: a string attribute; the hint picks the parser.
        unsafe { attributes.SetString(&MF_BYTESTREAM_CONTENT_TYPE, &HSTRING::from(kind)) }
            .map_err(failed)?;
    }
    Ok(stream)
}

#[derive(Clone, Copy)]
struct Format {
    stride: usize,
    surface: u32,
    left: u32,
    top: u32,
    width: u32,
    height: u32,
    colour: Colour,
    /// Degrees clockwise the decoded frame must be turned to be seen upright.
    turn: u32,
}

fn frame_size(format: &IMFMediaType) -> Result<(u32, u32), MediaError> {
    // SAFETY: an attribute read.
    let size = unsafe { format.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(failed)?;
    let (width, height) = ((size >> 32) as u32, size as u32);
    if width == 0
        || height == 0
        || width > MAX_SIDE
        || height > MAX_SIDE
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(fail(TOO_LARGE));
    }
    Ok((width, height))
}

pub(crate) struct Frame {
    pub at: Duration,
    pub length: Duration,
    sample: IMFSample,
}

pub(crate) struct Reader {
    reader: IMFSourceReader,
    format: Format,
    pool: Pool,
    pub duration: Option<Duration>,
    pub has_audio: bool,
}

fn ticks(value: i64) -> Duration {
    Duration::from_nanos(u64::try_from(value).unwrap_or(0).saturating_mul(100))
}

impl Reader {
    pub fn open(source: &MediaSource, want_audio: bool) -> Result<Self, MediaError> {
        // A video processor copies every frame, so it is only brought in for a decoder that
        // cannot produce NV12 itself, as with 10-bit video.
        let (reader, format) =
            Self::open_video(source, false).or_else(|_| Self::open_video(source, true))?;
        // SAFETY: further setup of the reader just made.
        unsafe {
            let has_audio = want_audio && Self::select_audio(&reader).is_ok();
            if !has_audio {
                let _ = reader.SetStreamSelection(AUDIO, false);
            }
            let duration = reader
                .GetPresentationAttribute(MF_SOURCE_READER_MEDIASOURCE.0 as u32, &MF_PD_DURATION)
                .ok()
                .and_then(|value| u64::try_from(&value).ok())
                .filter(|&value| value > 0)
                .map(|value| ticks(i64::try_from(value).unwrap_or(i64::MAX)));
            Ok(Self {
                reader,
                format,
                pool: Pool::default(),
                duration,
                has_audio,
            })
        }
    }

    fn open_video(
        source: &MediaSource,
        processed: bool,
    ) -> Result<(IMFSourceReader, Format), MediaError> {
        let stream = byte_stream(source)?;
        // SAFETY: standard source reader setup; every object is owned here.
        unsafe {
            let mut attributes = None;
            MFCreateAttributes(&mut attributes, 1).map_err(failed)?;
            let attributes = attributes.ok_or_else(|| fail(UNAVAILABLE))?;
            attributes
                .SetUINT32(
                    &MF_SOURCE_READER_ENABLE_ADVANCED_VIDEO_PROCESSING,
                    u32::from(processed),
                )
                .map_err(failed)?;
            let reader =
                MFCreateSourceReaderFromByteStream(&stream, &attributes).map_err(failed)?;
            reader
                .SetStreamSelection(MF_SOURCE_READER_ALL_STREAMS.0 as u32, false)
                .map_err(failed)?;
            reader.SetStreamSelection(VIDEO, true).map_err(failed)?;
            // The declared size is checked before a decoder is asked to produce it.
            let native = reader.GetNativeMediaType(VIDEO, 0).map_err(failed)?;
            frame_size(&native)?;
            let turn = native
                .GetUINT32(&MF_MT_VIDEO_ROTATION)
                .ok()
                .filter(|t| matches!(t, 90 | 180 | 270))
                .unwrap_or(0);
            let wanted = mf::video_type(&MFVideoFormat_NV12)?;
            reader
                .SetCurrentMediaType(VIDEO, None, &wanted)
                .map_err(failed)?;
            let format = Self::read_format(&reader, turn)?;
            Ok((reader, format))
        }
    }

    fn select_audio(reader: &IMFSourceReader) -> windows::core::Result<()> {
        // SAFETY: describing the PCM wanted from the reader's decoder and resampler.
        unsafe {
            reader.SetStreamSelection(AUDIO, true)?;
            let format = MFCreateMediaType()?;
            format.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)?;
            format.SetGUID(&MF_MT_SUBTYPE, &MFAudioFormat_PCM)?;
            format.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2)?;
            format.SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)?;
            format.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16)?;
            format.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4)?;
            format.SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, 192_000)?;
            reader.SetCurrentMediaType(AUDIO, None, &format)?;
            let current = reader.GetCurrentMediaType(AUDIO)?;
            // Anything else would play at the wrong speed.
            if current.GetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND)? != 48_000
                || current.GetUINT32(&MF_MT_AUDIO_NUM_CHANNELS)? != 2
                || current.GetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE)? != 16
            {
                return Err(windows::core::Error::empty());
            }
        }
        Ok(())
    }

    fn read_format(reader: &IMFSourceReader, turn: u32) -> Result<Format, MediaError> {
        // SAFETY: attribute reads on the current output type.
        unsafe {
            let format = reader.GetCurrentMediaType(VIDEO).map_err(failed)?;
            let (width, surface) = frame_size(&format)?;
            let stride = format.GetUINT32(&MF_MT_DEFAULT_STRIDE).unwrap_or(width);
            if stride < width || stride > 4 * MAX_SIDE {
                return Err(fail(UNAVAILABLE));
            }
            let (mut left, mut top, mut w, mut h) = (0, 0, width, surface);
            let mut area = [0u8; 16];
            if format
                .GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut area, None)
                .is_ok()
            {
                let int = |at: usize| {
                    u32::from_le_bytes([area[at], area[at + 1], area[at + 2], area[at + 3]])
                };
                let offset =
                    |at: usize| u32::from(u16::from_le_bytes([area[at + 2], area[at + 3]]));
                let (x, y, cx, cy) = (offset(0), offset(4), int(8), int(12));
                if cx > 0
                    && cy > 0
                    && x.checked_add(cx).is_some_and(|v| v <= width)
                    && y.checked_add(cy).is_some_and(|v| v <= surface)
                {
                    (left, top, w, h) = (x & !1, y & !1, cx, cy);
                }
            }
            Ok(Format {
                stride: stride as usize,
                surface,
                left,
                top,
                width: w,
                height: h,
                colour: mf::colour_of(&format, h),
                turn,
            })
        }
    }

    fn read(&mut self, stream: u32) -> Result<Option<(i64, IMFSample)>, MediaError> {
        // Empty reads happen around format changes and gaps, never many times in a row.
        for _ in 0..64 {
            let (mut flags, mut at, mut sample) = (0u32, 0i64, None);
            // SAFETY: a synchronous read with valid out-parameters.
            unsafe {
                self.reader
                    .ReadSample(
                        stream,
                        0,
                        None,
                        Some(&mut flags),
                        Some(&mut at),
                        Some(&mut sample),
                    )
                    .map_err(failed)?;
            }
            if flags & MF_SOURCE_READERF_ERROR.0 as u32 != 0 {
                return Err(fail(UNAVAILABLE));
            }
            if stream == VIDEO && flags & MF_SOURCE_READERF_CURRENTMEDIATYPECHANGED.0 as u32 != 0 {
                self.format = Self::read_format(&self.reader, self.format.turn)?;
            }
            if let Some(sample) = sample {
                return Ok(Some((at, sample)));
            }
            if flags & MF_SOURCE_READERF_ENDOFSTREAM.0 as u32 != 0 {
                return Ok(None);
            }
        }
        Err(fail(UNAVAILABLE))
    }

    /// The next frame, or `None` at the end.
    pub fn video(&mut self) -> Result<Option<Frame>, MediaError> {
        let Some((at, sample)) = self.read(VIDEO)? else {
            return Ok(None);
        };
        // SAFETY: an attribute read; absent for some containers.
        let length = unsafe { sample.GetSampleDuration() }.map_or(Duration::ZERO, ticks);
        Ok(Some(Frame {
            at: ticks(at),
            length,
            sample,
        }))
    }

    /// Converts a frame, its longer side at most `limit`.
    pub fn picture(&mut self, frame: &Frame, limit: u32) -> Result<Picture, MediaError> {
        let format = self.format;
        let factor = (f64::from(limit) / f64::from(format.width.max(format.height))).min(1.0);
        let width = (f64::from(format.width) * factor)
            .round_ties_even()
            .max(1.0) as u32;
        let height = (f64::from(format.height) * factor)
            .round_ties_even()
            .max(1.0) as u32;
        mf::with_bytes(&frame.sample, |data| {
            let view = Nv12 {
                data,
                stride: format.stride,
                surface: format.surface as usize,
                left: format.left as usize,
                top: format.top as usize,
                width: format.width as usize,
                height: format.height as usize,
            };
            pixels::nv12_picture(&mut self.pool, view, format.colour, width, height)
                .and_then(|picture| pixels::turned(picture, format.turn))
                .ok_or_else(|| fail("Truncated video frame."))
        })
    }

    /// Lets go of spare picture buffers, for a player that has stopped.
    pub fn release(&mut self) {
        self.pool = Pool::default();
    }

    /// Appends the next stretch of sound to `out` and returns when it starts; `None` at
    /// the end.
    pub fn audio(&mut self, out: &mut Vec<i16>) -> Result<Option<Duration>, MediaError> {
        let Some((at, sample)) = self.read(AUDIO)? else {
            return Ok(None);
        };
        mf::with_bytes(&sample, |data| {
            out.extend(
                data.as_chunks::<4>()
                    .0
                    .iter()
                    .flat_map(|f| [[f[0], f[1]], [f[2], f[3]]])
                    .map(i16::from_le_bytes),
            );
            Ok(())
        })?;
        Ok(Some(ticks(at)))
    }

    /// Moves to the keyframe at or before `to`.
    pub fn seek(&mut self, to: Duration) -> Result<(), MediaError> {
        let ticks = i64::try_from(to.as_nanos() / 100).unwrap_or(i64::MAX);
        let position = PROPVARIANT::from(ticks);
        // SAFETY: the null GUID means 100 ns units.
        unsafe { self.reader.SetCurrentPosition(&GUID::zeroed(), &position) }.map_err(failed)
    }
}
