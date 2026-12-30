//! `--bench`: start-up, tab switching, scrolling and idle costs of the demo in a hidden
//! window. A hidden window gets no paint messages, so a "frame" here is the CPU side of
//! one: layout, text shaping and building the scene. GPU present is not included.

use crate::{Looks, shot::Status};
use aaacord::{
    frame,
    shell::{Cmd, Shell},
    store::{MessageChange, Store, StoreEvent},
};
use aaacord_state::Settings;
use aaacord_types::{Id, Post};
use gpui::{
    App, AppContext as _, AsyncWindowContext, Entity, PlatformInput, ScrollDelta, ScrollEvent,
    WindowOptions, point, px, size,
};
use std::{
    sync::Arc,
    time::{Duration, Instant},
};

const MESSAGES: usize = 2000;
const FRAMES: usize = 600;
const SWITCHES: usize = 240;
/// Idle-CPU budget over a 5 s settled window.
const MAX_IDLE_CPU_MS: f64 = 5.0;
const ROOMS: [&str; 8] = [
    "studio/pixel-art",
    "dm/Mika",
    "dev/graphics",
    "studio/general",
    "studio/announcements",
    "studio/gameplay",
    "dm/Tess",
    "dm/nico",
];
/// Value at `fraction` of the sorted samples.
fn percentile(sorted: &[f64], fraction: f64) -> f64 {
    let at = ((sorted.len().saturating_sub(1)) as f64 * fraction).round() as usize;
    sorted.get(at).copied().unwrap_or(0.)
}

/// Private bytes and CPU time of this process.
#[cfg(windows)]
fn usage() -> Option<(u64, Duration)> {
    use windows::Win32::{
        Foundation::FILETIME,
        System::{
            ProcessStatus::{
                GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS, PROCESS_MEMORY_COUNTERS_EX,
            },
            Threading::{GetCurrentProcess, GetProcessTimes},
        },
    };
    let mut memory = PROCESS_MEMORY_COUNTERS_EX::default();
    let size = std::mem::size_of::<PROCESS_MEMORY_COUNTERS_EX>() as u32;
    let mut times = [FILETIME::default(); 4];
    let [created, exited, kernel, user] = &mut times;
    // SAFETY: the pseudo handle is always valid and `size` matches the struct passed.
    unsafe {
        let process = GetCurrentProcess();
        GetProcessMemoryInfo(
            process,
            (&raw mut memory).cast::<PROCESS_MEMORY_COUNTERS>(),
            size,
        )
        .ok()?;
        GetProcessTimes(process, created, exited, kernel, user).ok()?;
    }
    let ticks = |t: &FILETIME| u64::from(t.dwHighDateTime) << 32 | u64::from(t.dwLowDateTime);
    let cpu = Duration::from_nanos((ticks(&times[2]) + ticks(&times[3])) * 100);
    Some((memory.PrivateUsage as u64, cpu))
}

#[cfg(target_os = "linux")]
fn usage() -> Option<(u64, Duration)> {
    let rollup = std::fs::read_to_string("/proc/self/smaps_rollup").ok()?;
    let mut private_kib = 0;
    for line in rollup.lines() {
        if line.starts_with("Private_Clean:") || line.starts_with("Private_Dirty:") {
            private_kib += line.split_whitespace().nth(1)?.parse::<u64>().ok()?;
        }
    }
    let mut cpu = std::mem::MaybeUninit::uninit();
    // SAFETY: successful clock_gettime initializes the supplied timespec.
    let cpu = unsafe {
        if libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, cpu.as_mut_ptr()) != 0 {
            return None;
        }
        cpu.assume_init()
    };
    Some((
        private_kib * 1024,
        Duration::new(cpu.tv_sec as u64, cpu.tv_nsec as u32),
    ))
}

#[cfg(not(any(windows, target_os = "linux")))]
fn usage() -> Option<(u64, Duration)> {
    None
}

fn memory_line(label: &str) {
    match usage() {
        Some((bytes, _)) => println!(
            "private memory, {label}: {:.1} MiB",
            bytes as f64 / 1_048_576.
        ),
        None => println!("private memory, {label}: unavailable"),
    }
}

fn millis(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.
}

/// Switches to a room and draws the frame that shows it. Two updates, because store events
/// reach the views only once the first one ends.
fn switch(shell: &Entity<Shell>, room: &str, cx: &mut AsyncWindowContext) -> gpui::Result<f64> {
    let started = Instant::now();
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.run(Cmd::Open(Id::from(room)), window, cx)
        })
    })?;
    cx.update(|window, cx| window.draw(cx).clear(cx))?;
    Ok(millis(started.elapsed()))
}

