//! Decoded frames and sound of one file or buffer, through GStreamer: NV12 pictures and
//! 48 kHz stereo PCM. Pictures and sound come from pipelines of their own, each reading the
//! file for itself, so that pulling one never waits for the other.
//!
//! Files come from strangers. Only the two demuxers for the accepted containers are ever
//! built, and `decodebin` may add only what [`ALLOWED`] names.

use super::{MAX_BYTES, MediaSource, content_type};
use crate::fail;
use crate::gst::{self, Element, Format, Pipeline, Sample, State};
use crate::pixels::{self, Colour, Nv12, Pool};
use aaacord_types::media::{MAX_PIXELS, MediaError, Picture};
use std::fs::File;
use std::os::unix::fs::FileExt;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

const UNAVAILABLE: &str = "Video unavailable.";
const TOO_LARGE: &str = "The video is too large to play.";
const UNSUPPORTED: &str = "Unsupported video type.";
const PLUGINS: &str = "Install the GStreamer plugins to play this.";
const MAX_SIDE: u32 = 8192;
/// A pipeline that has produced nothing for this long is given up on.
const PATIENCE: Duration = Duration::from_secs(20);
const SLICE: Duration = Duration::from_millis(20);
/// Parsers and software decoders, each kind best first. Nothing that reaches the network or the disk, follows a
/// playlist, or reads text or images is here, and no hardware decoder, which would hand
/// back GPU memory.
const ALLOWED: &[&str] = &[
    "h264parse",
    "h265parse",
    "vp9parse",
    "av1parse",
    "aacparse",
    "opusparse",
    "vorbisparse",
    "mpegaudioparse",
    "flacparse",
    "avdec_h264",
    "openh264dec",
    "avdec_h265",
    "libde265dec",
    "vp8dec",
    "vp9dec",
    "avdec_vp8",
    "avdec_vp9",
    "dav1ddec",
    "av1dec",
    "avdec_av1",
    "avdec_aac",
    "faad",
    "fdkaacdec",
    "opusdec",
    "avdec_opus",
    "vorbisdec",
    "ivorbisdec",
    "mpg123audiodec",
    "avdec_mp3",
    "flacdec",
    "avdec_flac",
];

#[derive(Clone)]
enum Bytes {
    Memory(Arc<[u8]>),
    File(Arc<File>),
}

/// A source that passed the checks made before anything parses it.
struct Input {
    bytes: Bytes,
    length: u64,
    demuxer: &'static str,
}

impl Input {
    fn new(source: &MediaSource) -> Result<Self, MediaError> {
        let (bytes, length) = match source {
            MediaSource::Memory(data) => (Bytes::Memory(data.clone()), data.len() as u64),
            MediaSource::File(path) => {
                // Asked first: opening a pipe would wait for someone to write to it.
                let regular = std::fs::metadata(path).is_ok_and(|found| found.is_file());
                let file = regular
                    .then(|| File::open(path).ok())
                    .flatten()
                    .ok_or_else(|| fail(UNAVAILABLE))?;
                let length = file.metadata().map_err(|_| fail(UNAVAILABLE))?.len();
                (Bytes::File(Arc::new(file)), length)
            }
        };
        if length > MAX_BYTES {
            return Err(fail(TOO_LARGE));
        }
        let mut input = Self {
            bytes,
            length,
            demuxer: "",
        };
        let start = input.reader()(0, 12);
        input.demuxer = match content_type(&start) {
            Some("video/webm") => "matroskademux",
            Some(_) => "qtdemux",
            None => return Err(fail(UNSUPPORTED)),
        };
        Ok(input)
    }

