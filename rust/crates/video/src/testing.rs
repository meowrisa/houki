//! Synthetic input for the tests: seeded noise and drawn pictures. Nothing here reads the
//! desktop or a device.

use aaacord_types::media::Picture;

/// xorshift64*, so every "random" test is the same run each time.
pub(crate) struct Random(u64);

impl Random {
    pub fn new(seed: u64) -> Self {
        Self(seed | 1)
    }
    pub fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    pub fn below(&mut self, limit: usize) -> usize {
        (self.next() % limit.max(1) as u64) as usize
    }
    pub fn byte(&mut self) -> u8 {
        (self.next() >> 32) as u8
    }
}

/// BGR of the colour bars, left to right.
pub(crate) const BARS: [[u8; 3]; 6] = [
    [40, 40, 220],
    [40, 200, 40],
    [220, 60, 40],
    [30, 220, 230],
    [235, 235, 235],
    [20, 20, 20],
];

/// Colour bars over the top two thirds, a smooth gradient below, and a block that moves
/// with `number`.
pub(crate) fn pattern(width: u32, height: u32, number: u32) -> Picture {
    let (w, h) = (width as usize, height as usize);
    crate::pixels::picture_with(width, height, |out| {
        for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let colour = if y * 3 < h * 2 {
                    BARS[x * BARS.len() / w]
                } else {
                    let block = (number as usize * 8) % w;
                    if x >= block && x < block + w / 10 {
                        [240, 180, 100]
                    } else {
                        let level = (x * 200 / w + 20) as u8;
                        [level, level, level]
                    }
                };
                pixel[..3].copy_from_slice(&colour);
                pixel[3] = 255;
            }
        }
    })
    .unwrap()
}

/// Peak signal-to-noise ratio over the colour channels, in decibels.
pub(crate) fn psnr(a: &Picture, b: &Picture) -> f64 {
    assert_eq!((a.width, a.height), (b.width, b.height));
    let mut sum = 0u64;
    for (x, y) in a
        .bgra()
        .as_chunks::<4>()
        .0
        .iter()
        .zip(b.bgra().as_chunks::<4>().0.iter())
    {
        for c in 0..3 {
            let d = u64::from(x[c].abs_diff(y[c]));
            sum += d * d;
        }
    }
    let mean = sum as f64 / (f64::from(a.width) * f64::from(a.height) * 3.0);
    10.0 * (255.0 * 255.0 / mean.max(1e-9)).log10()
}

/// The BGR at a position given as fractions of the picture.
pub(crate) fn sample(picture: &Picture, x: f64, y: f64) -> [u8; 3] {
    let x = (f64::from(picture.width) * x) as usize;
    let y = (f64::from(picture.height) * y) as usize;
    let at = (y * picture.width as usize + x) * 4;
    let p = &picture.bgra()[at..at + 3];
    [p[0], p[1], p[2]]
}

/// Every bar keeps its colour, sampled at its centre.
pub(crate) fn assert_bars(picture: &Picture, tolerance: u8) {
    for (i, expected) in BARS.iter().enumerate() {
        let got = sample(picture, (i as f64 + 0.5) / BARS.len() as f64, 0.3);
        for c in 0..3 {
            assert!(
                got[c].abs_diff(expected[c]) <= tolerance,
                "bar {i}: {got:?} is not {expected:?}"
            );
        }
    }
}

/// Says what is missing rather than failing somewhere obscure.
#[cfg(target_os = "linux")]
pub(crate) fn require_codecs() {
    let any = |names: &[&str]| names.iter().any(|name| crate::gst::has_element(name));
    assert!(
        any(&["x264enc", "openh264enc"]) && any(&["avdec_h264", "openh264dec"]),
        "these tests need GStreamer with an H.264 encoder (x264enc or openh264enc) and \
         decoder (gst-libav or openh264dec); set GST_PLUGIN_SYSTEM_PATH_1_0 if they are \
         installed"
    );
}

