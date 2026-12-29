//! Small wrappers over Media Foundation samples and media types.

use crate::pixels::Colour;
use crate::{fail, os_error};
use aaacord_types::media::MediaError;
use std::mem::ManuallyDrop;
use windows::Win32::Media::MediaFoundation::{
    IMFMediaBuffer, IMFMediaType, IMFSample, IMFTransform, MF_E_TRANSFORM_NEED_MORE_INPUT,
    MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_MAJOR_TYPE, MF_MT_SUBTYPE, MF_MT_TRANSFER_FUNCTION,
    MF_MT_VIDEO_NOMINAL_RANGE, MF_MT_VIDEO_PRIMARIES, MF_MT_YUV_MATRIX,
    MFCreateAlignedMemoryBuffer, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample,
    MFMediaType_Video, MFNominalRange_0_255, MFNominalRange_16_235, MFT_OUTPUT_DATA_BUFFER,
    MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_INFO,
    MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoPrimaries_BT709, MFVideoPrimaries_SMPTE170M,
    MFVideoTransFunc_709, MFVideoTransferMatrix_BT601, MFVideoTransferMatrix_BT709,
};
use windows::core::GUID;

pub(crate) const MAX_BUFFER: usize = 32 * 1024 * 1024;
const FAILED: &str = "The video codec failed.";

pub(crate) fn mf(error: windows::core::Error) -> MediaError {
    os_error(FAILED, &error)
}

pub(crate) fn pair(high: u32, low: u32) -> u64 {
    (u64::from(high) << 32) | u64::from(low)
}

pub(crate) fn video_type(subtype: &GUID) -> Result<IMFMediaType, MediaError> {
    // SAFETY: plain attribute writes on a new object.
    unsafe {
        let format = MFCreateMediaType().map_err(mf)?;
        format
            .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video)
            .map_err(mf)?;
        format.SetGUID(&MF_MT_SUBTYPE, subtype).map_err(mf)?;
        Ok(format)
    }
}

pub(crate) fn set_colour(format: &IMFMediaType, colour: Colour) -> Result<(), MediaError> {
    let matrix = if colour.bt709 {
        MFVideoTransferMatrix_BT709
    } else {
        MFVideoTransferMatrix_BT601
    };
    let primaries = if colour.bt709 {
        MFVideoPrimaries_BT709
    } else {
        MFVideoPrimaries_SMPTE170M
    };
    let range = if colour.full {
        MFNominalRange_0_255
    } else {
        MFNominalRange_16_235
    };
    // SAFETY: plain attribute writes.
    unsafe {
        format
            .SetUINT32(&MF_MT_YUV_MATRIX, matrix.0 as u32)
            .map_err(mf)?;
        format
            .SetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE, range.0 as u32)
            .map_err(mf)?;
        format
            .SetUINT32(&MF_MT_VIDEO_PRIMARIES, primaries.0 as u32)
            .map_err(mf)?;
        format
            .SetUINT32(&MF_MT_TRANSFER_FUNCTION, MFVideoTransFunc_709.0 as u32)
            .map_err(mf)?;
    }
    Ok(())
}

/// What a media type says about colour, else the convention for its size.
pub(crate) fn colour_of(format: &IMFMediaType, height: u32) -> Colour {
    let mut colour = Colour::for_height(height);
    // SAFETY: attribute reads that fail when absent.
    unsafe {
        if let Ok(matrix) = format.GetUINT32(&MF_MT_YUV_MATRIX) {
            if matrix == MFVideoTransferMatrix_BT709.0 as u32 {
                colour.bt709 = true;
            } else if matrix == MFVideoTransferMatrix_BT601.0 as u32 {
                colour.bt709 = false;
            }
        }
        if let Ok(range) = format.GetUINT32(&MF_MT_VIDEO_NOMINAL_RANGE) {
            colour.full = range == MFNominalRange_0_255.0 as u32;
        }
    }
    colour
}

fn buffer(size: usize, alignment: u32) -> Result<IMFMediaBuffer, MediaError> {
    if size == 0 || size > MAX_BUFFER {
        return Err(fail("Invalid video buffer."));
    }
    // SAFETY: the size is bounded above.
    unsafe {
        if alignment > 1 {
            MFCreateAlignedMemoryBuffer(size as u32, alignment - 1)
        } else {
            MFCreateMemoryBuffer(size as u32)
        }
    }
    .map_err(mf)
}

