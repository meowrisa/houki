//! Timings and sizes on synthetic pictures, printed rather than asserted. Run alone:
//! `cargo test --release -p aaacord-video measure -- --ignored --nocapture --test-threads=1`

#[cfg(windows)]
use crate::codec::{EncoderPreference, MediaFoundationCodecs, hardware_encoder_present};
use crate::pixels::{self, Colour, Nv12, Pool};
use crate::player::{MediaSource, Player, PlayerOptions};
use crate::testing::{self, Clip, Random};
use aaacord_types::media::{AccessUnit, EncoderSettings, Picture, VideoCodecs};
use std::time::{Duration, Instant};

/// Processor time of this process so far, user and kernel.
#[cfg(target_os = "linux")]
fn processor() -> Duration {
    let stat = std::fs::read_to_string("/proc/self/stat").unwrap();
    // Fields 14 and 15, counted after the name, in hundredths of a second.
    let ticks: u64 = stat
        .rsplit_once(')')
        .unwrap()
        .1
        .split_whitespace()
        .skip(11)
        .take(2)
        .map(|field| field.parse::<u64>().unwrap())
        .sum();
    Duration::from_millis(ticks * 10)
}

/// Processor time of this process so far, user and kernel.
#[cfg(windows)]
fn processor() -> Duration {
    use windows::Win32::Foundation::FILETIME;
    use windows::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: four out structures for the current process.
    unsafe { GetProcessTimes(GetCurrentProcess(), created, exited, kernel, user) }.unwrap();
    let ticks = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    Duration::from_nanos((ticks(&times[2]) + ticks(&times[3])) * 100)
}

/// Blocky noise scrolling diagonally: harder to code than flat bars, easier than film grain.
fn textured(width: u32, height: u32, count: u32) -> Vec<Picture> {
    let mut random = Random::new(7);
    let tile: Vec<u8> = (0..128 * 128).map(|_| random.byte()).collect();
    (0..count)
        .map(|n| {
            pixels::picture_with(width, height, |out| {
                for (i, pixel) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                    let x = i % width as usize + n as usize * 6;
                    let y = i / width as usize + n as usize * 2;
                    let block = tile[(y / 8 % 128) * 128 + x / 8 % 128];
                    let shade = ((x / 3 + y / 5) % 64) as u8;
                    pixel[0] = block / 2 + shade;
                    pixel[1] = block / 3 + 64;
                    pixel[2] = 220 - block / 2;
                    pixel[3] = 255;
                }
            })
            .unwrap()
        })
        .collect()
}

/// Median and 95th percentile by nearest rank.
fn spread(times: &mut [Duration]) -> String {
    times.sort_unstable();
    let at = |percent: usize| {
        times[(times.len() * percent).div_ceil(100).saturating_sub(1)].as_secs_f64() * 1000.0
    };
    format!("median {:.2} ms, p95 {:.2} ms", at(50), at(95))
}

fn per_frame(wall: Duration, cpu: Duration, frames: u32, fps: u32) -> String {
    let ms = |d: Duration| d.as_secs_f64() * 1000.0 / f64::from(frames);
    format!(
        "{:.2} ms/frame, {:.2} CPU ms/frame = {:.0}% of one core at {fps} fps",
        ms(wall),
        ms(cpu),
        ms(cpu) * f64::from(fps) / 10.0
    )
}

fn codec(codecs: &dyn VideoCodecs, label: &str, width: u32, height: u32, fps: u32, bitrate: u32) {
    const FRAMES: u32 = 120;
    let pictures = textured(width, height, 30);
    let settings = EncoderSettings {
        width,
        height,
        fps,
        bitrate,
    };
    let mut encoder = codecs.encoder(settings).unwrap();
    let mut units = Vec::new();
    let mut unit = AccessUnit::default();
    let (start, cpu) = (Instant::now(), processor());
    let mut times = Vec::new();
    for n in 0..FRAMES {
        let one = Instant::now();
        if encoder
            .encode(&pictures[n as usize % pictures.len()], false, &mut unit)
            .unwrap()
        {
            units.push(unit.clone());
        }
        times.push(one.elapsed());
    }
    let (wall, cpu) = (start.elapsed(), processor() - cpu);
    let bytes: usize = units.iter().map(|u| u.data.len()).sum();
    println!(
        "{label} encode {width}x{height}: {}, {}, {} units, {:.1} Mbit/s",
        per_frame(wall, cpu, FRAMES, fps),
        spread(&mut times),
        units.len(),
        bytes as f64 * 8.0 * f64::from(fps) / f64::from(units.len() as u32) / 1e6
    );
    let mut decoder = codecs.decoder().unwrap();
    let mut decoded = 0u32;
    let (start, cpu) = (Instant::now(), processor());
    times.clear();
    for unit in &units {
        let one = Instant::now();
        decoded += u32::from(decoder.decode(unit).unwrap().is_some());
        times.push(one.elapsed());
    }
    let (wall, cpu) = (start.elapsed(), processor() - cpu);
    println!(
        "decode of that: {}, {} ({decoded} pictures)",
        per_frame(wall, cpu, units.len() as u32, fps),
        spread(&mut times)
    );
}

