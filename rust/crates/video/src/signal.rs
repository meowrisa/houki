//! An auto-reset event with precise, interruptible waits. A timer is armed only for a wait
//! with a deadline, so an idle thread costs nothing.

use std::time::Duration;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateEventW, CreateWaitableTimerExW, INFINITE,
    SetEvent, SetWaitableTimer, TIMER_ALL_ACCESS, WaitForMultipleObjects, WaitForSingleObject,
};

pub(crate) struct Signal {
    event: HANDLE,
    timer: Option<HANDLE>,
}

// SAFETY: kernel handles may be used from any thread.
unsafe impl Send for Signal {}
// SAFETY: SetEvent and the waits are thread safe. Only the owning worker waits.
unsafe impl Sync for Signal {}

impl Signal {
    pub fn new() -> Option<Self> {
        // SAFETY: unnamed, auto-reset event with default security; closed in Drop.
        let event = unsafe { CreateEventW(None, false, false, None) }.ok()?;
        // SAFETY: unnamed timer. High resolution needs Windows 10 1803; else whole ticks.
        let timer = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        Some(Self { event, timer })
    }

    /// For APIs that signal an event themselves.
    pub fn handle(&self) -> HANDLE {
        self.event
    }

    pub fn set(&self) {
        // SAFETY: the handle lives as long as self.
        let _ = unsafe { SetEvent(self.event) };
    }

    /// Waits until set, or until `limit` passes. `None` waits for a set alone.
    pub fn wait(&self, limit: Option<Duration>) -> bool {
        let Some(limit) = limit else {
            // SAFETY: the handle lives as long as self.
            return unsafe { WaitForSingleObject(self.event, INFINITE) } == WAIT_OBJECT_0;
        };
        if let Some(timer) = self.timer {
            // Negative means relative, in 100 ns units.
            let due = -i64::try_from(limit.as_nanos() / 100)
                .unwrap_or(i64::MAX)
                .max(1);
            // SAFETY: `due` outlives the call; no completion routine.
            if unsafe { SetWaitableTimer(timer, &due, 0, None, None, false) }.is_ok() {
                // SAFETY: both handles live as long as self.
                let result =
                    unsafe { WaitForMultipleObjects(&[self.event, timer], false, INFINITE) };
                return result == WAIT_OBJECT_0;
            }
        }
        let millis = u32::try_from(limit.as_millis()).unwrap_or(INFINITE - 1);
        // SAFETY: the handle lives as long as self.
        unsafe { WaitForSingleObject(self.event, millis) == WAIT_OBJECT_0 }
    }
}

impl Drop for Signal {
    fn drop(&mut self) {
        // SAFETY: owned handles, closed once.
        unsafe {
            let _ = CloseHandle(self.event);
            if let Some(timer) = self.timer {
                let _ = CloseHandle(timer);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Instant;

    #[test]
    fn a_set_before_the_wait_is_not_lost_and_resets() {
        let signal = Signal::new().unwrap();
        signal.set();
        assert!(signal.wait(Some(Duration::ZERO)));
        assert!(!signal.wait(Some(Duration::from_millis(1))));
    }

    #[test]
    fn a_timed_wait_lasts_at_least_its_limit() {
        let signal = Signal::new().unwrap();
        let start = Instant::now();
        assert!(!signal.wait(Some(Duration::from_millis(20))));
        assert!(start.elapsed() >= Duration::from_millis(19));
    }
}
