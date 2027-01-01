//! `VideoCodecs` through GStreamer: constrained baseline H.264 in Annex B, one access unit
//! in or out per picture. Software first, both ways.

use super::{MAX_BITRATE, MIN_BITRATE, check};
use crate::fail;
use crate::gst::{self, Element, Pipeline, Sample, State};
use crate::h264::{self, Sps};
use crate::pixels::{self, Colour, Nv12, Pool};
use aaacord_types::media::{
    AccessUnit, EncoderSettings, MediaError, Picture, VideoCodecs, VideoDecoder, VideoEncoder,
};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::time::{Duration, Instant};

const NO_ENCODER: &str = "Install the GStreamer H.264 plugin to share your screen.";
const NO_DECODER: &str = "Install the GStreamer H.264 plugin to watch streams.";
const ENCODER_FAILED: &str = "The H.264 encoder is unavailable.";
const DECODER_FAILED: &str = "The H.264 decoder is unavailable.";
const UNREADABLE: &str = "The video data is damaged.";
const SIZE: &str = "Unsupported stream dimensions.";
/// Far above any access unit a 4096x2304 stream produces.
const MAX_UNIT: usize = 8 * 1024 * 1024;
const START: Duration = Duration::from_secs(10);
const STALL: Duration = Duration::from_secs(5);

#[derive(Clone, Copy, Debug, Default)]
pub struct GStreamerCodecs;

/// A pipeline given one buffer at a time and waited on until it has dealt with it.
struct Fed {
    pipeline: Pipeline,
    source: Element,
    sink: Element,
    /// How often the source has run out of input.
    dry: Arc<(Mutex<u64>, Condvar)>,
}

impl Fed {
    /// `description` begins at an `appsrc name=in` and ends at an `appsink name=out`.
    fn new(description: &str) -> Result<Self, MediaError> {
        let failed = || fail("Video unavailable.");
        let pipeline = Pipeline::parse(description)?;
        let (source, sink) = (pipeline.element("in")?, pipeline.element("out")?);
        let dry = Arc::new((Mutex::new(0), Condvar::new()));
        let wanted = dry.clone();
        source.on_need(move || {
            *wanted.0.lock().unwrap_or_else(PoisonError::into_inner) += 1;
            wanted.1.notify_all();
        });
        if !pipeline.set_state(State::Playing) {
            return Err(failed());
        }
        let fed = Self {
            pipeline,
            source,
            sink,
            dry,
        };
        fed.wait_past(0, START)?;
        Ok(fed)
    }

    fn wait_past(&self, seen: u64, limit: Duration) -> Result<(), MediaError> {
        let start = Instant::now();
        let mut count = self.dry.0.lock().unwrap_or_else(PoisonError::into_inner);
        while *count <= seen {
            // An element that failed never asks for more.
            if self.pipeline.failed() || start.elapsed() > limit {
                return Err(fail("The video codec stopped responding."));
            }
            count = self
                .dry
                .1
                .wait_timeout(count, Duration::from_millis(5))
                .unwrap_or_else(PoisonError::into_inner)
                .0;
        }
        Ok(())
    }

    /// Returns once the elements have taken `data` as far as they will.
    fn give(&self, data: &[u8], at: Duration, length: Duration) -> Result<(), MediaError> {
        let seen = *self.dry.0.lock().unwrap_or_else(PoisonError::into_inner);
        if !self.source.push(data, Some(at), Some(length)) {
            return Err(fail("Video unavailable."));
        }
        self.wait_past(seen, STALL)
    }

    /// Output that is ready, without waiting.
    fn take(&self) -> Option<Sample> {
        self.sink.pull(Duration::ZERO)
    }
}

/// One way of encoding H.264.
struct Kind {
    element: &'static str,
    options: &'static str,
    /// The property holding the distance between keyframes.
    interval: &'static str,
    /// Bits per second in one unit of its `bitrate` property.
    unit: u32,
}

