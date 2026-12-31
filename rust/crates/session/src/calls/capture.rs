//! Screen capture for the preview and the share, and the source picker's list and
//! thumbnails. Every system call runs on a blocking thread, never on the engine's task.

use super::contract::CallUpdate;
use super::engine::{Report, State};
use super::streams::Event;
use super::updates::{Pictures, Screen};
use aaacord_types::media::{
    Capture, CaptureEnded, CaptureOptions, CaptureSource, MediaError, Picture, PictureSink,
    ScreenCapture,
};
use aaacord_voice::stream::PictureSlot;
use std::collections::VecDeque;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use tokio::sync::oneshot;

/// Thumbnails drawn at once.
const THUMBNAIL_WORKERS: usize = 2;
/// Thumbnails waiting their turn. The oldest is answered empty.
const THUMBNAIL_QUEUE: usize = 256;
/// The largest thumbnail or still drawn.
const THUMBNAIL_MAX: (u32, u32) = (1920, 1080);
const CAPTURE_FAILED: &str = "Couldn’t capture this source.";

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

#[derive(Default)]
struct Held {
    stopped: bool,
    capture: Option<Box<dyn Capture>>,
}

/// One capture, which may still be starting. Stopping it is final: a start that finishes
/// later closes what it opened.
#[derive(Default)]
pub(super) struct Hold(Arc<Mutex<Held>>);

impl Hold {
    pub fn stop(&self) -> Option<Box<dyn Capture>> {
        let mut held = lock(&self.0);
        held.stopped = true;
        held.capture.take()
    }
}

impl Drop for Hold {
    fn drop(&mut self) {
        drop(self.stop());
    }
}

#[derive(Default)]
struct Tapped {
    live: bool,
    paused: bool,
    latest: Option<Picture>,
    stream: Option<PictureSlot>,
    epoch: u64,
}

/// Where captured pictures go: the UI, and the stream once there is one. It holds the
/// newest only, which is what lets a preview of a still window carry into its share.
#[derive(Clone)]
pub(super) struct Tap {
    state: Arc<Mutex<Tapped>>,
    pictures: Pictures,
}

impl Tap {
    fn sink(&self) -> PictureSink {
        let tap = self.clone();
        Box::new(move |picture| {
            let mut state = lock(&tap.state);
            if !state.live || state.paused {
                return;
            }
            state.latest = Some(picture.clone());
            if let Some(stream) = &state.stream {
                stream.offer(picture.clone());
            }
            tap.pictures.offer(&Screen::Shared, state.epoch, picture);
        })
    }

    pub fn attach(&self, stream: PictureSlot) {
        let mut state = lock(&self.state);
        if let Some(picture) = &state.latest {
            stream.offer(picture.clone());
        }
        state.stream = Some(stream);
    }

    /// Nothing captured before or during a pause is shown after it.
    pub fn pause(&self, paused: bool) {
        let mut state = lock(&self.state);
        state.paused = paused;
        if paused {
            state.latest = None;
        }
    }

    fn close(&self) {
        let mut state = lock(&self.state);
        state.live = false;
        state.latest = None;
        state.stream = None;
    }
}

/// A screen or window being captured.
pub(super) struct Feed {
    pub id: u64,
    pub source: CaptureSource,
    pub options: CaptureOptions,
    pub tap: Tap,
    hold: Hold,
    pub started: bool,
}

impl Drop for Feed {
    fn drop(&mut self) {
        self.tap.close();
    }
}

#[derive(Default)]
pub(super) struct Picker {
    /// Numbers source lists, so results for an older one are dropped.
    listing: u64,
    waiting: VecDeque<(CaptureSource, (u32, u32))>,
    running: usize,
}

impl State {
    /// Opens `source`, reporting [`Event::Started`] and, if it stops by itself,
    /// [`Event::Ended`].
    pub fn open_feed(&mut self, source: CaptureSource, options: CaptureOptions) -> Feed {
        let id = self.streams.number();
        let tap = Tap {
            state: Arc::new(Mutex::new(Tapped {
                live: true,
                epoch: self.updates.renew(Screen::Shared),
                ..Tapped::default()
            })),
            pictures: self.updates.pictures(),
        };
        let (sink, chosen) = (tap.sink(), source.clone());
        let report = self.report.clone();
        let ended: CaptureEnded = Box::new(move |error| {
            let _ = report.send(Report::Stream(Event::Ended { feed: id, error }));
        });
        let hold = self.start_capture(
            move |capture| capture.start(&chosen, options, sink, ended),
            move |result| Event::Started { feed: id, result },
        );
        Feed {
            id,
            source,
            options,
            tap,
            hold,
            started: false,
        }
    }

