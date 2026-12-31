//! Which things may be shared, when a share must stop, and how fast it runs. Pure.

use super::{Monitor, Platform, Window};
use crate::fail;
use aaacord_types::media::{CaptureKind, CaptureOptions, CaptureSource, MAX_PIXELS, MediaError};
use std::collections::HashMap;
use std::time::{Duration, Instant};

pub(crate) const WINDOW_GONE: &str = "The selected window is no longer available.";
pub(crate) const WINDOW_CLOSED: &str = "The shared window closed.";
pub(crate) const DISPLAY_CHANGED: &str = "Display changed. Choose the screen again.";
pub(crate) const HIDDEN_WINDOW: &str = "This window hides itself from screen capture.";
pub(crate) const BAD_SIZE: &str = "Unsupported screen size.";
pub(crate) const CHOICE_GONE: &str = "Choose what to share again.";

const SHELL_CLASSES: [&str; 4] = [
    "Progman",
    "Shell_TrayWnd",
    "Shell_SecondaryTrayWnd",
    "WorkerW",
];
/// Longest side of a capture surface (`ScreenSource.Validate`).
const MAX_SURFACE_SIDE: u32 = 16_384;
const MAX_THUMBNAIL: u32 = 4096;

/// `CaptureSources.Enumerate`: displays first (primary, then left to right), then shareable
/// windows in Z order. This process's own windows are never offered.
pub(crate) fn sources(
    mut monitors: Vec<Monitor>,
    windows: Vec<Window>,
    own_process: u32,
    mut app_name: impl FnMut(u32) -> String,
) -> Vec<CaptureSource> {
    monitors.sort_by(|a, b| {
        (!a.primary, a.left, a.top, &a.device).cmp(&(!b.primary, b.left, b.top, &b.device))
    });
    let mut found: Vec<CaptureSource> = monitors
        .iter()
        .filter(|m| m.width > 0 && m.height > 0)
        .enumerate()
        .map(|(index, monitor)| CaptureSource {
            kind: CaptureKind::Monitor,
            handle: monitor.handle,
            process: 0,
            title: format!("Display {}", index + 1).into(),
            detail: monitor_detail(monitor).into(),
        })
        .collect();
    let mut names = HashMap::new();
    for window in windows {
        let title = window.title.trim();
        let shareable = window.handle != 0
            && window.process != own_process
            && window.visible
            && !window.cloaked
            && !window.tool
            && !SHELL_CLASSES.contains(&window.class.as_str())
            && !title.is_empty()
            && window.width > 0
            && window.height > 0;
        if !shareable {
            continue;
        }
        let detail = names
            .entry(window.process)
            .or_insert_with(|| {
                let name = app_name(window.process);
                if name.trim().is_empty() {
                    "Window".into()
                } else {
                    name.trim().to_owned()
                }
            })
            .as_str();
        found.push(CaptureSource {
            kind: CaptureKind::Window,
            handle: window.handle,
            process: window.process,
            title: title.into(),
            detail: detail.into(),
        });
    }
    found
}

fn monitor_detail(monitor: &Monitor) -> String {
    let primary = if monitor.primary { " · Primary" } else { "" };
    format!("{} × {}{primary}", monitor.width, monitor.height)
}

/// Whether the source is still exactly what was chosen. Run before a capture starts and
/// before every picture leaves, so nothing else is ever shared in its place.
pub(crate) fn verify<P: Platform + ?Sized>(
    platform: &P,
    source: &CaptureSource,
    started: bool,
) -> Result<(), MediaError> {
    if source.handle == 0 {
        return Err(fail("The capture source has no window or display handle."));
    }
    if source.is_chooser() {
        return if platform.chosen(source) {
            Ok(())
        } else {
            Err(fail(CHOICE_GONE))
        };
    }
    match source.kind {
        CaptureKind::Window => {
            let gone = if started { WINDOW_CLOSED } else { WINDOW_GONE };
            let state = platform.window(source.handle).ok_or_else(|| fail(gone))?;
            // A handle can be reused by another program after the list was made.
            if state.process != source.process || state.process == platform.own_process() {
                return Err(fail(gone));
            }
            if state.hidden_from_capture {
                return Err(fail(HIDDEN_WINDOW));
            }
        }
        CaptureKind::Monitor => {
            let same = platform
                .monitor(source.handle)
                .is_some_and(|m| *monitor_detail(&m) == *source.detail);
            if !same {
                return Err(fail(DISPLAY_CHANGED));
            }
        }
    }
    Ok(())
}