fn history(count: usize) -> Vec<Arc<Post>> {
    const LINES: [&str; 5] = [
        "I pushed the new tile set. The shore pieces should line up now.",
        "Perfect.",
        "The windows on the far side could flicker on as the sun goes down, one row at a \
         time, so the skyline still reads well on the handheld.",
        "Are you keeping the old palette for the train stop?",
        "**Frame 18** is dusk. `320 × 144`, scaled up with nearest neighbor.",
    ];
    const PEOPLE: [&str; 4] = ["Mika", "Tess", "nico", "Rowan"];
    let start = chrono::Utc::now() - chrono::Duration::minutes(count as i64 * 3);
    (0..count)
        .map(|n| {
            let author = PEOPLE[n % PEOPLE.len()];
            Arc::new(Post::new(
                format!("{}", 1_000_000 + n),
                author,
                author,
                LINES[n * 7 % LINES.len()],
                start + chrono::Duration::minutes(n as i64 * 3),
            ))
        })
        .collect()
}

fn check_idle_cpu(idle_ms: f64) -> Result<(), String> {
    if idle_ms > MAX_IDLE_CPU_MS {
        Err(format!(
            "OPT-11 idle-CPU guard failed: {idle_ms:.1} ms over 5 s exceeds {MAX_IDLE_CPU_MS:.1} ms budget"
        ))
    } else {
        Ok(())
    }
}

async fn measure(
    store: Entity<Store>,
    shell: Entity<Shell>,
    status: &Status,
    cx: &mut AsyncWindowContext,
) -> gpui::Result<()> {
    let pause = |cx: &AsyncWindowContext, millis| {
        cx.background_executor()
            .timer(Duration::from_millis(millis))
    };
    pause(cx, 1000).await;
    cx.update(|window, cx| window.draw(cx).clear(cx))?;
    if cx.update(|_, cx| store.read(cx).settings().background.enabled)? {
        let Some((width, height)) = cx.update(|_, cx| shell.read(cx).wallpaper_size())? else {
            status.fail("Benchmark background did not load");
            return Ok(());
        };
        println!("background texture: {width}x{height}");
    }
    if !aaacord::media::twemoji_available() {
        status.fail("Twemoji archive missing or failed to decode '🐾'");
        return Ok(());
    }
    let initial_bounds = cx.update(|_, cx| {
        shell
            .read(cx)
            .conversation()
            .map(|c| c.read(cx).viewport_bounds(cx))
    })?;
    match initial_bounds {
        Some(bounds) if bounds.size.height >= px(200.) && bounds.size.width >= px(200.) => {}
        other => {
            status.fail(format!(
                "conversation viewport collapsed after initial draw: {other:?}"
            ));
            return Ok(());
        }
    }
    // Settle pause before sampling idle CPU.
    pause(cx, 1800).await;
    memory_line("demo idle");
    let before = usage();
    pause(cx, 5000).await;
    match (before, usage()) {
        (Some((_, before)), Some((_, after))) => {
            let idle_ms = millis(after - before);
            println!(
                "idle CPU over 5 s: {:.1} ms ({:.2} % of one core)",
                idle_ms,
                (after - before).as_secs_f64() / 5. * 100.
            );
            if let Err(msg) = check_idle_cpu(idle_ms) {
                status.fail(msg);
                return Ok(());
            }
        }
        _ => println!("idle CPU over 5 s: unavailable"),
    }

    let mut cold = Vec::with_capacity(ROOMS.len());
    for room in ROOMS {
        cold.push(switch(&shell, room, cx)?);
    }
    let held = cx.update(|_, cx| shell.read(cx).cached_rooms())?;
    cold.sort_by(f64::total_cmp);
    println!(
        "first visit to a room ({} rooms, {held} kept): median {:.2} ms, max {:.2} ms",
        ROOMS.len(),
        percentile(&cold, 0.5),
        percentile(&cold, 1.0),
    );
    let mut warm = Vec::with_capacity(SWITCHES);
    for n in 0..SWITCHES {
        warm.push(switch(&shell, ROOMS[n % ROOMS.len()], cx)?);
    }
    let shown = cx.update(|_, cx| store.read(cx).workspace().current_id().cloned())?;
    if shown.as_deref() != Some(ROOMS[(SWITCHES - 1) % ROOMS.len()]) || held < ROOMS.len() {
        println!("WARNING: the switches did not reach the rooms; numbers are not valid");
    }
    warm.sort_by(f64::total_cmp);
    println!(
        "warm tab switch ({SWITCHES} switches, {} rooms, CPU only): median {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        ROOMS.len(),
        percentile(&warm, 0.5),
        percentile(&warm, 0.95),
        percentile(&warm, 1.0),
    );
    memory_line("after visiting 8 rooms");

    switch(&shell, ROOMS[0], cx)?;
    let scroll_bounds = cx.update(|_, cx| {
        shell
            .read(cx)
            .conversation()
            .map(|c| c.read(cx).viewport_bounds(cx))
    })?;
    match scroll_bounds {
        Some(bounds) if bounds.size.height >= px(200.) && bounds.size.width >= px(200.) => {}
        other => {
            status.fail(format!(
                "conversation viewport collapsed before scroll benchmark: {other:?}"
            ));
            return Ok(());
        }
    }
    let loading = Instant::now();
    cx.update(|_, cx| {
        let room = Id::from(ROOMS[0]);
        let posts = history(MESSAGES);
        store.update(cx, |store, cx| {
            let event = StoreEvent::Messages {
                room: room.clone(),
                change: MessageChange::Reset,
            };
            store.edit([event], cx, |space, _| {
                if let Some(room) = space.room_mut(&room) {
                    room.messages = posts;
                }
            });
        });
    })?;
    cx.update(|window, cx| window.draw(cx).clear(cx))?;
    println!(
        "load and draw {MESSAGES} messages: {:.1} ms",
        millis(loading.elapsed())
    );

    let mut frames = Vec::with_capacity(FRAMES);
    for frame in 0..FRAMES {
        // Up through history, then back down, three rows at a time.
        let step = if frame < FRAMES / 2 { 120. } else { -120. };
        let started = Instant::now();
        cx.update(|window, cx| {
            let view = window.viewport_size();
            let wheel = ScrollEvent {
                position: point(view.width * 0.6, view.height * 0.5),
                delta: ScrollDelta::Pixels(point(px(0.), px(step))),
                ..Default::default()
            };
            window.dispatch_event(PlatformInput::Scroll(wheel), cx);
        })?;
        cx.update(|window, cx| window.draw(cx).clear(cx))?;
        frames.push(millis(started.elapsed()));
    }
    frames.sort_by(f64::total_cmp);
    println!(
        "frame while scrolling ({FRAMES} frames, CPU only): median {:.2} ms, p95 {:.2} ms, max {:.2} ms",
        percentile(&frames, 0.5),
        percentile(&frames, 0.95),
        percentile(&frames, 1.0),
    );
    memory_line("after scrolling 2,000 messages");
    Ok(())
}