    /// Reads up to `count` bytes at `offset`; nothing at or past the end.
    fn reader(&self) -> impl FnMut(u64, usize) -> Vec<u8> + Send + 'static {
        let (bytes, length) = (self.bytes.clone(), self.length);
        move |offset, count| {
            let count = length.saturating_sub(offset).min(count as u64) as usize;
            match &bytes {
                Bytes::Memory(data) => match count {
                    0 => Vec::new(),
                    _ => data[offset as usize..][..count].to_vec(),
                },
                Bytes::File(file) => {
                    let mut chunk = vec![0; count];
                    let mut done = 0;
                    while done < count {
                        match file.read_at(&mut chunk[done..], offset + done as u64) {
                            Ok(0) | Err(_) => break,
                            Ok(read) => done += read,
                        }
                    }
                    chunk.truncate(done);
                    chunk
                }
            }
        }
    }
}

/// Why a stream could not be decoded, as noticed while building it.
type Trouble = Arc<Mutex<Option<&'static str>>>;

fn size(width: Option<i32>, height: Option<i32>) -> Option<(u32, u32)> {
    let (width, height) = (u32::try_from(width?).ok()?, u32::try_from(height?).ok()?);
    ((1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_PIXELS)
        .then_some((width, height))
}

/// The declared size is checked before a decoder is asked to produce it.
fn accept(format: &Format<'_>, trouble: &Trouble) -> bool {
    let (width, height) = (format.int("width"), format.int("height"));
    let fits = (width.is_none() && height.is_none()) || size(width, height).is_some();
    if !fits {
        *trouble.lock().unwrap_or_else(PoisonError::into_inner) = Some(TOO_LARGE);
    }
    fits
}

fn missing(kind: &str) -> &'static str {
    let (decoders, install): (&[&str], _) = match kind {
        "video/x-h264" => (
            &["avdec_h264", "openh264dec"],
            "Install the GStreamer H.264 plugin to play this.",
        ),
        "video/x-h265" => (
            &["avdec_h265", "libde265dec"],
            "Install the GStreamer HEVC plugin to play this.",
        ),
        "video/x-vp8" => (
            &["vp8dec", "avdec_vp8"],
            "Install the GStreamer VP8 plugin to play this.",
        ),
        "video/x-vp9" => (
            &["vp9dec", "avdec_vp9"],
            "Install the GStreamer VP9 plugin to play this.",
        ),
        "video/x-av1" => (
            &["dav1ddec", "av1dec", "avdec_av1"],
            "Install the GStreamer AV1 plugin to play this.",
        ),
        _ => (&[], ""),
    };
    // With a decoder at hand it is this file that none of them takes.
    if decoders.is_empty() || decoders.iter().any(|name| gst::autoplugs(name)) {
        "This video format is unavailable."
    } else {
        install
    }
}

/// One track of the file, decoded.
struct Stream {
    pipeline: Pipeline,
    sink: Element,
    trouble: Trouble,
}

impl Stream {
    /// `pad` is the demuxer's track, `tail` what turns its decoded form into ours.
    fn open(input: &Input, pad: &str, tail: &str, queued: u32) -> Result<Self, MediaError> {
        let pipeline = Pipeline::parse(&format!(
            "appsrc name=in stream-type=random-access format=bytes size={} \
             ! {} name=demux demux.{pad} ! decodebin name=decode ! {tail} \
             ! appsink name=out sync=false max-buffers={queued}",
            input.length, input.demuxer
        ))?;
        let trouble = Trouble::default();
        pipeline.element("in")?.serve(input.reader());
        let decode = pipeline.element("decode")?;
        let noted = trouble.clone();
        decode.autoplug_only(ALLOWED, move |format| accept(format, &noted));
        let noted = trouble.clone();
        decode.on_unknown_type(move |kind| {
            let mut noted = noted.lock().unwrap_or_else(PoisonError::into_inner);
            noted.get_or_insert(missing(kind));
        });
        let sink = pipeline.element("out")?;
        if !pipeline.set_state(State::Playing) {
            return Err(fail(UNAVAILABLE));
        }
        Ok(Self {
            pipeline,
            sink,
            trouble,
        })
    }

    fn why(&self) -> MediaError {
        let noted = *self.trouble.lock().unwrap_or_else(PoisonError::into_inner);
        fail(noted.unwrap_or(UNAVAILABLE))
    }