/// The reason to give when the system says the captured item is gone.
pub(crate) fn closed(kind: CaptureKind) -> MediaError {
    fail(match kind {
        CaptureKind::Window => WINDOW_CLOSED,
        CaptureKind::Monitor => DISPLAY_CHANGED,
    })
}

pub(crate) fn clamp_options(options: CaptureOptions) -> CaptureOptions {
    CaptureOptions {
        // 2160p is the most an H.264 stream can carry.
        max_height: options.max_height.clamp(34, 2160),
        fps: options.fps.clamp(1, 60),
        cursor: options.cursor,
    }
}

pub(crate) fn surface_ok(width: u32, height: u32) -> bool {
    (1..=MAX_SURFACE_SIDE).contains(&width)
        && (1..=MAX_SURFACE_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) <= MAX_PIXELS
}

#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Resize {
    Keep,
    /// Discard the old-size surface, including what lies outside the new content.
    Recreate,
    Unsupported,
}

/// What to do with a frame whose content no longer matches the frame pool.
#[cfg(any(windows, test))]
pub(crate) fn resize(pool: (u32, u32), content: (i32, i32)) -> Resize {
    let (Ok(width), Ok(height)) = (u32::try_from(content.0), u32::try_from(content.1)) else {
        return Resize::Unsupported;
    };
    if (width, height) == pool {
        Resize::Keep
    } else if surface_ok(width, height) {
        Resize::Recreate
    } else {
        Resize::Unsupported
    }
}

/// Turns the capture border off where this Windows can (`present`). Consent comes first;
/// without it the border stays, and a failure never stops the share.
#[cfg(any(windows, test))]
pub(crate) fn hide_border<E>(
    present: bool,
    consent: impl FnOnce(),
    off: impl FnOnce() -> Result<(), E>,
) {
    if present {
        consent();
        let _ = off();
    }
}

/// Fits a still within `max`, keeping its shape and never enlarging it.
pub(crate) fn contain(width: u32, height: u32, max: (u32, u32)) -> Option<(u32, u32)> {
    if !surface_ok(width, height) || max.0 == 0 || max.1 == 0 {
        return None;
    }
    let (w, h) = (f64::from(width), f64::from(height));
    let scale = (f64::from(max.0.min(MAX_THUMBNAIL)) / w)
        .min(f64::from(max.1.min(MAX_THUMBNAIL)) / h)
        .min(1.0);
    Some((
        (w * scale).round_ties_even().max(1.0) as u32,
        (h * scale).round_ties_even().max(1.0) as u32,
    ))
}

/// Holds delivery to the requested rate on a fixed schedule, so timing jitter does not
/// accumulate into a lower one.
pub(crate) struct Pacer {
    interval: Duration,
    next: Option<Instant>,
}

impl Pacer {
    pub fn new(fps: u32) -> Self {
        Self {
            interval: Duration::from_secs(1) / fps.max(1),
            next: None,
        }
    }

    /// How long until another picture may be delivered.
    pub fn delay(&self, now: Instant) -> Option<Duration> {
        self.next
            .and_then(|next| next.checked_duration_since(now))
            .filter(|d| !d.is_zero())
    }

    pub fn taken(&mut self, now: Instant) {
        self.next = Some(match self.next {
            // Still on schedule: keep its phase.
            Some(next) if now < next + self.interval => next + self.interval,
            // First picture, or the source went quiet: start again from here.
            _ => now + self.interval,
        });
    }
}