/// Writes `length` bytes into a new buffer with `fill`, so input is not copied twice.
pub(crate) fn sample_with(
    length: usize,
    fill: impl FnOnce(&mut [u8]) -> bool,
) -> Result<IMFSample, MediaError> {
    let target = buffer(length, 0)?;
    // SAFETY: Lock returns a writable region of at least the requested capacity, valid
    // until Unlock, and the slice does not outlive it.
    unsafe {
        let mut data = std::ptr::null_mut();
        let mut capacity = 0;
        target
            .Lock(&mut data, Some(&mut capacity), None)
            .map_err(mf)?;
        let ok = (capacity as usize) >= length
            && !data.is_null()
            && fill(std::slice::from_raw_parts_mut(data, length));
        target.Unlock().map_err(mf)?;
        if !ok {
            return Err(fail("Invalid video buffer."));
        }
        target.SetCurrentLength(length as u32).map_err(mf)?;
        let sample = MFCreateSample().map_err(mf)?;
        sample.AddBuffer(&target).map_err(mf)?;
        Ok(sample)
    }
}

/// Reads a sample's bytes as one contiguous run.
pub(crate) fn with_bytes<T>(
    sample: &IMFSample,
    read: impl FnOnce(&[u8]) -> Result<T, MediaError>,
) -> Result<T, MediaError> {
    // SAFETY: the locked region holds `length` initialised bytes until Unlock.
    unsafe {
        let source = sample.ConvertToContiguousBuffer().map_err(mf)?;
        let mut data = std::ptr::null_mut();
        let mut length = 0;
        source
            .Lock(&mut data, None, Some(&mut length))
            .map_err(mf)?;
        let result = if data.is_null() || length == 0 || length as usize > MAX_BUFFER {
            Err(fail("Invalid video frame size."))
        } else {
            read(std::slice::from_raw_parts(data, length as usize))
        };
        source.Unlock().map_err(mf)?;
        result
    }
}

pub(crate) fn output_info(
    transform: &IMFTransform,
    stream: u32,
) -> Result<MFT_OUTPUT_STREAM_INFO, MediaError> {
    // SAFETY: the stream id belongs to this transform.
    let info = unsafe { transform.GetOutputStreamInfo(stream) }.map_err(mf)?;
    if info.cbSize as usize > MAX_BUFFER {
        return Err(fail("Unsupported video buffer size."));
    }
    Ok(info)
}

pub(crate) enum Output {
    Sample(IMFSample),
    Empty,
    NeedInput,
    Changed,
}

/// One ProcessOutput call, allocating the sample when the transform does not.
pub(crate) fn process_output(
    transform: &IMFTransform,
    stream: u32,
    info: &MFT_OUTPUT_STREAM_INFO,
) -> Result<Output, MediaError> {
    let provides = info.dwFlags
        & (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32
        != 0;
    let sample = if provides {
        None
    } else {
        let target = buffer(info.cbSize as usize, info.cbAlignment)?;
        // SAFETY: attaching a new buffer to a new sample.
        unsafe {
            let sample = MFCreateSample().map_err(mf)?;
            sample.AddBuffer(&target).map_err(mf)?;
            Some(sample)
        }
    };
    let mut buffers = [MFT_OUTPUT_DATA_BUFFER {
        dwStreamID: stream,
        pSample: ManuallyDrop::new(sample),
        dwStatus: 0,
        pEvents: ManuallyDrop::new(None),
    }];
    let mut status = 0;
    // SAFETY: one output entry whose interfaces are released below on every path.
    let result = unsafe { transform.ProcessOutput(0, &mut buffers, &mut status) };
    let [entry] = buffers;
    let sample = ManuallyDrop::into_inner(entry.pSample);
    drop(ManuallyDrop::into_inner(entry.pEvents));
    match result {
        Ok(()) => Ok(sample.map_or(Output::Empty, Output::Sample)),
        Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(Output::NeedInput),
        Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => Ok(Output::Changed),
        Err(e) => Err(mf(e)),
    }
}
