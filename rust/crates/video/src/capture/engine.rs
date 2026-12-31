//! `ScreenCapture` over a [`Platform`]: one thread per capture, rate limiting, scaling,
//! verification and teardown. Nothing here calls the system's capture APIs.

use super::rules::{self, Framer, Pacer};
use super::{FrameView, Platform};
use crate::com::Apartment;
use crate::signal::Signal;
use crate::{fail, pixels};
use aaacord_types::media::{
    Capture, CaptureEnded, CaptureOptions, CaptureSource, MediaError, Picture, PictureSink,
    ScreenCapture, SoundSink,
};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, mpsc};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

/// How often a quiet capture checks that its source still exists.
const CHECK: Duration = Duration::from_millis(500);
const START_LIMIT: Duration = Duration::from_secs(10);
const STOP_LIMIT: Duration = Duration::from_secs(1);
const STOPPED: &str = "Screen capture stopped.";

pub(crate) struct Engine<P> {
    pub(crate) platform: Arc<P>,
}

/// Whether the capture still waits on the user, and who wants to know when it stops.
#[derive(Default)]
struct Ready {
    waiting: bool,
    then: Option<Box<dyn FnOnce() + Send>>,
}

fn lock(ready: &Mutex<Ready>) -> MutexGuard<'_, Ready> {
    ready.lock().unwrap_or_else(PoisonError::into_inner)
}

struct Control {
    stop: Arc<AtomicBool>,
    wake: Arc<Signal>,
}

struct Running {
    control: Control,
    done: mpsc::Receiver<()>,
    thread: Option<JoinHandle<()>>,
    ready: Arc<Mutex<Ready>>,
}

impl Capture for Running {
    fn when_ready(&mut self, then: Box<dyn FnOnce() + Send>) -> bool {
        let mut ready = lock(&self.ready);
        if ready.waiting {
            ready.then = Some(then);
        }
        ready.waiting
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.control.stop.store(true, Ordering::Release);
        self.control.wake.set();
        let Some(thread) = self.thread.take() else {
            return;
        };
        // Dropped from inside a callback: the thread ends when the callback returns.
        if thread.thread().id() == std::thread::current().id() {
            return;
        }
        // A sink that is stuck must not take the caller with it. The thread still ends
        // as soon as the sink returns.
        if !matches!(
            self.done.recv_timeout(STOP_LIMIT),
            Err(mpsc::RecvTimeoutError::Timeout)
        ) {
            let _ = thread.join();
        }
    }
}

/// Starts a worker that first opens its stream, reporting that to the caller, then runs
/// it until stopped. `ended` is called only when it stops by itself.
fn spawn<S>(
    open: impl FnOnce(Arc<Signal>) -> Result<S, MediaError> + Send + 'static,
    run: impl FnOnce(&mut S, &Signal, &AtomicBool) -> Result<(), MediaError> + Send + 'static,
    ended: CaptureEnded,
    ready_state: Arc<Mutex<Ready>>,
) -> Result<Box<dyn Capture>, MediaError> {
    let wake = Arc::new(Signal::new().ok_or_else(|| fail(STOPPED))?);
    let stop = Arc::new(AtomicBool::new(false));
    let (ready_send, ready) = mpsc::sync_channel(1);
    let (done_send, done) = mpsc::sync_channel(1);
    let (thread_wake, thread_stop) = (wake.clone(), stop.clone());
    let thread = std::thread::Builder::new()
        .name("aaacord capture".into())
        .spawn(move || {
            // Declared first, so the stream and its interfaces are released before it.
            let apartment = Apartment::com();
            let outcome = {
                let opened = apartment
                    .as_ref()
                    .map_err(Clone::clone)
                    .and_then(|_| open(thread_wake.clone()));
                match opened {
                    Ok(mut stream) => {
                        if ready_send.send(Ok(())).is_err() {
                            return;
                        }
                        catch_unwind(AssertUnwindSafe(|| {
                            run(&mut stream, &thread_wake, &thread_stop)
                        }))
                        .unwrap_or_else(|_| Err(fail(STOPPED)))
                    }
                    Err(error) => {
                        let _ = ready_send.send(Err(error));
                        Ok(())
                    }
                }
            };
            if let Err(error) = outcome
                && !thread_stop.load(Ordering::Acquire)
            {
                let _ = catch_unwind(AssertUnwindSafe(|| ended(error)));
            }
            let _ = done_send.send(());
        })
        .map_err(|_| fail(STOPPED))?;
    let running = Running {
        control: Control { stop, wake },
        done,
        thread: Some(thread),
        ready: ready_state,
    };
    match ready.recv_timeout(START_LIMIT) {
        Ok(Ok(())) => Ok(Box::new(running)),
        Ok(Err(error)) => Err(error),
        Err(_) => Err(fail("Screen capture did not start.")),
    }
}