/// Best first. The software encoders behave the same everywhere; hardware is for systems
/// without them.
const ENCODERS: &[Kind] = &[
    Kind {
        element: "x264enc",
        options: "tune=zerolatency speed-preset=superfast bframes=0 b-adapt=false aud=false \
                  byte-stream=true option-string=scenecut=0",
        interval: "key-int-max",
        unit: 1000,
    },
    Kind {
        element: "openh264enc",
        options: "rate-control=bitrate complexity=low enable-frame-skip=false \
                  scene-change-detection=false slice-mode=auto multi-thread=4",
        interval: "gop-size",
        unit: 1,
    },
    Kind {
        element: "vah264lpenc",
        options: "rate-control=cbr b-frames=0",
        interval: "key-int-max",
        unit: 1000,
    },
    Kind {
        element: "vah264enc",
        options: "rate-control=cbr b-frames=0",
        interval: "key-int-max",
        unit: 1000,
    },
    Kind {
        element: "nvh264enc",
        options: "rc-mode=cbr bframes=0 zerolatency=true",
        interval: "gop-size",
        unit: 1000,
    },
    Kind {
        element: "vaapih264enc",
        options: "rate-control=cbr max-bframes=0",
        interval: "keyframe-period",
        unit: 1000,
    },
];

/// The index of the encoder that last worked.
static CHOSEN: AtomicUsize = AtomicUsize::new(usize::MAX);

struct Encoder {
    fed: Fed,
    element: Element,
    unit: u32,
    width: u32,
    height: u32,
    colour: Colour,
    duration: Duration,
    count: u32,
    /// The last parameter sets seen.
    header: Vec<u8>,
    force_next: bool,
    nv12: Vec<u8>,
    padded: Vec<u8>,
}

impl Encoder {
    fn new(kind: &Kind, settings: EncoderSettings) -> Result<Self, MediaError> {
        let (width, height) = check(settings)?;
        let colour = Colour::for_height(height);
        let matrix = if colour.bt709 { "bt709" } else { "bt601" };
        let fps = settings.fps;
        let fed = Fed::new(&format!(
            "appsrc name=in format=time caps=video/x-raw,format=NV12,width={width},\
             height={height},framerate={fps}/1,colorimetry={matrix},\
             interlace-mode=progressive,pixel-aspect-ratio=1/1 \
             ! videoconvert ! {} name=codec {} {}={} bitrate={} \
             ! video/x-h264,profile=constrained-baseline,stream-format=byte-stream,alignment=au \
             ! appsink name=out sync=false async=false",
            kind.element,
            kind.options,
            kind.interval,
            fps * 2,
            (settings.bitrate / kind.unit).max(1),
        ))?;
        Ok(Self {
            element: fed.pipeline.element("codec")?,
            fed,
            unit: kind.unit,
            width,
            height,
            colour,
            duration: Duration::from_secs(1) / fps,
            count: 0,
            header: Vec::new(),
            force_next: false,
            nv12: vec![0; width as usize * height as usize * 3 / 2],
            padded: Vec::new(),
        })
    }

    /// A hardware encoder can accept every setting and still produce nothing.
    fn probe(&mut self) -> Result<(), MediaError> {
        let grey = pixels::picture_with(self.width, self.height, |p| p.fill(128))
            .ok_or_else(|| fail(ENCODER_FAILED))?;
        for _ in 0..8 {
            self.submit(&grey, true)?;
            if self.fed.take().is_some() {
                while self.fed.take().is_some() {}
                self.force_next = true;
                return Ok(());
            }
        }
        Err(fail(ENCODER_FAILED))
    }

    fn submit(&mut self, picture: &Picture, key: bool) -> Result<(), MediaError> {
        let (width, height) = (self.width as usize, self.height as usize);
        if !pixels::bgra_to_nv12(
            picture.bgra(),
            picture.width as usize * 4,
            self.width,
            self.height,
            self.colour,
            &mut self.nv12,
        ) {
            return Err(fail("The frame size doesn’t match the encoder settings."));
        }
        // GStreamer starts each NV12 row on a multiple of four bytes.
        let stride = width.next_multiple_of(4);
        let data = if stride == width {
            &self.nv12
        } else {
            self.padded.resize(stride * height * 3 / 2, 0);
            for (row, packed) in self
                .padded
                .chunks_exact_mut(stride)
                .zip(self.nv12.chunks_exact(width))
            {
                row[..width].copy_from_slice(packed);
            }
            &self.padded
        };
        if key {
            self.fed.sink.force_key();
        }
        let at = self.duration * self.count;
        self.count = self.count.wrapping_add(1);
        self.fed.give(data, at, self.duration)
    }

