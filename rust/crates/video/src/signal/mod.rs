//! An auto-reset event with precise, interruptible waits.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
pub(crate) use linux::Signal;
#[cfg(windows)]
mod windows;
#[cfg(windows)]
pub(crate) use windows::Signal;

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, Instant};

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