/// The AAC encoder for a clip with sound.
#[cfg(target_os = "linux")]
fn require_clip_tools(sound: bool) -> Option<&'static str> {
    require_codecs();
    assert!(
        crate::gst::has_element("mp4mux") && crate::gst::has_element("h264parse"),
        "these tests need the GStreamer mp4mux and h264parse elements to make their clips"
    );
    sound.then(|| {
        ["avenc_aac", "fdkaacenc", "voaacenc"]
            .into_iter()
            .find(|name| crate::gst::has_element(name))
            .expect("these tests need a GStreamer AAC encoder (avenc_aac, fdkaacenc or voaacenc)")
    })
}

/// Runs a `gst-launch` line that ends in `filesink name=out` and returns the file.
#[cfg(target_os = "linux")]
pub(crate) fn launched(description: &str) -> Vec<u8> {
    use crate::gst::{Pipeline, State};
    let dir = TempDir::new();
    let path = dir.0.join("made");
    let pipeline = Pipeline::parse(description)
        .unwrap_or_else(|_| panic!("these tests need every element of: {description}"));
    pipeline
        .element("out")
        .unwrap()
        .set("location", path.to_str().unwrap())
        .unwrap();
    assert!(pipeline.set_state(State::Playing));
    assert!(
        pipeline.wait_end(std::time::Duration::from_secs(120)),
        "not written: {description}"
    );
    drop(pipeline);
    std::fs::read(&path).unwrap()
}

/// Private memory of the test process.
#[cfg(target_os = "linux")]
pub(crate) fn private_bytes() -> usize {
    let rollup = std::fs::read_to_string("/proc/self/smaps_rollup").unwrap();
    rollup
        .lines()
        .filter(|line| line.starts_with("Private_Dirty:") || line.starts_with("Swap:"))
        .filter_map(|line| line.split_whitespace().nth(1)?.parse::<usize>().ok())
        .sum::<usize>()
        * 1024
}

/// Private memory of the test process.
#[cfg(windows)]
pub(crate) fn private_bytes() -> usize {
    use windows::Win32::System::ProcessStatus::{
        K32GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
    };
    use windows::Win32::System::Threading::GetCurrentProcess;
    let mut counters = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    // SAFETY: the extended structure starts with the basic one and `size` covers it.
    unsafe {
        let _ = K32GetProcessMemoryInfo(
            GetCurrentProcess(),
            (&raw mut counters).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        );
    }
    counters.PrivateUsage
}

/// A directory of our own, removed with everything in it.
pub(crate) struct TempDir(pub std::path::PathBuf);

impl TempDir {
    pub fn new() -> Self {
        static NEXT: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let path = std::env::temp_dir().join(format!("aaacord-video-{}-{n}", std::process::id()));
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// A frame of a test clip: the colour bars, and a grey band that says which frame it is.
fn numbered(width: u32, height: u32, number: u32) -> Picture {
    let (w, h) = (width as usize, height as usize);
    // Long clips reuse levels; no test tells frames 36 apart.
    let level = (20 + (number % 36) * 6) as u8;
    crate::pixels::picture_with(width, height, |out| {
        for (y, row) in out.chunks_exact_mut(w * 4).enumerate() {
            for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                let colour = if y * 2 < h {
                    BARS[x * BARS.len() / w]
                } else if y * 5 < h * 4 {
                    [level; 3]
                } else {
                    // A second digit, so clips up to 1296 frames stay distinct.
                    [(20 + (number / 36) * 6) as u8; 3]
                };
                pixel[..3].copy_from_slice(&colour);
                pixel[3] = 255;
            }
        }
    })
    .unwrap()
}

/// Which frame of a test clip this is.
pub(crate) fn number_of(picture: &Picture) -> u32 {
    let digit = |y| {
        let level = f64::from(sample(picture, 0.5, y)[1]);
        ((level - 20.0) / 6.0).round().max(0.0) as u32
    };
    digit(0.9) * 36 + digit(0.65)
}

/// An MP4 to make: 30 frames a second, optionally with a 500 Hz tone of amplitude 8000.
pub(crate) struct Clip {
    pub width: u32,
    pub height: u32,
    pub frames: u32,
    pub fps: u32,
    pub bitrate: u32,
    pub tone: Option<std::time::Duration>,
}

impl Clip {
    pub fn silent(width: u32, height: u32, frames: u32) -> Self {
        Self {
            width,
            height,
            frames,
            fps: 30,
            bitrate: 4_000_000,
            tone: None,
        }
    }

