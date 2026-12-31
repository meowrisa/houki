//! Away-after idle detection hook with a zero-timer idle guarantee.

use aaacord_state::Settings;
use aaacord_types::UserStatus;
use gpui::{Context, Task};
use std::{cell::Cell, rc::Rc, sync::Arc, time::Duration};

/// Poll interval for checking system idle duration when auto-away is active.
pub const AWAY_POLL_INTERVAL: Duration = Duration::from_secs(15);

/// Source of OS user-input idle duration.
pub trait IdleProbe: Send + Sync {
    fn idle_duration(&self) -> Option<Duration>;
}

/// The probe for the platform this was built for.
pub fn system_probe() -> Arc<dyn IdleProbe> {
    #[cfg(target_os = "linux")]
    return Arc::new(crate::platform::linux::idle::SystemIdle::default());
    #[cfg(not(target_os = "linux"))]
    Arc::new(Win32IdleProbe)
}

/// Whether this desktop was found unable to say when the user is idle.
pub fn unsupported() -> bool {
    #[cfg(target_os = "linux")]
    return crate::platform::linux::idle::unsupported();
    #[cfg(not(target_os = "linux"))]
    false
}

/// Real Win32 idle probe backed by `GetLastInputInfo` and `GetTickCount`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Win32IdleProbe;

impl IdleProbe for Win32IdleProbe {
    fn idle_duration(&self) -> Option<Duration> {
        #[cfg(windows)]
        {
            use windows::Win32::{
                System::SystemInformation::GetTickCount,
                UI::Input::KeyboardAndMouse::{GetLastInputInfo, LASTINPUTINFO},
            };
            let mut last = LASTINPUTINFO {
                cbSize: std::mem::size_of::<LASTINPUTINFO>() as u32,
                dwTime: 0,
            };
            // SAFETY: `last.cbSize` is initialized to the struct size and `last` is valid writable memory.
            let ok = unsafe { GetLastInputInfo(&mut last) }.as_bool();
            if !ok {
                return None;
            }
            // SAFETY: `GetTickCount` has no preconditions.
            let now = unsafe { GetTickCount() };
            // Wrapping subtraction handles the 49.7-day 32-bit tick counter rollover.
            let elapsed_ms = now.wrapping_sub(last.dwTime);
            Some(Duration::from_millis(u64::from(elapsed_ms)))
        }
        #[cfg(not(windows))]
        {
            None
        }
    }
}

/// Gate: the background idle poll timer runs ONLY when connected live in an interactive
/// window, configured presence is `Online`, and `away_after_min > 0`.
pub fn should_run_idle_timer(
    live: bool,
    interactive: bool,
    presence: UserStatus,
    away_after_min: i32,
) -> bool {
    live && interactive && presence == UserStatus::Online && away_after_min > 0
}

/// Computes the effective presence status without mutating the user's configured `presence`.
pub fn effective_status(
    presence: UserStatus,
    away_after_min: i32,
    idle: Option<Duration>,
) -> UserStatus {
    if presence == UserStatus::Online && away_after_min > 0 {
        let threshold = Duration::from_secs((away_after_min as u64).saturating_mul(60));
        if idle.is_some_and(|d| d >= threshold) {
            return UserStatus::Idle;
        }
    }
    presence
}

/// Manages the optional away-after idle polling timer.
///
/// Never mutates `settings.presence`; emits transitions only when [`effective_status`] changes
/// so callers can forward them to `Store::live_set_effective_presence`.
pub struct IdleWatcher {
    probe: Arc<dyn IdleProbe>,
    interval: Duration,
    timer: Option<Task<()>>,
    last_emitted: Rc<Cell<Option<UserStatus>>>,
    generation: Rc<Cell<u64>>,
}

impl IdleWatcher {
    pub fn new(probe: Arc<dyn IdleProbe>) -> Self {
        Self::with_interval(probe, AWAY_POLL_INTERVAL)
    }

    pub fn with_interval(probe: Arc<dyn IdleProbe>, interval: Duration) -> Self {
        Self {
            probe,
            interval,
            timer: None,
            last_emitted: Rc::new(Cell::new(None)),
            generation: Rc::new(Cell::new(0)),
        }
    }