    /// The next buffer, or `None` at the end.
    fn next(&self) -> Result<Option<Sample>, MediaError> {
        let start = Instant::now();
        loop {
            if let Some(sample) = self.sink.pull(SLICE) {
                return Ok(Some(sample));
            }
            if self.sink.ended() {
                return Ok(None);
            }
            if self.pipeline.failed() || start.elapsed() > PATIENCE {
                return Err(self.why());
            }
        }
    }

    fn frame(&self) -> Result<Option<Frame>, MediaError> {
        while let Some(sample) = self.next()? {
            // Without a time it lies outside what was asked for.
            let Some(at) = sample.stream_time() else {
                continue;
            };
            let length = sample
                .length()
                .or_else(|| {
                    let (frames, seconds) = sample.format()?.fraction("framerate")?;
                    (frames > 0 && seconds > 0)
                        .then(|| Duration::from_secs_f64(f64::from(seconds) / f64::from(frames)))
                })
                .unwrap_or_default();
            return Ok(Some(Frame { at, length, sample }));
        }
        Ok(None)
    }

    fn sound(&self) -> Result<Option<(Duration, Sample)>, MediaError> {
        while let Some(sample) = self.next()? {
            if let Some(at) = sample.stream_time() {
                return Ok(Some((at, sample)));
            }
        }
        Ok(None)
    }
}

/// The matrix and range a `colorimetry` field names: either a standard's name or
/// `range:matrix:transfer:primaries`.
fn colour(named: Option<&str>, height: u32) -> Colour {
    let mut colour = Colour::for_height(height);
    let Some(named) = named else {
        return colour;
    };
    let mut parts = named.split(':');
    match (parts.next(), parts.next()) {
        (Some(range), Some(matrix)) => {
            colour.full = range == "1";
            match matrix {
                "3" | "5" | "6" => colour.bt709 = true,
                "2" | "4" => colour.bt709 = false,
                _ => {}
            }
        }
        _ => {
            colour.full = named == "sRGB";
            colour.bt709 = named != "bt601";
        }
    }
    colour
}

pub(crate) struct Frame {
    pub at: Duration,
    pub length: Duration,
    sample: Sample,
}

pub(crate) struct Reader {
    video: Stream,
    /// The frame decoded by opening or seeking, not yet handed out.
    next: Option<Frame>,
    audio: Option<Stream>,
    /// Sound likewise.
    ahead: Option<(Duration, Sample)>,
    pool: Pool,
    pub duration: Option<Duration>,
    pub has_audio: bool,
}

impl Reader {
    pub fn open(source: &MediaSource, want_audio: bool) -> Result<Self, MediaError> {
        let input = Input::new(source)?;
        gst::available()?;
        let needed = [
            input.demuxer,
            "decodebin",
            "videoconvert",
            "videoflip",
            "appsrc",
            "appsink",
        ];
        if !needed.iter().all(|name| gst::has_element(name)) {
            return Err(fail(PLUGINS));
        }
        // The flip turns phone recordings upright, as the track says.
        let video = Stream::open(
            &input,
            "video_0",
            "videoconvert ! videoflip video-direction=auto ! video/x-raw,format=NV12",
            2,
        )?;
        let next = video.frame()?.ok_or_else(|| video.why())?;
        if size(next.sample.int("width"), next.sample.int("height")).is_none() {
            return Err(fail(TOO_LARGE));
        }
        // A file without sound, or sound nothing here decodes, plays silently.
        let sound = want_audio
            .then(|| {
                let audio = Stream::open(
                    &input,
                    "audio_0",
                    "audioconvert ! audioresample \
                     ! audio/x-raw,format=S16LE,layout=interleaved,rate=48000,channels=2",
                    8,
                )
                .ok()?;
                let first = audio.sound().ok()??;
                Some((audio, first))
            })
            .flatten();
        let (audio, ahead) = sound.unzip();
        Ok(Self {
            duration: video.pipeline.duration(),
            has_audio: audio.is_some(),
            video,
            next: Some(next),
            audio,
            ahead,
            pool: Pool::default(),
        })
    }

