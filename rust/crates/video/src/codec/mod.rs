//! `VideoCodecs` through Media Foundation.

pub(crate) mod decoder;
pub(crate) mod encoder;
pub(crate) mod mf;
#[cfg(test)]
mod tests;

use crate::com::Apartment;
use crate::h264;
use aaacord_types::media::{EncoderSettings, MediaError, VideoCodecs, VideoDecoder, VideoEncoder};

pub(crate) const MIN_BITRATE: u32 = 64_000;
pub(crate) const MAX_BITRATE: u32 = 20_000_000;
const MIN_SIDE: u32 = 34;

/// Which H.264 encoder to use. Decoding is always the inbox software decoder.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum EncoderPreference {
    /// The inbox transform, as the C# client uses.
    #[default]
    Software,
    /// A hardware transform, or an error.
    Hardware,
    /// Hardware when it produces output, else software.
    Auto,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct MediaFoundationCodecs {
    pub preference: EncoderPreference,
}

/// The size an encoder made for `width x height` produces: even, rounded down. `None` when
/// the encoder would refuse it.
pub fn encoded_size(width: u32, height: u32) -> Option<(u32, u32)> {
    let (w, h) = (width & !1, height & !1);
    let fits = (MIN_SIDE..=h264::MAX_SIDE).contains(&w)
        && (MIN_SIDE..=h264::MAX_SIDE).contains(&h)
        && u64::from(w) * u64::from(h) <= h264::MAX_AREA;
    fits.then_some((w, h))
}

/// Whether Windows lists a hardware H.264 encoder.
pub fn hardware_encoder_present() -> bool {
    Apartment::media().is_ok_and(|_apartment| !encoder::hardware_activations().is_empty())
}

impl VideoCodecs for MediaFoundationCodecs {
    fn encoder(&self, settings: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
        encoder::check(settings)?;
        Ok(match self.preference {
            EncoderPreference::Software => Box::new(encoder::Encoder::software(settings)?),
            EncoderPreference::Hardware => Box::new(encoder::Encoder::hardware(settings)?),
            EncoderPreference::Auto => match encoder::Encoder::hardware(settings) {
                Ok(encoder) => Box::new(encoder),
                Err(_) => Box::new(encoder::Encoder::software(settings)?),
            },
        })
    }

    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError> {
        Ok(Box::new(decoder::Decoder::new()?))
    }
}