/// Collects interleaved stereo into fixed 20 ms blocks. Holds less than one block.
#[derive(Default)]
pub(crate) struct Framer {
    held: Vec<i16>,
}

/// 960 stereo frames, the size Opus takes.
pub(crate) const BLOCK: usize = 1920;

impl Framer {
    pub fn push(&mut self, mut samples: &[i16], mut output: impl FnMut(&[i16])) {
        while !samples.is_empty() {
            if self.held.is_empty() && samples.len() >= BLOCK {
                output(&samples[..BLOCK]);
                samples = &samples[BLOCK..];
                continue;
            }
            let take = samples.len().min(BLOCK - self.held.len());
            self.held.extend_from_slice(&samples[..take]);
            samples = &samples[take..];
            if self.held.len() == BLOCK {
                output(&self.held);
                self.held.clear();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(handle: isize, device: &str, left: i32, primary: bool) -> Monitor {
        Monitor {
            handle,
            device: device.into(),
            left,
            top: 0,
            width: 1920,
            height: 1080,
            primary,
        }
    }

    fn window(handle: isize, title: &str) -> Window {
        Window {
            handle,
            process: 100 + handle as u32,
            title: title.into(),
            class: "Plain".into(),
            visible: true,
            cloaked: false,
            tool: false,
            width: 800,
            height: 600,
        }
    }

    #[test]
    fn displays_come_first_primary_then_left_to_right() {
        let found = sources(
            vec![
                monitor(1, "B", 1920, false),
                monitor(2, "A", -1920, false),
                monitor(3, "C", 0, true),
            ],
            vec![],
            1,
            |_| String::new(),
        );
        assert_eq!(
            found.iter().map(|s| s.handle).collect::<Vec<_>>(),
            [3, 2, 1]
        );
        assert_eq!(&*found[0].title, "Display 1");
        assert_eq!(&*found[0].detail, "1920 × 1080 · Primary");
        assert_eq!(&*found[2].detail, "1920 × 1080");
        assert!(found.iter().all(|s| s.process == 0));
    }

    #[test]
    fn only_shareable_windows_are_listed() {
        let mut hidden = window(2, "Hidden");
        hidden.visible = false;
        let mut cloaked = window(3, "Cloaked");
        cloaked.cloaked = true;
        let mut tool = window(4, "Tool");
        tool.tool = true;
        let mut own = window(5, "Ours");
        own.process = 7;
        let mut empty = window(6, "Empty");
        empty.width = 0;
        let mut list = vec![
            window(1, "  Kept  "),
            hidden,
            cloaked,
            tool,
            own,
            empty,
            window(8, "   "),
            window(0, "No handle"),
        ];
        for (i, class) in SHELL_CLASSES.iter().enumerate() {
            let mut shell = window(20 + i as isize, "Shell");
            shell.class = (*class).into();
            list.push(shell);
        }
        let mut same_app = window(9, "Second");
        same_app.process = 101;
        list.push(same_app);
        let mut asked = Vec::new();
        let found = sources(vec![], list, 7, |process| {
            asked.push(process);
            " Editor ".into()
        });
        assert_eq!(
            found.iter().map(|s| &*s.title).collect::<Vec<_>>(),
            ["Kept", "Second"]
        );
        assert_eq!(&*found[0].detail, "Editor");
        assert_eq!(
            asked,
            [101],
            "one lookup per program, only for listed windows"
        );
        assert_eq!(
            &*sources(vec![], vec![window(1, "A")], 7, |_| " ".into())[0].detail,
            "Window"
        );
    }

    #[test]
    fn options_surfaces_and_resizes_are_bounded() {
        let options = clamp_options(CaptureOptions {
            max_height: 0,
            fps: 0,
            cursor: true,
        });
        assert_eq!(
            (options.max_height, options.fps, options.cursor),
            (34, 1, true)
        );
        let options = clamp_options(CaptureOptions {
            max_height: u32::MAX,
            fps: 500,
            cursor: false,
        });
        assert_eq!((options.max_height, options.fps), (2160, 60));
        assert!(surface_ok(16_384, 2000));
        assert!(!surface_ok(16_385, 100));
        assert!(!surface_ok(8000, 8000));
        assert!(!surface_ok(0, 1));
        assert_eq!(resize((800, 600), (800, 600)), Resize::Keep);
        assert_eq!(resize((800, 600), (801, 600)), Resize::Recreate);
        for bad in [(0, 600), (-1, 600), (20_000, 600)] {
            assert_eq!(resize((800, 600), bad), Resize::Unsupported, "{bad:?}");
        }
    }

    #[test]
    fn the_border_is_only_touched_where_it_can_be_and_after_consent() {
        let run = |present, result: Result<(), ()>| {
            let calls = std::cell::RefCell::new(Vec::new());
            hide_border(
                present,
                || calls.borrow_mut().push("consent"),
                || {
                    calls.borrow_mut().push("off");
                    result
                },
            );
            calls.into_inner()
        };
        assert!(run(false, Ok(())).is_empty());
        assert_eq!(run(true, Ok(())), ["consent", "off"]);
        // A refused setter is swallowed.
        assert_eq!(run(true, Err(())), ["consent", "off"]);
    }

    #[test]
    fn stills_are_contained_and_never_enlarged() {
        assert_eq!(contain(1920, 1080, (320, 180)), Some((320, 180)));
        assert_eq!(contain(1000, 2000, (320, 180)), Some((90, 180)));
        assert_eq!(contain(100, 80, (320, 180)), Some((100, 80)));
        assert_eq!(contain(9000, 100, (100_000, 100_000)), Some((4096, 46)));
        assert_eq!(contain(100, 80, (0, 180)), None);
        assert_eq!(contain(20_000, 80, (320, 180)), None);
    }

    #[test]
    fn the_pacer_holds_a_rate_without_drifting() {
        let start = Instant::now();
        let at = |ms: u64| start + Duration::from_millis(ms);
        let mut pacer = Pacer::new(10);
        assert_eq!(pacer.delay(at(0)), None);
        pacer.taken(at(0));
        assert_eq!(pacer.delay(at(40)), Some(Duration::from_millis(60)));
        assert_eq!(pacer.delay(at(100)), None);
        // A late delivery does not push the schedule back.
        pacer.taken(at(130));
        assert_eq!(pacer.delay(at(130)), Some(Duration::from_millis(70)));
        // After a quiet spell there is no burst to catch up.
        pacer.taken(at(1000));
        assert_eq!(pacer.delay(at(1000)), Some(Duration::from_millis(100)));
        // Every 60 Hz source frame offered to a 30 fps limit: half get through.
        let mut pacer = Pacer::new(30);
        let taken = (0..600u64)
            .filter(|n| {
                let now = start + Duration::from_micros(n * 16_667);
                let free = pacer.delay(now).is_none();
                if free {
                    pacer.taken(now);
                }
                free
            })
            .count();
        assert!((299..=301).contains(&taken), "{taken}");
    }

    #[test]
    fn sound_arrives_in_twenty_millisecond_blocks_in_order() {
        let samples: Vec<i16> = (0..BLOCK as i16 * 2 + 7).collect();
        for split in [1, 3, 960, 1919, 1920, 1921, 5000] {
            let mut framer = Framer::default();
            let mut got = Vec::new();
            let mut blocks = 0;
            for chunk in samples.chunks(split) {
                framer.push(chunk, |block| {
                    assert_eq!(block.len(), BLOCK);
                    blocks += 1;
                    got.extend_from_slice(block);
                });
                assert!(framer.held.len() < BLOCK);
            }
            assert_eq!(blocks, 2, "split {split}");
            assert_eq!(got, samples[..BLOCK * 2]);
        }
    }
}