    /// The next frame, or `None` at the end.
    pub fn video(&mut self) -> Result<Option<Frame>, MediaError> {
        match self.next.take() {
            Some(frame) => Ok(Some(frame)),
            None => self.video.frame(),
        }
    }

    /// Converts a frame, its longer side at most `limit`.
    pub fn picture(&mut self, frame: &Frame, limit: u32) -> Result<Picture, MediaError> {
        let format = frame.sample.format().ok_or_else(|| fail(UNAVAILABLE))?;
        // A stream may change size part way.
        let (width, height) =
            size(format.int("width"), format.int("height")).ok_or_else(|| fail(TOO_LARGE))?;
        let colour = colour(format.string("colorimetry").as_deref(), height);
        let (stride, surface) = frame
            .sample
            .nv12_layout(width, height)
            .ok_or_else(|| fail(UNAVAILABLE))?;
        let factor = (f64::from(limit) / f64::from(width.max(height))).min(1.0);
        let scaled = |side: u32| (f64::from(side) * factor).round_ties_even().max(1.0) as u32;
        let pool = &mut self.pool;
        frame
            .sample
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
                pixels::nv12_picture(pool, view, colour, scaled(width), scaled(height))
            })
            .flatten()
            .ok_or_else(|| fail("Truncated video frame."))
    }

    /// Lets go of spare picture buffers, for a player that has stopped. The decoders
    /// themselves sit blocked on their full queues and use no processor.
    pub fn release(&mut self) {
        self.pool = Pool::default();
    }

    /// Appends the next stretch of sound to `out` and returns when it starts; `None` at
    /// the end.
    pub fn audio(&mut self, out: &mut Vec<i16>) -> Result<Option<Duration>, MediaError> {
        let found = match self.ahead.take() {
            Some(found) => Some(found),
            // Damaged sound ends there; the picture carries on.
            None => self.audio.as_ref().and_then(|audio| audio.sound().ok()?),
        };
        let Some((at, sample)) = found else {
            return Ok(None);
        };
        sample
            .read(|data| {
                out.extend(
                    data.as_chunks::<2>()
                        .0
                        .iter()
                        .map(|&sample| i16::from_le_bytes(sample)),
                );
            })
            .ok_or_else(|| fail(UNAVAILABLE))?;
        Ok(Some(at))
    }

    /// Moves to `to`: the next frame is the one on screen then, or an earlier keyframe
    /// when nothing is.
    pub fn seek(&mut self, to: Duration) -> Result<(), MediaError> {
        self.next = None;
        self.ahead = None;
        let moved = |done: bool| done.then_some(()).ok_or_else(|| fail(UNAVAILABLE));
        moved(self.video.pipeline.seek(to))?;
        self.next = self.video.frame()?;
        if self.next.is_none() {
            // Past the last frame, as when the sound runs longer than the picture.
            moved(self.video.pipeline.seek_keyframe(to))?;
            self.next = self.video.frame()?;
        }
        if self.next.is_none() {
            moved(self.video.pipeline.seek(Duration::ZERO))?;
            self.next = self.video.frame()?;
        }
        if self
            .audio
            .as_ref()
            .is_some_and(|audio| !audio.pipeline.seek(to))
        {
            self.audio = None;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn colorimetry_names_the_matrix_and_range() {
        let of = |named, height| {
            let found = colour(named, height);
            (found.bt709, found.full)
        };
        assert_eq!(of(None, 480), (false, false));
        assert_eq!(of(None, 720), (true, false));
        assert_eq!(of(Some("bt601"), 1080), (false, false));
        assert_eq!(of(Some("bt709"), 180), (true, false));
        assert_eq!(of(Some("bt2020"), 180), (true, false));
        assert_eq!(of(Some("sRGB"), 180), (true, true));
        assert_eq!(of(Some("1:4:0:0"), 1080), (false, true));
        assert_eq!(of(Some("2:3:5:1"), 180), (true, false));
        assert_eq!(of(Some("2:0:0:0"), 1080), (true, false));
    }
}
