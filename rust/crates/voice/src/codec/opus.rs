//! Thin safe wrappers over libopus. Encode and decode work in caller buffers and do
//! not allocate.

use super::RATE;
use opusic_sys as sys;
use std::ptr::NonNull;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OpusError {
    #[error("Could not initialize Opus.")]
    Init,
    #[error("Opus rejected the audio.")]
    Codec,
}

/// A VoIP encoder at 48 kHz, complexity 5.
pub struct Encoder {
    raw: NonNull<sys::OpusEncoder>,
    channels: usize,
    bitrate: i32,
}

// SAFETY: the state is self-contained and only used through `&mut self`.
unsafe impl Send for Encoder {}

impl Encoder {
    pub fn new(channels: usize, bitrate: i32) -> Result<Self, OpusError> {
        if !(1..=2).contains(&channels) {
            return Err(OpusError::Init);
        }
        let mut error = 0;
        // SAFETY: valid rate, channel count, application and out-pointer.
        let raw = unsafe {
            sys::opus_encoder_create(
                RATE as i32,
                channels as i32,
                sys::OPUS_APPLICATION_VOIP,
                &mut error,
            )
        };
        let raw = NonNull::new(raw)
            .filter(|_| error == 0)
            .ok_or(OpusError::Init)?;
        let mut encoder = Self {
            raw,
            channels,
            bitrate: 0,
        };
        encoder.set_bitrate(bitrate)?;
        // SAFETY: a set request takes one int by value.
        unsafe {
            sys::opus_encoder_ctl(raw.as_ptr(), sys::OPUS_SET_COMPLEXITY_REQUEST, 5i32);
        }
        Ok(encoder)
    }

    pub fn bitrate(&self) -> i32 {
        self.bitrate
    }

    pub fn set_bitrate(&mut self, bitrate: i32) -> Result<(), OpusError> {
        if bitrate == self.bitrate {
            return Ok(());
        }
        // SAFETY: a set request takes one int by value.
        let code = unsafe {
            sys::opus_encoder_ctl(self.raw.as_ptr(), sys::OPUS_SET_BITRATE_REQUEST, bitrate)
        };
        if code != 0 {
            return Err(OpusError::Codec);
        }
        self.bitrate = bitrate;
        Ok(())
    }

    /// Encoder delay in samples per channel.
    pub fn lookahead(&mut self) -> u32 {
        let mut value = 0i32;
        // SAFETY: a get request takes one int pointer.
        unsafe {
            sys::opus_encoder_ctl(
                self.raw.as_ptr(),
                sys::OPUS_GET_LOOKAHEAD_REQUEST,
                &mut value as *mut i32,
            );
        }
        value.max(0) as u32
    }

    pub fn reset(&mut self) {
        // SAFETY: the reset request takes no argument.
        unsafe {
            sys::opus_encoder_ctl(self.raw.as_ptr(), sys::OPUS_RESET_STATE);
        }
    }

    /// Encodes one whole frame of interleaved PCM, returning the bytes written.
    pub fn encode(&mut self, pcm: &[i16], out: &mut [u8]) -> Result<usize, OpusError> {
        let frame = pcm.len() / self.channels;
        // SAFETY: `pcm` holds `frame * channels` samples and `out` is writable for its
        // length. libopus rejects unsupported frame sizes.
        let written = unsafe {
            sys::opus_encode(
                self.raw.as_ptr(),
                pcm.as_ptr(),
                frame as i32,
                out.as_mut_ptr(),
                out.len().min(super::MAX_OPUS) as i32,
            )
        };
        usize::try_from(written)
            .ok()
            .filter(|&n| n > 0)
            .ok_or(OpusError::Codec)
    }
}

impl Drop for Encoder {
    fn drop(&mut self) {
        // SAFETY: created by `opus_encoder_create` and destroyed once.
        unsafe { sys::opus_encoder_destroy(self.raw.as_ptr()) }
    }
}

/// A stereo decoder at 48 kHz.
pub struct Decoder {
    raw: NonNull<sys::OpusDecoder>,
}

// SAFETY: as for `Encoder`.
unsafe impl Send for Decoder {}

impl Decoder {
    pub fn new() -> Result<Self, OpusError> {
        let mut error = 0;
        // SAFETY: valid rate, channel count and out-pointer.
        let raw = unsafe { sys::opus_decoder_create(RATE as i32, 2, &mut error) };
        NonNull::new(raw)
            .filter(|_| error == 0)
            .map(|raw| Self { raw })
            .ok_or(OpusError::Init)
    }

    /// Decodes a packet, or conceals a lost one when `packet` is `None`, into
    /// interleaved stereo. Returns samples per channel.
    pub fn decode(
        &mut self,
        packet: Option<&[u8]>,
        out: &mut [i16],
        frame: usize,
    ) -> Result<usize, OpusError> {
        let frame = frame.min(out.len() / 2);
        let (data, length) = match packet {
            Some(bytes) if !bytes.is_empty() => (bytes.as_ptr(), bytes.len() as i32),
            _ => (std::ptr::null(), 0),
        };
        // SAFETY: `out` holds at least `frame * 2` samples; a null packet requests
        // loss concealment.
        let decoded = unsafe {
            sys::opus_decode(
                self.raw.as_ptr(),
                data,
                length,
                out.as_mut_ptr(),
                frame as i32,
                0,
            )
        };
        usize::try_from(decoded).map_err(|_| OpusError::Codec)
    }

    pub fn reset(&mut self) {
        // SAFETY: the reset request takes no argument.
        unsafe {
            sys::opus_decoder_ctl(self.raw.as_ptr(), sys::OPUS_RESET_STATE);
        }
    }
}

impl Drop for Decoder {
    fn drop(&mut self) {
        // SAFETY: created by `opus_decoder_create` and destroyed once.
        unsafe { sys::opus_decoder_destroy(self.raw.as_ptr()) }
    }
}