    /// Runs a capture start beside the engine and keeps what it opens in the returned
    /// [`Hold`].
    pub fn start_capture(
        &mut self,
        start: impl FnOnce(&dyn ScreenCapture) -> Result<Box<dyn Capture>, MediaError> + Send + 'static,
        done: impl FnOnce(Result<(), MediaError>) -> Event + Send + 'static,
    ) -> Hold {
        let hold = Hold::default();
        let held = hold.0.clone();
        let capture = self.deps.capture.clone();
        let report = self.report.clone();
        let opening = tokio::task::spawn_blocking(move || {
            if lock(&held).stopped {
                return Ok(None);
            }
            let mut opened = start(&*capture)?;
            let (ready, waiting) = oneshot::channel();
            let waiting = opened
                .when_ready(Box::new(move || {
                    let _ = ready.send(());
                }))
                .then_some(waiting);
            let mut held = lock(&held);
            if held.stopped {
                drop(held);
                drop(opened);
            } else {
                held.capture = Some(opened);
            }
            Ok(waiting)
        });
        self.track(tokio::spawn(async move {
            let opened = opening
                .await
                .unwrap_or_else(|_| Err(MediaError(CAPTURE_FAILED.into())));
            let result = match opened {
                Ok(Some(waiting)) => match waiting.await {
                    Ok(()) => Ok(()),
                    // Stopped, or the user refused, which the capture reports itself.
                    Err(_) => return,
                },
                other => other.map(drop),
            };
            let _ = report.send(Report::Stream(done(result)));
        }));
        hold
    }

    pub fn close_feed(&mut self, feed: Feed) {
        feed.tap.close();
        self.updates.retire(&Screen::Shared);
        self.stop_capture(&feed.hold);
    }

    /// Stops a capture now. Closing may block briefly, so it happens beside the engine.
    pub fn stop_capture(&mut self, hold: &Hold) {
        if let Some(capture) = hold.stop() {
            self.track(tokio::task::spawn_blocking(move || drop(capture)));
        }
    }

    pub fn list_sources(&mut self) {
        let picker = &mut self.streams.picker;
        picker.listing += 1;
        picker.waiting.clear();
        let listing = picker.listing;
        let capture = self.deps.capture.clone();
        let report = self.report.clone();
        tokio::spawn(async move {
            let result = tokio::task::spawn_blocking(move || capture.sources())
                .await
                .unwrap_or_else(|_| Err(MediaError("Couldn’t list screens and windows.".into())));
            let _ = report.send(Report::Stream(Event::Sources { listing, result }));
        });
    }

    pub fn sources(&mut self, listing: u64, result: Result<Vec<CaptureSource>, MediaError>) {
        if listing != self.streams.picker.listing {
            return;
        }
        match result {
            Ok(sources) => self.send(CallUpdate::Sources(sources)),
            Err(error) => {
                self.send(CallUpdate::Sources(Vec::new()));
                self.fail(&error.0);
            }
        }
    }

    pub fn thumbnail(&mut self, source: CaptureSource, max: (u32, u32)) {
        let max = (
            max.0.clamp(1, THUMBNAIL_MAX.0),
            max.1.clamp(1, THUMBNAIL_MAX.1),
        );
        let waiting = &mut self.streams.picker.waiting;
        let wanted = (source, max);
        if waiting.contains(&wanted) {
            return;
        }
        waiting.push_back(wanted);
        let dropped = (waiting.len() > THUMBNAIL_QUEUE)
            .then(|| waiting.pop_front())
            .flatten();
        if let Some((source, _)) = dropped {
            self.send(CallUpdate::Thumbnail {
                source,
                picture: None,
            });
        }
        self.pump_thumbnails();
    }

    fn pump_thumbnails(&mut self) {
        while self.streams.picker.running < THUMBNAIL_WORKERS {
            let picker = &mut self.streams.picker;
            let Some((source, max)) = picker.waiting.pop_front() else {
                return;
            };
            picker.running += 1;
            let listing = picker.listing;
            let capture = self.deps.capture.clone();
            let report = self.report.clone();
            tokio::spawn(async move {
                let chosen = source.clone();
                let picture = tokio::task::spawn_blocking(move || capture.thumbnail(&chosen, max))
                    .await
                    .unwrap_or_default();
                let _ = report.send(Report::Stream(Event::Thumbnail {
                    listing,
                    source,
                    picture,
                }));
            });
        }
    }

    pub fn thumbnail_ready(
        &mut self,
        listing: u64,
        source: CaptureSource,
        picture: Option<Picture>,
    ) {
        self.streams.picker.running -= 1;
        if listing == self.streams.picker.listing {
            self.send(CallUpdate::Thumbnail { source, picture });
        }
        self.pump_thumbnails();
    }

    /// Nothing queued for a picker survives the engine or its account.
    pub fn forget_thumbnails(&mut self) {
        self.streams.picker.listing += 1;
        self.streams.picker.waiting.clear();
    }
}