    pub fn with_tone(width: u32, height: u32, frames: u32) -> Self {
        let length = std::time::Duration::from_secs_f64(f64::from(frames) / 30.0);
        Self {
            tone: Some(length),
            ..Self::silent(width, height, frames)
        }
    }

    pub fn encode(&self) -> Vec<u8> {
        let dir = TempDir::new();
        let path = dir.0.join("clip.mp4");
        self.write(&path);
        std::fs::read(&path).unwrap()
    }

    #[cfg(target_os = "linux")]
    fn write(&self, path: &std::path::Path) {
        use crate::gst::{Pipeline, State};
        use std::time::Duration;

        let audio = require_clip_tools(self.tone.is_some());
        let (w, h, fps) = (self.width, self.height, self.fps);
        let colour = crate::pixels::Colour::for_height(h);
        let matrix = if colour.bt709 { "bt709" } else { "bt601" };
        let video = if crate::gst::has_element("x264enc") {
            format!(
                "x264enc bitrate={} key-int-max=30 bframes=2 speed-preset=veryfast",
                self.bitrate / 1000
            )
        } else {
            format!(
                "openh264enc rate-control=bitrate bitrate={} gop-size=30",
                self.bitrate
            )
        };
        // A few frames of queue: enough for the sound to keep up, not for a whole clip.
        let mut description = format!(
            "mp4mux name=mux ! filesink name=out \
             appsrc name=video format=time block=true max-bytes={} \
             caps=video/x-raw,format=BGRA,width={w},height={h},framerate={fps}/1 \
             ! videoconvert ! video/x-raw,format=I420,colorimetry={matrix} \
             ! {video} ! h264parse ! mux.",
            u64::from(w) * u64::from(h) * 4 * 16
        );
        if let Some(audio) = audio {
            description += &format!(
                " appsrc name=audio format=time \
                 caps=audio/x-raw,format=S16LE,rate=48000,channels=2,layout=interleaved \
                 ! audioconvert ! {audio} ! aacparse ! mux."
            );
        }
        let pipeline = Pipeline::parse(&description).unwrap();
        pipeline
            .element("out")
            .unwrap()
            .set("location", path.to_str().unwrap())
            .unwrap();
        let video = pipeline.element("video").unwrap();
        let audio = audio.map(|_| pipeline.element("audio").unwrap());
        assert!(pipeline.set_state(State::Playing));
        let total = self
            .tone
            .map_or(0, |t| (t.as_secs_f64() * 48_000.0).round() as u64);
        let time = |frames: u64| Duration::from_nanos(frames * 1_000_000_000 / 48_000);
        let step = Duration::from_secs(1) / fps;
        let mut written = 0u64;
        for number in 0..self.frames {
            let picture = numbered(w, h, number);
            assert!(video.push(picture.bgra(), Some(step * number), Some(step)));
            // Sound up to the end of this frame, or all of it after the last.
            let until = if number + 1 == self.frames {
                total
            } else {
                total.min(u64::from(number + 1) * 48_000 / u64::from(fps))
            };
            if let Some(audio) = &audio
                && until > written
            {
                let data: Vec<u8> = (written..until)
                    .flat_map(|i| {
                        let phase = (i % 96) as f64 / 96.0;
                        let value = ((phase * std::f64::consts::TAU).sin() * 8000.0) as i16;
                        let [low, high] = value.to_le_bytes();
                        [low, high, low, high]
                    })
                    .collect();
                assert!(audio.push(&data, Some(time(written)), Some(time(until - written))));
                written = until;
                if written == total {
                    audio.finish();
                }
            }
        }
        video.finish();
        assert!(
            pipeline.wait_end(Duration::from_secs(120)),
            "the test clip was not written"
        );
    }

