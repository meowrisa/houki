//! The codec half of a stream, run on a thread of its own: codecs are created, used
//! and dropped there. Jobs and results move the same buffers back and forth.

use aaacord_types::media::{
    AccessUnit, EncoderSettings, MediaError, Picture, VideoCodecs, VideoDecoder, VideoEncoder,
};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Failures in a row before a viewer gives up on a source.
const DECODE_RETRIES: u32 = 3;

#[derive(Debug)]
pub struct EncodeJob {
    pub(crate) picture: Picture,
    pub(crate) settings: EncoderSettings,
    pub(crate) key: bool,
    pub(crate) unit: AccessUnit,
}

impl EncodeJob {
    pub fn settings(&self) -> EncoderSettings {
        self.settings
    }

    /// A keyframe was asked for.
    pub fn key(&self) -> bool {
        self.key
    }
}

#[derive(Debug)]
pub struct Encoded {
    pub(crate) unit: AccessUnit,
    pub(crate) result: Result<bool, MediaError>,
}

/// Scales `picture` to the encoder size. Captured pictures usually already match.
fn resize(picture: &Picture, width: u32, height: u32) -> Option<Picture> {
    let (from_width, from_height) = (picture.width as usize, picture.height as usize);
    let source = picture.bgra();
    let mut out = vec![0u8; width as usize * height as usize * 4];
    // Bilinear in 16.16 fixed point, sampling pixel centres.
    let step_x = ((from_width as u64) << 16) / u64::from(width.max(1));
    let step_y = ((from_height as u64) << 16) / u64::from(height.max(1));
    let place = |index: usize, step: u64, limit: usize| {
        let at = (index as u64 * step + step / 2).saturating_sub(1 << 15);
        let low = ((at >> 16) as usize).min(limit - 1);
        (low, (low + 1).min(limit - 1), (at >> 8) as u32 & 255)
    };
    for (y, row) in out.chunks_exact_mut(width as usize * 4).enumerate() {
        let (top, bottom, fy) = place(y, step_y, from_height);
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let (left, right, fx) = place(x, step_x, from_width);
            for (channel, value) in pixel.iter_mut().enumerate() {
                let sample =
                    |x: usize, y: usize| u32::from(source[(y * from_width + x) * 4 + channel]);
                let upper = sample(left, top) * (256 - fx) + sample(right, top) * fx;
                let lower = sample(left, bottom) * (256 - fx) + sample(right, bottom) * fx;
                *value = ((upper * (256 - fy) + lower * fy) >> 16) as u8;
            }
        }
    }
    Picture::new(width, height, out)
}

pub struct EncodeWorker {
    codecs: Arc<dyn VideoCodecs>,
    encoder: Option<(Box<dyn VideoEncoder>, EncoderSettings)>,
    /// The last scaled picture, so a static window is scaled once.
    fitted: Option<(Picture, Picture)>,
}

impl EncodeWorker {
    pub fn new(codecs: Arc<dyn VideoCodecs>) -> Self {
        Self {
            codecs,
            encoder: None,
            fitted: None,
        }
    }

    pub fn run(&mut self, job: EncodeJob) -> Encoded {
        let EncodeJob {
            picture,
            settings,
            key,
            mut unit,
        } = job;
        unit.data.clear();
        unit.key = false;
        let result = self.encode(picture, settings, key, &mut unit);
        Encoded { unit, result }
    }

    fn encode(
        &mut self,
        picture: Picture,
        settings: EncoderSettings,
        mut key: bool,
        unit: &mut AccessUnit,
    ) -> Result<bool, MediaError> {
        let picture = if (picture.width, picture.height) == (settings.width, settings.height) {
            self.fitted = None;
            picture
        } else {
            match &self.fitted {
                Some((source, scaled))
                    if Arc::ptr_eq(source.bgra(), picture.bgra())
                        && (scaled.width, scaled.height) == (settings.width, settings.height) =>
                {
                    scaled.clone()
                }
                _ => {
                    let scaled = resize(&picture, settings.width, settings.height)
                        .ok_or_else(|| MediaError("Unsupported capture size.".into()))?;
                    self.fitted = Some((picture, scaled.clone()));
                    scaled
                }
            }
        };
        let keep = self.encoder.as_mut().is_some_and(|(encoder, current)| {
            let same = (current.width, current.height, current.fps)
                == (settings.width, settings.height, settings.fps);
            same && (current.bitrate == settings.bitrate
                || encoder.set_bitrate(settings.bitrate).is_ok())
        });
        if !keep {
            self.encoder = None;
            self.encoder = Some((self.codecs.encoder(settings)?, settings));
            key = true;
        }
        let Some((encoder, current)) = &mut self.encoder else {
            return Ok(false);
        };
        *current = settings;
        encoder.encode(&picture, key, unit)
    }
}

#[derive(Debug)]
pub struct DecodeJob {
    pub(crate) unit: AccessUnit,
    pub(crate) version: u64,
}

#[derive(Debug)]
pub enum Decode {
    Picture(Picture),
    Nothing,
    /// The decoder was dropped and needs a keyframe.
    NeedKey,
    Failed(MediaError),
}

#[derive(Debug)]
pub struct Decoded {
    pub(crate) unit: AccessUnit,
    pub(crate) version: u64,
    pub(crate) outcome: Decode,
}

pub struct DecodeWorker {
    codecs: Arc<dyn VideoCodecs>,
    decoder: Option<Box<dyn VideoDecoder>>,
    /// The viewer's current source generation.
    current: Arc<AtomicU64>,
    version: u64,
    failures: u32,
}

impl DecodeWorker {
    /// `current` comes from [`super::StreamSession::decode_version`].
    pub fn new(codecs: Arc<dyn VideoCodecs>, current: Arc<AtomicU64>) -> Self {
        Self {
            codecs,
            decoder: None,
            current,
            version: 0,
            failures: 0,
        }
    }

    pub fn run(&mut self, job: DecodeJob) -> Decoded {
        let outcome = self.decode(&job);
        Decoded {
            unit: job.unit,
            version: job.version,
            outcome,
        }
    }

    fn decode(&mut self, job: &DecodeJob) -> Decode {
        if job.version != self.current.load(Ordering::Acquire) {
            return Decode::Nothing;
        }
        if self.version != job.version {
            self.version = job.version;
            self.decoder = None;
            self.failures = 0;
        }
        if self.decoder.is_none() {
            if !job.unit.key {
                return Decode::Nothing;
            }
            match self.codecs.decoder() {
                Ok(decoder) => self.decoder = Some(decoder),
                Err(error) => return Decode::Failed(error),
            }
        }
        let Some(decoder) = &mut self.decoder else {
            return Decode::Nothing;
        };
        match decoder.decode(&job.unit) {
            Ok(Some(picture)) => {
                self.failures = 0;
                Decode::Picture(picture)
            }
            Ok(None) => Decode::Nothing,
            Err(_) => {
                self.failures += 1;
                if self.failures > DECODE_RETRIES {
                    return Decode::Failed(MediaError("Can\u{2019}t decode this stream.".into()));
                }
                self.decoder = None;
                Decode::NeedKey
            }
        }
    }
}