fn scaled(view: FrameView<'_>, max_height: u32) -> Option<Picture> {
    if !rules::surface_ok(view.width, view.height) {
        return None;
    }
    // A surface the system already shrank is sized from the source it came from.
    let (width, height) = pixels::share_size(view.source.0, view.source.1, max_height)?;
    let mut fitted = false;
    let picture = pixels::picture_with(width, height, |out| {
        fitted = pixels::scale_bgra(
            view.data,
            view.stride,
            (view.width, view.height),
            (width, height),
            out,
        );
    });
    picture.filter(|_| fitted)
}

impl<P: Platform> ScreenCapture for Engine<P> {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        let platform = &self.platform;
        Ok(rules::sources(
            platform.monitors()?,
            platform.windows()?,
            platform.own_process(),
            |process| platform.app_name(process),
        ))
    }

    fn thumbnail(&self, source: &CaptureSource, max: (u32, u32)) -> Option<Picture> {
        rules::verify(&*self.platform, source, false).ok()?;
        let still = self.platform.still(source)?;
        let (width, height) = rules::contain(still.width, still.height, max)?;
        let mut fitted = false;
        let picture = pixels::picture_with(width, height, |out| {
            fitted = pixels::scale_bgra(
                &still.data,
                still.width as usize * 4,
                (still.width, still.height),
                (width, height),
                out,
            );
        });
        // Checked again, so a window that changed meanwhile is not shown.
        rules::verify(&*self.platform, source, false).ok()?;
        picture.filter(|_| fitted)
    }

    fn start(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        mut sink: PictureSink,
        ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        let options = rules::clamp_options(options);
        rules::verify(&*self.platform, source, false)?;
        let (platform, source) = (self.platform.clone(), source.clone());
        let (opener, chosen) = (platform.clone(), source.clone());
        let ready = Arc::new(Mutex::new(Ready::default()));
        let (opened, running) = (ready.clone(), ready.clone());
        spawn(
            move |wake| {
                let stream = opener.video(&chosen, options, wake)?;
                lock(&opened).waiting = stream.pending();
                Ok(stream)
            },
            move |stream, wake, stop| {
                let mut pacer = Pacer::new(options.fps);
                let mut waiting = stream.pending();
                while !stop.load(Ordering::Acquire) {
                    if stream.closed() {
                        return Err(rules::closed(source.kind));
                    }
                    let now = Instant::now();
                    if let Some(delay) = pacer.delay(now) {
                        wake.wait(Some(delay));
                        continue;
                    }
                    let mut picture = None;
                    let mut failed = false;
                    let got = stream.newest(&mut |view| {
                        picture = scaled(view, options.max_height);
                        failed = picture.is_none();
                    });
                    // After taking the frame, so one drawn once the source changed
                    // never leaves.
                    rules::verify(&*platform, &source, true)?;
                    let got = got?;
                    if waiting && !stream.pending() {
                        waiting = false;
                        let then = {
                            let mut ready = lock(&running);
                            ready.waiting = false;
                            ready.then.take()
                        };
                        if let Some(then) = then {
                            then();
                        }
                    }
                    if failed {
                        return Err(fail(rules::BAD_SIZE));
                    }
                    if let Some(picture) = picture.filter(|_| got) {
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        pacer.taken(now);
                        sink(picture);
                        continue;
                    }
                    wake.wait(Some(stream.due_in().map_or(CHECK, |d| d.min(CHECK))));
                }
                Ok(())
            },
            ended,
            ready,
        )
    }

    fn sound(
        &self,
        mut sink: SoundSink,
        ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        let platform = self.platform.clone();
        spawn(
            move |wake| platform.sound(wake),
            move |stream, wake, stop| {
                let mut framer = Framer::default();
                while !stop.load(Ordering::Acquire) {
                    stream.read(&mut |samples| {
                        framer.push(samples, |block| {
                            if !stop.load(Ordering::Acquire) {
                                sink(block);
                            }
                        });
                    })?;
                    wake.wait(Some(stream.due_in().map_or(CHECK, |d| d.min(CHECK))));
                }
                Ok(())
            },
            ended,
            Arc::default(),
        )
    }
}