pub fn run(start: Instant, entered: Duration, looks: Looks, status: Status, cx: &mut App) {
    let mut settings = Settings::default();
    looks.apply(&mut settings);
    // An explicit synthetic fixture only. The benchmark never reads saved settings.
    if let Ok(path) = std::env::var("AAACORD_BENCH_BACKGROUND") {
        settings.background.enabled = true;
        settings.background.path = path;
    }
    aaacord::init(cx, settings.palette, settings.light);
    let size = looks.size.unwrap_or(size(px(1024.), px(754.)));
    let initialised = start.elapsed();
    let options = WindowOptions {
        show: false,
        focus: false,
        ..frame::window_options(
            "Houki",
            gpui::Bounds::new(point(px(0.), px(0.)), size),
            frame::minimum_size(),
        )
    };
    let report = status.clone();
    let opened = cx.open_window(options, move |window, cx| {
        let created = start.elapsed();
        window.resize(size);
        let store = cx.new(|_| Store::demo(settings, None));
        let shell = cx.new(|cx| Shell::new(store.clone(), window, cx));
        let built = start.elapsed();
        let measured = shell.clone();
        window
            .spawn(cx, async move |cx| {
                // The first draw runs after the resize above has been delivered.
                cx.background_executor()
                    .timer(Duration::from_millis(1))
                    .await;
                let first = cx.update(|window, cx| {
                    let began = start.elapsed();
                    window.draw(cx).clear(cx);
                    (began, start.elapsed())
                });
                if let Ok((began, drawn)) = first {
                    println!("platform and application start: {:.1} ms", millis(entered));
                    println!(
                        "toolkit and theme init: {:.1} ms",
                        millis(initialised - entered)
                    );
                    println!(
                        "window and renderer creation: {:.1} ms",
                        millis(created - initialised)
                    );
                    println!("view construction: {:.1} ms", millis(built - created));
                    println!("first draw: {:.1} ms", millis(drawn - began));
                    println!("start to first frame: {:.1} ms", millis(drawn));
                }
                if let Err(error) = measure(store, measured, &report, cx).await {
                    report.fail(format!("benchmark stopped: {error:#}"));
                }
                let _ = cx.update(|_, cx| cx.quit());
            })
            .detach();
        cx.new(|cx| gpui_component::Root::new(shell, window, cx))
    });
    cx.spawn(async move |cx| {
        if let Err(error) = opened.await {
            status.fail(format!("could not open the hidden window: {error:#}"));
            cx.update(|cx| cx.quit());
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_come_from_sorted_samples() {
        let samples: Vec<f64> = (1..=100).map(f64::from).collect();
        assert_eq!(percentile(&samples, 0.5), 51.);
        assert_eq!(percentile(&samples, 0.95), 95.);
        assert_eq!(percentile(&[], 0.5), 0.);
    }

    #[test]
    fn opt11_idle_cpu_guard_rejects_excess_cpu() {
        assert!(check_idle_cpu(0.0).is_ok());
        assert!(check_idle_cpu(5.0).is_ok());
        assert!(check_idle_cpu(5.1).is_err());
        assert!(check_idle_cpu(15.6).is_err());
    }
}