    #[cfg(windows)]
    fn write(&self, path: &std::path::Path) {
        use crate::codec::mf;
        use windows::Win32::Media::MediaFoundation::*;
        use windows::core::HSTRING;

        let _apartment = crate::com::Apartment::media().unwrap();
        let colour = crate::pixels::Colour::for_height(self.height);
        let describe = |subtype| {
            let format = mf::video_type(subtype).unwrap();
            // SAFETY: attribute writes on a new type.
            unsafe {
                format
                    .SetUINT64(&MF_MT_FRAME_SIZE, mf::pair(self.width, self.height))
                    .unwrap();
                format
                    .SetUINT64(&MF_MT_FRAME_RATE, mf::pair(self.fps, 1))
                    .unwrap();
                format
                    .SetUINT64(&MF_MT_PIXEL_ASPECT_RATIO, mf::pair(1, 1))
                    .unwrap();
                format
                    .SetUINT32(&MF_MT_INTERLACE_MODE, MFVideoInterlace_Progressive.0 as u32)
                    .unwrap();
            }
            mf::set_colour(&format, colour).unwrap();
            format
        };
        let sound = |subtype: &windows::core::GUID, rate: u32| {
            // SAFETY: attribute writes on a new type.
            unsafe {
                let format = MFCreateMediaType().unwrap();
                format
                    .SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Audio)
                    .unwrap();
                format.SetGUID(&MF_MT_SUBTYPE, subtype).unwrap();
                format.SetUINT32(&MF_MT_AUDIO_NUM_CHANNELS, 2).unwrap();
                format
                    .SetUINT32(&MF_MT_AUDIO_SAMPLES_PER_SECOND, 48_000)
                    .unwrap();
                format.SetUINT32(&MF_MT_AUDIO_BITS_PER_SAMPLE, 16).unwrap();
                format
                    .SetUINT32(&MF_MT_AUDIO_AVG_BYTES_PER_SECOND, rate)
                    .unwrap();
                if *subtype == MFAudioFormat_PCM {
                    format.SetUINT32(&MF_MT_AUDIO_BLOCK_ALIGNMENT, 4).unwrap();
                }
                format
            }
        };
        // SAFETY: a sink writer on a file in our own temporary directory.
        unsafe {
            let writer = MFCreateSinkWriterFromURL(&HSTRING::from(path), None, None).unwrap();
            let output = describe(&MFVideoFormat_H264);
            output.SetUINT32(&MF_MT_AVG_BITRATE, self.bitrate).unwrap();
            let video = writer.AddStream(&output).unwrap();
            writer
                .SetInputMediaType(video, &describe(&MFVideoFormat_NV12), None)
                .unwrap();
            let audio = self.tone.map(|_| {
                let stream = writer
                    .AddStream(&sound(&MFAudioFormat_AAC, 20_000))
                    .unwrap();
                writer
                    .SetInputMediaType(stream, &sound(&MFAudioFormat_PCM, 192_000), None)
                    .unwrap();
                stream
            });
            writer.BeginWriting().unwrap();
            let step = 10_000_000 / i64::from(self.fps);
            let total = self
                .tone
                .map_or(0, |t| (t.as_secs_f64() * 48_000.0).round() as u64);
            let mut written = 0u64;
            for number in 0..self.frames {
                let picture = numbered(self.width, self.height, number);
                let (w, h) = (self.width, self.height);
                let sample = mf::sample_with(w as usize * h as usize * 3 / 2, |target| {
                    crate::pixels::bgra_to_nv12(
                        picture.bgra(),
                        w as usize * 4,
                        w,
                        h,
                        colour,
                        target,
                    )
                })
                .unwrap();
                sample.SetSampleTime(i64::from(number) * step).unwrap();
                sample.SetSampleDuration(step).unwrap();
                writer.WriteSample(video, &sample).unwrap();
                // Sound up to the end of this frame, or all of it after the last.
                let until = if number + 1 == self.frames {
                    total
                } else {
                    total.min(u64::from(number + 1) * 48_000 / u64::from(self.fps))
                };
                if let Some(audio) = audio
                    && until > written
                {
                    let count = (until - written) as usize;
                    let sample = mf::sample_with(count * 4, |target| {
                        for (i, frame) in target.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                            let phase = ((written + i as u64) % 96) as f64 / 96.0;
                            let value = ((phase * std::f64::consts::TAU).sin() * 8000.0) as i16;
                            frame[..2].copy_from_slice(&value.to_le_bytes());
                            frame[2..].copy_from_slice(&value.to_le_bytes());
                        }
                        true
                    })
                    .unwrap();
                    sample
                        .SetSampleTime((written * 10_000_000 / 48_000) as i64)
                        .unwrap();
                    sample
                        .SetSampleDuration((count as u64 * 10_000_000 / 48_000) as i64)
                        .unwrap();
                    writer.WriteSample(audio, &sample).unwrap();
                    written = until;
                }
            }
            writer.Finalize().unwrap();
        }
    }
}