#[test]
#[ignore = "measurement"]
#[cfg(windows)]
fn measure_software_codec() {
    let codecs = MediaFoundationCodecs {
        preference: EncoderPreference::Software,
    };
    codec(&codecs, "software", 1280, 720, 30, 4_000_000);
    codec(&codecs, "software", 1920, 1080, 60, 8_000_000);
}

#[test]
#[ignore = "measurement"]
#[cfg(target_os = "linux")]
fn measure_software_codec() {
    testing::require_codecs();
    let codecs = crate::codec::GStreamerCodecs;
    codec(&codecs, "software", 1280, 720, 30, 4_000_000);
    codec(&codecs, "software", 1920, 1080, 60, 8_000_000);
}

#[test]
#[ignore = "measurement"]
#[cfg(windows)]
fn measure_hardware_codec() {
    if !hardware_encoder_present() {
        println!("no hardware H.264 encoder");
        return;
    }
    let codecs = MediaFoundationCodecs {
        preference: EncoderPreference::Hardware,
    };
    codec(&codecs, "hardware", 1280, 720, 30, 4_000_000);
    codec(&codecs, "hardware", 1920, 1080, 60, 8_000_000);
}

#[test]
#[ignore = "measurement"]
fn measure_conversions() {
    let time = |label: &str, mut work: Box<dyn FnMut() + '_>| {
        work();
        let start = Instant::now();
        for _ in 0..50 {
            work();
        }
        println!("{label}: {:.2} ms", start.elapsed().as_secs_f64() * 20.0);
    };
    for (w, h) in [(1280u32, 720u32), (1920, 1080)] {
        let picture = &textured(w, h, 1)[0];
        let mut nv12 = vec![0; (w * h * 3 / 2) as usize];
        let colour = Colour::for_height(h);
        let stride = w as usize * 4;
        time(
            &format!("BGRA to NV12 {w}x{h}"),
            Box::new(|| {
                assert!(pixels::bgra_to_nv12(
                    picture.bgra(),
                    stride,
                    w,
                    h,
                    colour,
                    &mut nv12
                ));
            }),
        );
        let view = Nv12 {
            data: &nv12,
            stride: w as usize,
            surface: h as usize,
            left: 0,
            top: 0,
            width: w as usize,
            height: h as usize,
        };
        time(
            &format!("NV12 to BGRA {w}x{h}, new buffer"),
            Box::new(move || drop(pixels::nv12_to_bgra(view, colour, w, h).unwrap())),
        );
        let mut pool = Pool::default();
        time(
            &format!("NV12 to BGRA {w}x{h}, pooled"),
            Box::new(move || drop(pixels::nv12_picture(&mut pool, view, colour, w, h).unwrap())),
        );
        time(
            &format!("NV12 to BGRA {w}x{h} at half size, pooled"),
            Box::new({
                let mut pool = Pool::default();
                move || {
                    drop(pixels::nv12_picture(&mut pool, view, colour, w / 2, h / 2).unwrap());
                }
            }),
        );
    }
    for (from, to) in [
        ((1920u32, 1080u32), (1920, 1080)),
        ((1920, 1080), (1280, 720)),
        ((2560, 1440), (1920, 1080)),
        ((3840, 2160), (1920, 1080)),
    ] {
        let source = &textured(from.0, from.1, 1)[0];
        let mut out = vec![0; (to.0 * to.1 * 4) as usize];
        time(
            &format!("scale {from:?} to {to:?}"),
            Box::new(move || {
                assert!(pixels::scale_bgra(
                    source.bgra(),
                    from.0 as usize * 4,
                    from,
                    to,
                    &mut out
                ));
            }),
        );
    }
}

#[test]
#[ignore = "measurement"]
fn measure_player() {
    for (width, height, limit) in [(1920, 1080, 960), (1920, 1080, 1920)] {
        let mut clip = Clip::with_tone(width, height, 150);
        clip.bitrate = 8_000_000;
        let data: std::sync::Arc<[u8]> = clip.encode().into();
        let before = testing::private_bytes();
        let options = PlayerOptions {
            autoplay: true,
            looping: true,
            max_dimension: limit,
            ..PlayerOptions::default()
        };
        let player = Player::open(MediaSource::Memory(data.clone()), options, None, || {}).unwrap();
        std::thread::sleep(Duration::from_secs(1));
        let (started, cpu) = (Instant::now(), processor());
        let mut peak = 0;
        let mut pictures = 0;
        while started.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(5));
            pictures += u32::from(player.take_picture().is_some());
            peak = peak.max(testing::private_bytes().saturating_sub(before));
        }
        let (cpu, wall) = (processor() - cpu, started.elapsed().as_secs_f64());
        assert_eq!(player.status().error, None);
        println!(
            "player {width}x{height}@30 shown within {limit}: peak {:.0} MiB over a {:.1} MiB file, \
             {pictures} pictures in {wall:.1} s, {:.0}% of one core",
            peak as f64 / 1048576.0,
            data.len() as f64 / 1048576.0,
            cpu.as_secs_f64() / wall * 100.0
        );
        player.pause();
        std::thread::sleep(Duration::from_millis(100));
        let cpu = processor();
        std::thread::sleep(Duration::from_secs(1));
        println!(
            "paused: {:.1} ms CPU in 1 s",
            (processor() - cpu).as_secs_f64() * 1000.0
        );
    }
}