    /// The parameter sets name the colour matrix, and lead every IDR.
    fn finish(&mut self, data: Vec<u8>) -> Result<AccessUnit, MediaError> {
        let data = h264::tagged(data, self.colour.bt709, self.colour.full);
        let described = h264::contains_unit(&data, 7);
        if described {
            self.header = h264::units(&data)
                .filter(|unit| matches!(unit[0] & 31, 7 | 8))
                .flat_map(|unit| [&[0, 0, 0, 1][..], unit].concat())
                .collect();
        }
        let key = h264::contains_unit(&data, 5);
        let data = if key && !described {
            if self.header.is_empty() {
                return Err(fail("The encoder didn’t provide stream details."));
            }
            [&self.header[..], &data].concat()
        } else {
            data
        };
        Ok(AccessUnit { data, key })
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
            return Err(fail("The frame size doesn’t match the encoder settings."));
        }
        let key = key || std::mem::take(&mut self.force_next);
        self.submit(picture, key)?;
        let Some(sample) = self.fed.take() else {
            return Ok(false);
        };
        let data = sample
            .read(<[u8]>::to_vec)
            .ok_or_else(|| fail(ENCODER_FAILED))?;
        *out = self.finish(data)?;
        Ok(true)
    }

    fn set_bitrate(&mut self, bitrate: u32) -> Result<(), MediaError> {
        let bitrate = bitrate.clamp(MIN_BITRATE, MAX_BITRATE);
        self.element
            .set("bitrate", &(bitrate / self.unit).max(1).to_string())
    }
}

fn encoder(settings: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
    check(settings)?;
    gst::available()?;
    let chosen = CHOSEN.load(Ordering::Relaxed);
    let mut order: Vec<usize> = (0..ENCODERS.len()).collect();
    order.sort_by_key(|&index| index != chosen);
    let mut failure = fail(NO_ENCODER);
    for index in order {
        let kind = &ENCODERS[index];
        if !gst::has_element(kind.element) {
            continue;
        }
        let made = Encoder::new(kind, settings).and_then(|mut encoder| {
            if index != chosen {
                encoder.probe()?;
            }
            Ok(encoder)
        });
        match made {
            Ok(encoder) => {
                CHOSEN.store(index, Ordering::Relaxed);
                return Ok(Box::new(encoder));
            }
            Err(_) => failure = fail(ENCODER_FAILED),
        }
    }
    Err(failure)
}

/// Software decoders, best first. No frame threading, which holds pictures back; older
/// releases cannot ask for slice threading alone.
const DECODERS: &[(&str, &str)] = &[
    ("avdec_h264", "avdec_h264 thread-type=slice max-threads=4"),
    ("avdec_h264", "avdec_h264 max-threads=1"),
    ("openh264dec", "h264parse ! openh264dec"),
];

struct Decoder {
    description: String,
    session: Option<Fed>,
    sps: Option<Sps>,
    count: u32,
    pool: Pool,
}

impl Decoder {
    fn new() -> Result<Self, MediaError> {
        gst::available()?;
        let mut failure = fail(NO_DECODER);
        for (name, element) in DECODERS {
            if !gst::has_element(name) {
                continue;
            }
            let description = format!(
                "appsrc name=in format=time \
                 caps=video/x-h264,stream-format=byte-stream,alignment=au \
                 ! {element} ! videoconvert n-threads=4 ! video/x-raw,format=NV12 \
                 ! appsink name=out sync=false async=false"
            );
            // Fail here, not on the first unit, when a component is missing.
            match Fed::new(&description) {
                Ok(session) => {
                    return Ok(Self {
                        description,
                        session: Some(session),
                        sps: None,
                        count: 0,
                        pool: Pool::default(),
                    });
                }
                Err(_) => failure = fail(DECODER_FAILED),
            }
        }
        Err(failure)
    }

    fn reset(&mut self) {
        self.session = None;
        self.sps = None;
    }