/// Moves the MP4 index in front of the media data, as "fast start" files have it.
pub(crate) fn index_first(file: &[u8]) -> Vec<u8> {
    let be = |bytes: &[u8]| u32::from_be_bytes(bytes[..4].try_into().unwrap()) as usize;
    let mut boxes = Vec::new();
    let mut at = 0;
    while at + 8 <= file.len() {
        let size = match be(&file[at..]) {
            0 => file.len() - at,
            1 => u64::from_be_bytes(file[at + 8..at + 16].try_into().unwrap()) as usize,
            size => size,
        };
        boxes.push((&file[at + 4..at + 8], at, size));
        at += size;
    }
    let &(_, moov_at, moov_size) = boxes.iter().find(|b| b.0 == b"moov").unwrap();
    let &(_, data_at, _) = boxes.iter().find(|b| b.0 == b"mdat").unwrap();
    assert!(moov_at > data_at, "already in front");
    let mut moov = file[moov_at..moov_at + moov_size].to_vec();
    // Chunk offsets are absolute, and everything after the insertion moves along.
    for i in 4..moov.len() - 12 {
        let wide = &moov[i..i + 4] == b"co64";
        if !wide && &moov[i..i + 4] != b"stco" {
            continue;
        }
        let count = be(&moov[i + 8..]);
        for n in 0..count {
            if wide {
                let p = i + 12 + n * 8;
                let value = u64::from_be_bytes(moov[p..p + 8].try_into().unwrap());
                moov[p..p + 8].copy_from_slice(&(value + moov_size as u64).to_be_bytes());
            } else {
                let p = i + 12 + n * 4;
                let value = be(&moov[p..]) + moov_size;
                moov[p..p + 4].copy_from_slice(&(value as u32).to_be_bytes());
            }
        }
    }
    let mut out = file[..data_at].to_vec();
    out.extend(moov);
    out.extend_from_slice(&file[data_at..moov_at]);
    out.extend_from_slice(&file[moov_at + moov_size..]);
    out
}

/// Marks the video as shown turned a quarter clockwise, the way phones record portrait.
pub(crate) fn turned(file: &[u8], matrix: [i32; 4]) -> Vec<u8> {
    let at = file.windows(4).position(|w| w == b"tkhd").unwrap();
    assert_eq!(file[at + 4], 0, "version 0 header");
    // Type, flags, five fields, two reserved, four 16-bit fields, then the 3x3 matrix.
    let start = at + 4 + 4 + 20 + 8 + 8;
    let mut out = file.to_vec();
    for (index, value) in [0, 1, 3, 4].into_iter().zip(matrix) {
        out[start + index * 4..][..4].copy_from_slice(&(value << 16).to_be_bytes());
    }
    out
}

/// Runs the named test again as the only thing in a process of its own, so that its memory
/// reading is not disturbed by the other tests. True in that process.
pub(crate) fn alone(test: &str) -> bool {
    const KEY: &str = "AAACORD_VIDEO_ALONE";
    if std::env::var_os(KEY).is_some() {
        return true;
    }
    let child = std::process::Command::new(std::env::current_exe().unwrap())
        .args([test, "--exact", "--test-threads=1"])
        .env(KEY, "1")
        .output()
        .unwrap();
    let said = String::from_utf8_lossy(&child.stdout);
    // A name that matches nothing would otherwise pass.
    assert!(
        child.status.success() && said.contains("1 passed"),
        "{test} failed on its own:\n{said}\n{}",
        String::from_utf8_lossy(&child.stderr)
    );
    false
}
