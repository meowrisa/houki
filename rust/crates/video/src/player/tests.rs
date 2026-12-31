//! The player on MP4 files encoded here from drawn pictures and a synthetic tone, with a
//! sound output that only counts.

use super::*;
use crate::testing::{self, Clip, Random, TempDir, assert_bars};
use std::sync::atomic::{AtomicBool, Ordering};

const WAIT: Duration = Duration::from_secs(20);

#[derive(Default)]
struct Heard {
    samples: Vec<i16>,
    /// Frames accepted since the last reset.
    written: u64,
    played: u64,
    playing: bool,
    resets: u32,
    broken: bool,
    dropped: bool,
}

/// Plays nothing: the test decides how much has been heard.
#[derive(Clone, Default)]
struct Speaker(Arc<Mutex<Heard>>);

impl Speaker {
    fn heard(&self) -> MutexGuard<'_, Heard> {
        self.0.lock().unwrap()
    }
    /// Hears everything supplied, until `done` says so. The check and the advance share
    /// one lock, so nothing of the next stretch is heard by accident.
    fn drain_until(&self, mut done: impl FnMut(&Heard) -> bool) {
        let start = Instant::now();
        loop {
            {
                let mut heard = self.heard();
                if done(&heard) {
                    return;
                }
                heard.played = heard.written;
            }
            assert!(start.elapsed() < WAIT, "gave up draining");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    /// Advances to `time` of the current stretch, waiting for the player to supply it.
    fn advance_to(&self, time: Duration) {
        let target = time.as_millis() as u64 * 48;
        let start = Instant::now();
        loop {
            {
                let mut heard = self.heard();
                heard.played = target.min(heard.written);
                if heard.played == target {
                    return;
                }
            }
            assert!(start.elapsed() < WAIT, "sound never reached {time:?}");
            std::thread::sleep(Duration::from_millis(2));
        }
    }
}

struct Output(Speaker);

impl Drop for Output {
    fn drop(&mut self) {
        self.0.heard().dropped = true;
    }
}

impl SoundOutput for Output {
    fn write(&mut self, samples: &[i16]) -> Result<usize, MediaError> {
        let mut heard = self.0.heard();
        if heard.broken {
            return Err(crate::fail("The device was removed."));
        }
        assert_eq!(samples.len() % 2, 0);
        heard.samples.extend_from_slice(samples);
        heard.written += samples.len() as u64 / 2;
        Ok(samples.len())
    }
    fn played(&self) -> u64 {
        self.0.heard().played
    }
    fn set_playing(&mut self, playing: bool) {
        self.0.heard().playing = playing;
    }
    fn reset(&mut self) {
        let mut heard = self.0.heard();
        heard.written = 0;
        heard.played = 0;
        heard.resets += 1;
    }
}

struct Run {
    player: Player,
    changed: mpsc::Receiver<()>,
}

impl Run {
    fn until(&self, what: &str, done: impl Fn(&PlayerStatus) -> bool) -> PlayerStatus {
        let start = Instant::now();
        loop {
            let status = self.player.status();
            if done(&status) {
                return status;
            }
            assert!(
                start.elapsed() < WAIT,
                "timed out waiting for {what}: {status:?}"
            );
            let _ = self.changed.recv_timeout(Duration::from_millis(5));
        }
    }

    fn ready(&self) -> PlayerStatus {
        let status = self.until("ready", |s| s.ready || s.error.is_some());
        assert_eq!(status.error, None);
        status
    }

    /// Waits for the frame with this number to be offered.
    fn frame(&self, number: u32) -> Picture {
        let start = Instant::now();
        let mut last = None;
        loop {
            if let Some(picture) = self.player.take_picture() {
                let found = testing::number_of(&picture);
                if found == number {
                    return picture;
                }
                last = Some(found);
            }
            assert!(
                start.elapsed() < WAIT,
                "frame {number} never came; last {last:?}, {:?}",
                self.player.status()
            );
            let _ = self.changed.recv_timeout(Duration::from_millis(5));
        }
    }

    fn turns(&self) -> u64 {
        self.player.shared.turns.load(Ordering::Relaxed)
    }
}

fn open_with(
    source: MediaSource,
    options: PlayerOptions,
    speaker: Option<&Speaker>,
    stall: Duration,
) -> Run {
    let (send, changed) = mpsc::channel();
    let sound = speaker.map(|s| Box::new(Output(s.clone())) as Box<dyn SoundOutput>);
    let player = Player::open_with(
        source,
        options,
        sound,
        move || {
            let _ = send.send(());
        },
        stall,
    )
    .unwrap();
    Run { player, changed }
}

/// A stall limit far beyond any pause these tests make on purpose.
fn open(source: MediaSource, options: PlayerOptions, speaker: Option<&Speaker>) -> Run {
    open_with(source, options, speaker, Duration::from_secs(600))
}

fn memory(data: &[u8]) -> MediaSource {
    MediaSource::Memory(data.into())
}

const MS: Duration = Duration::from_millis(1);

#[test]
fn opens_a_buffer_and_shows_the_first_frame() {
    let clip = Clip::silent(320, 180, 30).encode();
    let run = open(memory(&clip), PlayerOptions::default(), None);
    let status = run.ready();
    assert!(!status.playing && !status.ended && !status.buffering && !status.has_audio);
    assert_eq!(status.position, Duration::ZERO);
    let duration = status.duration.unwrap();
    assert!(
        duration.abs_diff(Duration::from_secs(1)) < 100 * MS,
        "{duration:?}"
    );
    let picture = run.frame(0);
    assert_eq!((picture.width, picture.height), (320, 180));
    assert_bars(&picture, 8);
    assert!(
        run.player.take_picture().is_none(),
        "newest only, taken once"
    );
}

#[test]
fn opens_a_file_and_scales_large_video_within_the_limit() {
    // 1080 rows are coded as 1088; the eight extra ones must not show.
    let clip = Clip::silent(1920, 1080, 3).encode();
    let dir = TempDir::new();
    let path = dir.0.join("a clip with spaces.mp4");
    std::fs::write(&path, &clip).unwrap();
    for (limit, expected) in [(960, (960, 540)), (4096, (1920, 1080)), (321, (321, 181))] {
        let options = PlayerOptions {
            max_dimension: limit,
            ..PlayerOptions::default()
        };
        let run = open(MediaSource::File(path.clone()), options, None);
        run.ready();
        let picture = run.frame(0);
        assert_eq!((picture.width, picture.height), expected);
        assert_bars(&picture, 8);
        // The last row is still the band, not padding.
        assert_eq!(
            testing::sample(&picture, 0.5, 0.995),
            testing::sample(&picture, 0.5, 0.9)
        );
        drop(run);
    }
    // The file is only read, and released with the player.
    std::fs::remove_file(&path).unwrap();
}

#[test]
fn odd_video_sizes_keep_their_colours() {
    for (w, h) in [(322, 182), (642, 362), (240, 426)] {
        let run = open(
            memory(&Clip::silent(w, h, 3).encode()),
            PlayerOptions::default(),
            None,
        );
        run.ready();
        let picture = run.frame(0);
        assert_eq!((picture.width, picture.height), (w, h));
        assert_bars(&picture, 8);
    }
}

#[test]
fn plays_to_the_end_on_the_wall_clock_and_replays() {
    let clip = Clip::silent(320, 180, 15).encode();
    let options = PlayerOptions {
        autoplay: true,
        ..PlayerOptions::default()
    };
    let started = Instant::now();
    let run = open(memory(&clip), options, None);
    let status = run.until("the end", |s| s.ended);
    assert!(
        started.elapsed() >= 450 * MS,
        "did not rush: {:?}",
        started.elapsed()
    );
    assert!(!status.playing);
    assert_eq!(Some(status.position), status.duration);
    run.frame(14);
    run.player.play();
    let status = run.until("replay", |s| s.playing && !s.ended);
    assert!(status.position < 400 * MS);
    run.until("the end again", |s| s.ended);
    run.frame(14);
}

#[test]
fn pausing_holds_the_position_and_stops_the_thread() {
    let clip = Clip::silent(320, 180, 300).encode();
    let run = open(memory(&clip), PlayerOptions::default(), None);
    run.ready();
    let idle = |label: &str| {
        std::thread::sleep(50 * MS);
        let turns = run.turns();
        let position = run.player.status().position;
        std::thread::sleep(200 * MS);
        assert_eq!(run.turns(), turns, "{label}: the thread must not wake");
        assert_eq!(run.player.status().position, position, "{label}");
        position
    };
    idle("before playing");
    run.player.play();
    run.until("progress", |s| s.position > 200 * MS);
    run.player.pause();
    let paused = idle("paused");
    run.player.play();
    run.until("resume", |s| s.position > paused + 100 * MS);
    run.player.set_visible(false);
    let hidden = idle("hidden");
    assert!(run.player.status().playing, "still wants to play");
    run.player.set_visible(true);
    run.until("visible again", |s| s.position > hidden + 100 * MS);
    run.player.toggle();
    idle("toggled off");
}

#[test]
fn the_sound_output_is_the_clock() {
    let clip = Clip::with_tone(320, 180, 60).encode();
    let speaker = Speaker::default();
    let run = open(memory(&clip), PlayerOptions::default(), Some(&speaker));
    assert!(run.ready().has_audio);
    run.frame(0);
    assert!(!speaker.heard().playing);
    run.player.play();
    // Nothing is heard, so nothing moves, however long it takes.
    std::thread::sleep(400 * MS);
    assert!(run.player.take_picture().is_none());
    assert_eq!(run.player.status().position, Duration::ZERO);
    assert!(speaker.heard().playing);
    let buffered = speaker.heard().written;
    assert!((12_000..24_000).contains(&buffered), "bounded: {buffered}");
    speaker.advance_to(500 * MS);
    run.frame(15);
    speaker.advance_to(1000 * MS);
    run.frame(30);
    let status = run.until("position", |s| s.position >= 999 * MS);
    assert!(status.position < 1100 * MS);
    run.player.pause();
    run.until("held", |_| !speaker.heard().playing);
}

#[test]
fn volume_and_mute_scale_what_is_heard() {
    let clip = Clip::with_tone(320, 180, 60).encode();
    let peak = |options: PlayerOptions| {
        let speaker = Speaker::default();
        let run = open(memory(&clip), options, Some(&speaker));
        run.ready();
        run.player.play();
        speaker.advance_to(400 * MS);
        let heard = speaker.heard();
        // Past the encoder's lead-in.
        heard.samples[19_200..]
            .iter()
            .map(|s| i32::from(*s).abs())
            .max()
            .unwrap()
    };
    let with = |volume, muted| {
        peak(PlayerOptions {
            volume,
            muted,
            ..PlayerOptions::default()
        })
    };
    let full = with(1.0, false);
    assert!((6000..11_000).contains(&full), "tone of 8000: {full}");
    let quarter = with(0.25, false);
    assert!(
        (full / 5..full / 3).contains(&quarter),
        "{quarter} of {full}"
    );
    assert_eq!(with(1.0, true), 0);
    assert_eq!(with(0.0, false), 0);
    assert_eq!(with(f32::NAN, false), 0);
    assert!(with(9.0, false) <= full + 200);
}

#[test]
fn seeking_shows_the_frame_at_that_time() {
    let clip = Clip::with_tone(320, 180, 90).encode();
    let speaker = Speaker::default();
    let run = open(memory(&clip), PlayerOptions::default(), Some(&speaker));
    run.ready();
    run.frame(0);
    for (to, number) in [(1500, 45), (2500, 75), (500, 15), (0, 0), (2000, 60)] {
        run.player.seek(to * MS);
        run.frame(number);
        let status = run.until("seek done", |s| !s.buffering);
        assert!(status.position.abs_diff(to * MS) < 5 * MS, "{status:?}");
        assert!(!status.playing && !status.ended);
    }
    // Past the end is the last frame.
    run.player.seek(Duration::from_secs(600));
    run.frame(89);
    // Playing on from a seek follows the output from that point.
    run.player.seek(1000 * MS);
    run.frame(30);
    run.player.play();
    speaker.advance_to(500 * MS);
    run.frame(45);
    let position = run.player.status().position;
    assert!(position.abs_diff(1500 * MS) < 40 * MS, "{position:?}");
}

#[test]
fn looping_starts_over_without_ending() {
    let clip = Clip::with_tone(320, 180, 15).encode();
    let speaker = Speaker::default();
    let options = PlayerOptions {
        looping: true,
        autoplay: true,
        ..PlayerOptions::default()
    };
    let run = open(memory(&clip), options, Some(&speaker));
    run.ready();
    run.frame(0);
    for _ in 0..3 {
        let resets = speaker.heard().resets;
        speaker.drain_until(|heard| heard.resets != resets);
        run.frame(0);
        assert!(!run.player.status().ended);
    }
    run.player.set_looping(false);
    speaker.drain_until(|_| run.player.status().ended);
    assert!(!speaker.heard().playing);
}

#[test]
fn sound_shorter_than_the_picture_hands_over_to_the_wall_clock() {
    let mut clip = Clip::with_tone(320, 180, 30);
    clip.tone = Some(Duration::from_millis(300));
    let speaker = Speaker::default();
    let options = PlayerOptions {
        autoplay: true,
        ..PlayerOptions::default()
    };
    let run = open(memory(&clip.encode()), options, Some(&speaker));
    run.ready();
    speaker.drain_until(|_| run.player.status().ended);
    run.frame(29);
}

#[test]
fn a_failed_or_stuck_output_never_freezes_the_picture() {
    let clip = Clip::with_tone(320, 180, 30).encode();
    let options = PlayerOptions {
        autoplay: true,
        ..PlayerOptions::default()
    };
    let broken = Speaker::default();
    broken.heard().broken = true;
    let run = open(memory(&clip), options, Some(&broken));
    let status = run.until("end without sound", |s| s.ended);
    assert!(!status.has_audio);
    assert!(broken.heard().dropped);
    // Accepts sound but never plays it.
    let stuck = Speaker::default();
    let run = open_with(memory(&clip), options, Some(&stuck), 200 * MS);
    let status = run.until("end despite the stall", |s| s.ended);
    assert!(!status.has_audio);
    run.frame(29);
}

#[test]
fn without_an_output_a_file_with_sound_is_silent_and_on_time() {
    let clip = Clip::with_tone(320, 180, 9).encode();
    let options = PlayerOptions {
        autoplay: true,
        ..PlayerOptions::default()
    };
    let run = open(memory(&clip), options, None);
    let status = run.until("end", |s| s.ended);
    assert!(!status.has_audio);
    run.frame(8);
}

#[test]
fn bad_input_reports_an_error_and_keeps_memory_bounded() {
    let refused = |source: MediaSource| {
        let options = PlayerOptions {
            autoplay: true,
            ..PlayerOptions::default()
        };
        let run = open(source, options, None);
        let status = run.until("an error", |s| s.error.is_some());
        assert!(!status.ready && !status.playing && !status.buffering);
        run.player.play();
        assert!(!run.player.status().playing);
        status.error.unwrap()
    };
    for data in [
        &b""[..],
        b"RIFF....AVI ",
        b"not a video at all",
        b"\0\0\0\x18ftypmp42",
    ] {
        refused(memory(data));
    }
    refused(MediaSource::File("Z:/no/such/file.mp4".into()));
    let dir = TempDir::new();
    let path = dir.0.join("text.mp4");
    std::fs::write(&path, b"this is text").unwrap();
    assert_eq!(
        &*refused(MediaSource::File(path)).0,
        "Unsupported video type."
    );
}

#[test]
fn truncated_files_fail_or_stop_without_hanging() {
    let clip = Clip::with_tone(320, 180, 60).encode();
    // The index is at the end, so nothing can be read without it.
    let run = open(
        memory(&clip[..clip.len() / 2]),
        PlayerOptions::default(),
        None,
    );
    run.until("an error", |s| s.error.is_some());
    // With the index in front, what is there plays and the rest is missed.
    let front = testing::index_first(&clip);
    let options = PlayerOptions {
        autoplay: true,
        ..PlayerOptions::default()
    };
    let whole = open(memory(&front), options, None);
    whole.until("the end of the whole file", |s| s.ended);
    whole.frame(59);
    for length in [front.len() * 3 / 4, front.len() / 2, front.len() / 3] {
        let run = open(memory(&front[..length]), options, None);
        run.until("end or error", |s| s.ended || s.error.is_some());
    }
}

#[test]
fn damaged_files_never_panic_or_hang() {
    if !testing::alone("player::tests::damaged_files_never_panic_or_hang") {
        return;
    }
    let clip = testing::index_first(&Clip::with_tone(160, 96, 12).encode());
    let mut random = Random::new(0x0f1e_2d3c);
    let before = testing::private_bytes();
    for round in 0..150 {
        let mut data = clip.clone();
        match round % 3 {
            0 => {
                for _ in 0..1 + random.below(20) {
                    let at = 8 + random.below(data.len() - 8);
                    data[at] = random.byte();
                }
            }
            1 => {
                // Sizes and counts in the index.
                for _ in 0..1 + random.below(3) {
                    let at = 8 + random.below(1000.min(data.len() - 12));
                    data[at..at + 4].copy_from_slice(&(random.next() as u32).to_be_bytes());
                }
            }
            _ => {
                data.truncate(32);
                data.extend((0..random.below(4000)).map(|_| random.byte()));
            }
        }
        let options = PlayerOptions {
            autoplay: true,
            ..PlayerOptions::default()
        };
        let run = open(memory(&data), options, None);
        // Damaged timestamps may stretch playback; reaching a frame or an error is enough.
        run.until("a frame or an error", |s| s.ready || s.error.is_some());
        if let Some(picture) = run.player.take_picture() {
            assert!(picture.width <= 960 && picture.height <= 960);
        }
    }
    let grown = testing::private_bytes().saturating_sub(before);
    assert!(grown < 400 * 1024 * 1024, "grew {grown} bytes");
}

#[test]
fn teardown_in_any_state_drops_the_output() {
    let clip = Clip::with_tone(320, 180, 30).encode();
    for stage in 0..5 {
        let speaker = Speaker::default();
        let run = open(memory(&clip), PlayerOptions::default(), Some(&speaker));
        match stage {
            0 => {}
            1 => {
                run.ready();
            }
            2 => {
                run.ready();
                run.player.play();
            }
            3 => run.player.seek(500 * MS),
            _ => {
                run.player.play();
                run.player.set_visible(false);
            }
        }
        let started = Instant::now();
        drop(run);
        assert!(started.elapsed() < Duration::from_secs(5));
        assert!(speaker.heard().dropped, "stage {stage}: the thread is gone");
    }
    // A callback that outlives interest in it.
    let dropped = Arc::new(AtomicBool::new(false));
    struct Flag(Arc<AtomicBool>);
    impl Drop for Flag {
        fn drop(&mut self) {
            self.0.store(true, Ordering::SeqCst);
        }
    }
    let flag = Flag(dropped.clone());
    drop(
        Player::open(memory(&clip), PlayerOptions::default(), None, move || {
            let _ = &flag;
        })
        .unwrap(),
    );
    assert!(dropped.load(Ordering::SeqCst), "nothing is leaked");
}

#[test]
fn supported_names_and_containers() {
    for name in ["a.mp4", "A.WEBM", "b.mov", "c.m4v", "d.mkv"] {
        assert!(is_supported_video(name), "{name}");
    }
    for name in ["a.gif", "a.avi", "mp4", "a.mp4.exe"] {
        assert!(!is_supported_video(name), "{name}");
    }
    use super::content_type;
    assert_eq!(content_type(b"\0\0\0\x20ftypisom"), Some("video/mp4"));
    assert_eq!(
        content_type(&[0x1a, 0x45, 0xdf, 0xa3, 0]),
        Some("video/webm")
    );
    assert_eq!(content_type(b"\0\0\0\x08wide"), Some("video/mp4"));
    assert_eq!(content_type(b"GIF89a.."), None);
    assert_eq!(content_type(b"\x30\x26\xb2\x75\x8e\x66\xcf\x11"), None);
    assert_eq!(content_type(b"short"), None);
}

#[test]
fn portrait_recordings_are_turned_upright() {
    let clip = Clip::silent(320, 180, 3).encode();
    let red = testing::BARS[0];
    let near = |sample: [u8; 3]| sample.iter().zip(red).all(|(a, b)| a.abs_diff(b) <= 12);
    // The track matrix, the upright size and where the stored top-left corner ends up.
    for (matrix, size, corner) in [
        ([1, 0, 0, 1], (320, 180), (0.02, 0.02)),
        ([0, 1, -1, 0], (180, 320), (0.98, 0.02)),
        ([-1, 0, 0, -1], (320, 180), (0.98, 0.98)),
        ([0, -1, 1, 0], (180, 320), (0.02, 0.98)),
    ] {
        let run = open(
            memory(&testing::turned(&clip, matrix)),
            PlayerOptions::default(),
            None,
        );
        run.ready();
        let picture = run.player.take_picture().unwrap();
        assert_eq!((picture.width, picture.height), size, "{matrix:?}");
        let found = testing::sample(&picture, corner.0, corner.1);
        assert!(near(found), "{matrix:?}: {found:?}");
    }
}

/// Containers and codecs the other tests' clips do not use, made with GStreamer.
#[cfg(target_os = "linux")]
mod formats {
    use super::*;
    use crate::gst::has_element;

    const RED: [u8; 3] = [0, 0, 255];

    /// A second of red, 30 frames, through `coded` into `muxer`, with a tone through
    /// `sound` when there is one.
    fn clip(size: (u32, u32), coded: &str, muxer: &str, sound: Option<&str>) -> Vec<u8> {
        let (width, height) = size;
        let mut line = format!(
            "{muxer} name=mux ! filesink name=out \
             videotestsrc num-buffers=30 pattern=red \
             ! video/x-raw,format=I420,width={width},height={height},framerate=30/1 \
             ! videoconvert ! {coded} ! mux."
        );
        if let Some(sound) = sound {
            line += &format!(
                " audiotestsrc num-buffers=50 samplesperbuffer=960 freq=500 volume=0.25 \
                 ! audio/x-raw,rate=48000,channels=1 ! audioconvert ! {sound} ! mux."
            );
        }
        testing::launched(&line)
    }

    /// False when this system cannot make the clip, which only the optional codecs may.
    fn can(elements: &[&str]) -> bool {
        testing::require_codecs();
        let missing: Vec<_> = elements.iter().filter(|name| !has_element(name)).collect();
        if !missing.is_empty() {
            eprintln!("NOTE: skipped, missing {missing:?}");
        }
        missing.is_empty()
    }

    fn assert_red(picture: &Picture, size: (u32, u32)) {
        assert_eq!((picture.width, picture.height), size);
        for (x, y) in [(0.02, 0.02), (0.5, 0.5), (0.98, 0.98)] {
            let found = testing::sample(picture, x, y);
            assert!(
                found.iter().zip(RED).all(|(a, b)| a.abs_diff(b) <= 12),
                "{found:?} at {x}, {y}"
            );
        }
    }

    /// Plays with sound to the end, seeking once on the way.
    fn plays(data: &[u8], size: (u32, u32), audible: bool) {
        let speaker = Speaker::default();
        let run = open(memory(data), PlayerOptions::default(), Some(&speaker));
        let status = run.ready();
        assert_eq!(status.has_audio, audible);
        if let Some(duration) = status.duration {
            assert!(duration.abs_diff(1000 * MS) < 150 * MS, "{duration:?}");
        }
        let picture = run.player.take_picture().expect("a first picture");
        assert_red(&picture, size);
        run.player.seek(500 * MS);
        let status = run.until("seek", |s| !s.buffering);
        assert!(status.position.abs_diff(500 * MS) < 5 * MS, "{status:?}");
        assert_red(&run.player.take_picture().expect("after a seek"), size);
        run.player.play();
        speaker.drain_until(|_| run.player.status().ended);
        assert_eq!(run.player.status().error, None);
        if audible {
            let heard = speaker.heard();
            let peak = heard.samples.iter().map(|s| s.unsigned_abs()).max();
            assert!(peak > Some(4000), "{peak:?}");
        }
    }

    #[test]
    fn webm_with_vp8_and_opus() {
        if can(&["vp8enc", "opusenc", "webmmux"]) {
            let data = clip((320, 180), "vp8enc deadline=1", "webmmux", Some("opusenc"));
            plays(&data, (320, 180), true);
        }
    }

    #[test]
    fn webm_with_vp9_and_vorbis_at_an_odd_size() {
        if can(&["vp9enc", "vorbisenc", "webmmux"]) {
            let data = clip(
                (321, 181),
                "vp9enc deadline=1",
                "webmmux",
                Some("vorbisenc"),
            );
            plays(&data, (321, 181), true);
        }
    }

    #[test]
    fn matroska_with_h264_and_mp3() {
        if can(&["x264enc", "lamemp3enc", "matroskamux", "h264parse"]) {
            let data = clip(
                (322, 182),
                "x264enc ! h264parse",
                "matroskamux",
                Some("lamemp3enc ! mpegaudioparse"),
            );
            plays(&data, (322, 182), true);
        }
    }

    #[test]
    fn mp4_with_hevc() {
        if can(&["x265enc", "h265parse", "mp4mux"]) {
            let data = clip((320, 180), "x265enc ! h265parse", "mp4mux", None);
            plays(&data, (320, 180), false);
        }
    }

    #[test]
    fn mp4_with_av1() {
        if can(&["av1enc", "av1parse", "mp4mux"]) {
            let data = clip((320, 180), "av1enc cpu-used=8 ! av1parse", "mp4mux", None);
            plays(&data, (320, 180), false);
        }
    }

    #[test]
    fn ten_bit_video() {
        if can(&["x264enc", "h264parse", "mp4mux"]) {
            let data = clip(
                (320, 180),
                "video/x-raw,format=I420_10LE ! x264enc ! h264parse",
                "mp4mux",
                None,
            );
            plays(&data, (320, 180), false);
        }
    }

    #[test]
    fn a_file_without_sound_needs_no_output() {
        let data = Clip::silent(320, 180, 30).encode();
        let speaker = Speaker::default();
        let started = Instant::now();
        let run = open(memory(&data), PlayerOptions::default(), Some(&speaker));
        assert!(!run.ready().has_audio);
        assert!(started.elapsed() < Duration::from_secs(15), "no waiting");
    }

    #[test]
    fn what_is_not_allowed_says_why() {
        if !can(&["avenc_mpeg4", "vp8enc", "voaacenc", "aacparse", "mp4mux"]) {
            return;
        }
        let why = |data: &[u8]| {
            let run = open(memory(data), PlayerOptions::default(), None);
            run.until("an error", |s| s.error.is_some())
                .error
                .unwrap()
                .0
                .to_string()
        };
        // A decoder that is installed but not on the list is not used.
        let old = clip((320, 180), "avenc_mpeg4", "mp4mux", None);
        assert_eq!(why(&old), "This video format is unavailable.");
        let wide = clip((8200, 16), "vp8enc deadline=1", "webmmux", None);
        assert_eq!(why(&wide), "The video is too large to play.");
        let sound = testing::launched(
            "audiotestsrc num-buffers=20 ! audioconvert ! voaacenc ! aacparse \
             ! mp4mux ! filesink name=out",
        );
        assert_eq!(why(&sound), "Video unavailable.");
    }

    /// Run in a process whose registry ranks every H.264 decoder out of use.
    #[test]
    fn a_missing_decoder_names_the_plugin() {
        const RANKS: &str = "GST_PLUGIN_FEATURE_RANK";
        const NAME: &str = "player::tests::formats::a_missing_decoder_names_the_plugin";
        if std::env::var_os(RANKS).is_some() {
            // The clip is made with encoders, which the ranks leave alone.
            let data = Clip::silent(320, 180, 3).encode();
            let run = open(memory(&data), PlayerOptions::default(), None);
            let status = run.until("an error", |s| s.error.is_some());
            assert_eq!(
                &*status.error.unwrap().0,
                "Install the GStreamer H.264 plugin to play this."
            );
            return;
        }
        testing::require_codecs();
        let child = std::process::Command::new(std::env::current_exe().unwrap())
            .args([NAME, "--exact", "--test-threads=1"])
            .env(RANKS, "avdec_h264:NONE,openh264dec:NONE")
            .output()
            .unwrap();
        let said = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && said.contains("1 passed"),
            "{said}"
        );
    }
}