    fn feed(&mut self, data: &[u8]) -> Result<Option<Picture>, MediaError> {
        if self.session.is_none() {
            self.session = Some(Fed::new(&self.description)?);
        }
        let Some(session) = self.session.as_ref() else {
            return Ok(None);
        };
        let step = Duration::from_millis(33);
        session.give(data, step * self.count, step)?;
        self.count = self.count.wrapping_add(1);
        let mut newest = None;
        while let Some(sample) = session.take() {
            newest = Some(sample);
        }
        let Some(sample) = newest else {
            return Ok(None);
        };
        let side = |name| {
            sample
                .int(name)
                .and_then(|side| u32::try_from(side).ok())
                .filter(|side| (2..=h264::MAX_SIDE).contains(side))
                .ok_or_else(|| fail(SIZE))
        };
        let (width, height) = (side("width")?, side("height")?);
        let mut colour = Colour::for_height(height);
        if let Some(sps) = self.sps {
            colour.full = sps.full_range;
            match sps.matrix {
                Some(1) => colour.bt709 = true,
                Some(5 | 6) => colour.bt709 = false,
                _ => {}
            }
        }
        let (stride, surface) = sample
            .nv12_layout(width, height)
            .ok_or_else(|| fail(UNREADABLE))?;
        let pool = &mut self.pool;
        sample
            .read(|data| {
                let view = Nv12 {
                    data,
                    stride,
                    surface,
                    left: 0,
                    top: 0,
                    width: width as usize,
                    height: height as usize,
                };
                pixels::nv12_picture(pool, view, colour, width, height)
            })
            .flatten()
            .map(Some)
            .ok_or_else(|| fail("Truncated video frame."))
    }
}

impl VideoDecoder for Decoder {
    /// `Ok(None)` while waiting for a unit with parameter sets, at the start and after an
    /// error. After `Err` the caller should ask the sender for a keyframe.
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, MediaError> {
        let data = &unit.data;
        if data.len() > MAX_UNIT || h264::units(data).next().is_none() {
            self.reset();
            return Err(fail(UNREADABLE));
        }
        // Every parameter set is checked before the codec can allocate for it.
        let mut parameters = None;
        for unit in h264::units(data).filter(|u| u[0] & 31 == 7) {
            match h264::parse_sps(unit) {
                Some(sps) if sps.supported() => parameters = Some(sps),
                found => {
                    self.reset();
                    return Err(fail(if found.is_some() { SIZE } else { UNREADABLE }));
                }
            }
        }
        if parameters.is_some() {
            self.sps = parameters;
        } else if self.sps.is_none() {
            return Ok(None);
        }
        let result = self.feed(data);
        if result.is_err() {
            self.reset();
        }
        result
    }
}

impl VideoCodecs for GStreamerCodecs {
    fn encoder(&self, settings: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
        encoder(settings)
    }

    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError> {
        Ok(Box::new(Decoder::new()?))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::testing::{assert_bars, pattern};

    /// Whichever is chosen first, the others a system may have must meet the contract too.
    #[test]
    fn every_software_encoder_and_decoder_present_works() {
        crate::testing::require_codecs();
        let settings = EncoderSettings {
            width: 642,
            height: 362,
            fps: 30,
            bitrate: 4_000_000,
        };
        let software = ENCODERS
            .iter()
            .filter(|kind| matches!(kind.element, "x264enc" | "openh264enc"));
        for kind in software.filter(|kind| gst::has_element(kind.element)) {
            for (name, element) in DECODERS.iter().filter(|(name, _)| gst::has_element(name)) {
                let mut encoder = Encoder::new(kind, settings).unwrap();
                encoder.probe().unwrap();
                let mut decoder = Decoder::new().unwrap();
                let used = DECODERS
                    .iter()
                    .find(|(_, used)| decoder.description.contains(used));
                decoder.description = decoder.description.replace(used.unwrap().1, element);
                decoder.session = None;
                let mut unit = AccessUnit::default();
                for number in 0..6 {
                    let source = pattern(642, 362, number);
                    assert!(encoder.encode(&source, number == 3, &mut unit).unwrap());
                    // The probe leaves a keyframe to be sent first.
                    let key = number == 0 || number == 3;
                    assert_eq!(unit.key, key, "{} frame {number}", kind.element);
                    if key {
                        let types: Vec<u8> = h264::unit_types(&unit.data).collect();
                        assert!(types.contains(&7) && types.contains(&8), "{types:?}");
                    }
                    let picture = decoder.decode(&unit).unwrap();
                    let picture = picture.unwrap_or_else(|| panic!("{name} held a picture back"));
                    assert_eq!((picture.width, picture.height), (642, 362));
                    assert_bars(&picture, 8);
                }
                encoder.set_bitrate(500_000).unwrap();
                assert!(
                    encoder
                        .encode(&pattern(642, 362, 6), false, &mut unit)
                        .unwrap()
                );
            }
        }
    }
}