    /// Evaluates the current effective status immediately and arms or drops the repeating timer.
    pub fn reconfigure<V: 'static>(
        &mut self,
        live: bool,
        interactive: bool,
        settings: &Settings,
        cx: &mut Context<V>,
        on_transition: impl Fn(&mut V, UserStatus, &mut Context<V>) + 'static,
    ) {
        self.stop();
        if !live || !interactive {
            return;
        }

        let arm = should_run_idle_timer(live, interactive, settings.presence, settings.away_after);
        let idle = if arm {
            self.probe.idle_duration()
        } else {
            None
        };
        let desired = effective_status(settings.presence, settings.away_after, idle);
        let cb = Rc::new(on_transition);

        if self.last_emitted.get() != Some(desired) {
            self.last_emitted.set(Some(desired));
            let cb_now = cb.clone();
            let weak = cx.weak_entity();
            cx.defer(move |cx| {
                let _ = weak.update(cx, |view, cx| cb_now(view, desired, cx));
            });
        }

        if !arm {
            return;
        }

        let probe = self.probe.clone();
        let interval = self.interval;
        let presence = settings.presence;
        let away_after = settings.away_after;
        let last_emitted = self.last_emitted.clone();
        let gen_cell = self.generation.clone();
        let my_gen = gen_cell.get();

        self.timer = Some(cx.spawn(async move |this, cx| {
            loop {
                cx.background_executor().timer(interval).await;
                if gen_cell.get() != my_gen {
                    break;
                }
                let idle = probe.idle_duration();
                let next = effective_status(presence, away_after, idle);
                if last_emitted.get() != Some(next) {
                    last_emitted.set(Some(next));
                    let cb_tick = cb.clone();
                    if this.update(cx, |view, cx| cb_tick(view, next, cx)).is_err() {
                        break;
                    }
                } else if this.upgrade().is_none() {
                    break;
                }
            }
        }));
    }

    /// Stops and drops the active timer without clearing [`Self::last_emitted`].
    pub fn stop(&mut self) {
        self.generation.set(self.generation.get().wrapping_add(1));
        self.timer = None;
    }

    /// Whether a background idle polling timer is currently armed.
    pub fn has_active_timer(&self) -> bool {
        self.timer.is_some()
    }

    /// The most recently emitted effective status, if any.
    pub fn last_emitted(&self) -> Option<UserStatus> {
        self.last_emitted.get()
    }

    /// Drops the active timer and clears the last emitted status.
    pub fn reset(&mut self) {
        self.stop();
        self.last_emitted.set(None);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{AppContext as _, IntoElement, Render, TestAppContext, Window, div};
    use std::sync::atomic::{AtomicU64, Ordering};

    struct FakeProbe {
        idle_secs: Arc<AtomicU64>,
    }

    impl FakeProbe {
        fn new(initial_secs: u64) -> (Self, Arc<AtomicU64>) {
            let idle_secs = Arc::new(AtomicU64::new(initial_secs));
            (
                Self {
                    idle_secs: idle_secs.clone(),
                },
                idle_secs,
            )
        }
    }

    impl IdleProbe for FakeProbe {
        fn idle_duration(&self) -> Option<Duration> {
            Some(Duration::from_secs(self.idle_secs.load(Ordering::Relaxed)))
        }
    }

    struct Host {
        watcher: IdleWatcher,
        emitted: Vec<UserStatus>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div()
        }
    }

    #[test]
    fn predicate_and_effective_status_matrix() {
        assert!(!should_run_idle_timer(false, true, UserStatus::Online, 15));
        assert!(!should_run_idle_timer(true, false, UserStatus::Online, 15));
        assert!(!should_run_idle_timer(true, true, UserStatus::Online, 0));
        assert!(!should_run_idle_timer(true, true, UserStatus::Online, -5));
        assert!(!should_run_idle_timer(true, true, UserStatus::Idle, 15));
        assert!(!should_run_idle_timer(
            true,
            true,
            UserStatus::DoNotDisturb,
            15
        ));
        assert!(!should_run_idle_timer(
            true,
            true,
            UserStatus::Invisible,
            15
        ));
        assert!(should_run_idle_timer(true, true, UserStatus::Online, 15));

        assert_eq!(
            effective_status(UserStatus::Online, 15, Some(Duration::from_secs(899))),
            UserStatus::Online
        );
        assert_eq!(
            effective_status(UserStatus::Online, 15, Some(Duration::from_secs(900))),
            UserStatus::Idle
        );
        assert_eq!(
            effective_status(UserStatus::Online, 0, Some(Duration::from_secs(3600))),
            UserStatus::Online
        );
        assert_eq!(
            effective_status(UserStatus::Online, 15, None),
            UserStatus::Online
        );
        assert_eq!(
            effective_status(
                UserStatus::DoNotDisturb,
                15,
                Some(Duration::from_secs(3600))
            ),
            UserStatus::DoNotDisturb
        );
    }

    #[gpui::test]
    fn opt11_idle_watcher_lifecycle(cx: &mut TestAppContext) {
        let (probe, idle_secs) = FakeProbe::new(0);
        let interval = Duration::from_secs(15);
        let view = cx.new(|_| Host {
            watcher: IdleWatcher::with_interval(Arc::new(probe), interval),
            emitted: Vec::new(),
        });

        // 1. Demo / offline: 0 timers, no emission.
        let mut settings = Settings {
            presence: UserStatus::Online,
            away_after: 15,
            ..Default::default()
        };
        view.update(cx, |host, cx| {
            host.watcher
                .reconfigure(false, true, &settings, cx, |h, status, _| {
                    h.emitted.push(status);
                });
            assert!(!host.watcher.has_active_timer());
        });
        cx.run_until_parked();
        view.read_with(cx, |host, _| {
            assert!(host.emitted.is_empty());
        });

        // 2. Non-interactive offscreen harness: 0 timers, no emission.
        view.update(cx, |host, cx| {
            host.watcher
                .reconfigure(true, false, &settings, cx, |h, status, _| {
                    h.emitted.push(status);
                });
            assert!(!host.watcher.has_active_timer());
        });
        cx.run_until_parked();
        view.read_with(cx, |host, _| {
            assert!(host.emitted.is_empty());
        });

        // 3. Live + interactive + Online + away_after == 0: 0 timers.
        settings.away_after = 0;
        view.update(cx, |host, cx| {
            host.watcher
                .reconfigure(true, true, &settings, cx, |h, status, _| {
                    h.emitted.push(status);
                });
            assert!(!host.watcher.has_active_timer());
            assert_eq!(host.watcher.last_emitted(), Some(UserStatus::Online));
        });
        cx.run_until_parked();
        view.read_with(cx, |host, _| {
            assert_eq!(host.emitted, vec![UserStatus::Online]);
        });

        // 4. Live + interactive + Online + away_after == 15: timer armed.
        settings.away_after = 15;
        view.update(cx, |host, cx| {
            host.watcher
                .reconfigure(true, true, &settings, cx, |h, status, _| {
                    h.emitted.push(status);
                });
            assert!(host.watcher.has_active_timer());
        });
        cx.run_until_parked();

        // Still below threshold -> no new emission.
        idle_secs.store(14 * 60, Ordering::Relaxed);
        cx.background_executor.advance_clock(interval);
        cx.run_until_parked();
        view.read_with(cx, |host, _| {
            assert_eq!(host.emitted, vec![UserStatus::Online]);
        });

        // Crosses threshold -> emits Idle without mutating settings.presence.
        idle_secs.store(15 * 60, Ordering::Relaxed);
        cx.background_executor.advance_clock(interval);
        cx.run_until_parked();
        view.read_with(cx, |host, _| {
            assert_eq!(host.emitted, vec![UserStatus::Online, UserStatus::Idle]);
            assert_eq!(host.watcher.last_emitted(), Some(UserStatus::Idle));
        });
        assert_eq!(settings.presence, UserStatus::Online);

        // Returns below threshold -> emits Online again.
        idle_secs.store(3, Ordering::Relaxed);
        cx.background_executor.advance_clock(interval);
        cx.run_until_parked();
        view.read_with(cx, |host, _| {
            assert_eq!(
                host.emitted,
                vec![UserStatus::Online, UserStatus::Idle, UserStatus::Online]
            );
        });

        // 5. Switch to DoNotDisturb + away_after == 0: timer immediately dropped.
        settings.away_after = 0;
        settings.presence = UserStatus::DoNotDisturb;
        view.update(cx, |host, cx| {
            host.watcher
                .reconfigure(true, true, &settings, cx, |h, status, _| {
                    h.emitted.push(status);
                });
            assert!(!host.watcher.has_active_timer());
            assert_eq!(host.watcher.last_emitted(), Some(UserStatus::DoNotDisturb));
        });
        cx.run_until_parked();
        view.read_with(cx, |host, _| {
            assert_eq!(
                host.emitted,
                vec![
                    UserStatus::Online,
                    UserStatus::Idle,
                    UserStatus::Online,
                    UserStatus::DoNotDisturb,
                ]
            );
        });

        // 6. Reset clears last_emitted and drops any timer.
        view.update(cx, |host, _| {
            host.watcher.reset();
            assert!(!host.watcher.has_active_timer());
            assert_eq!(host.watcher.last_emitted(), None);
        });
    }
}
