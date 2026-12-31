//! `VideoCodecs` through Media Foundation.

use super::{decoder, encoder};
use crate::com::Apartment;
use aaacord_types::media::{EncoderSettings, MediaError, VideoCodecs, VideoDecoder, VideoEncoder};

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
