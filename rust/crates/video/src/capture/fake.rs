//! A capture that draws its own picture and hums its own tone, for tests in other crates.
//! It runs through the same pacing, scaling, verification and teardown as the real one.

use super::engine::Engine;
use super::{FrameView, Frames, Monitor, Platform, Samples, Still, Window, WindowState};
use crate::signal::Signal;
use crate::{fail, pixels};
use aaacord_types::media::{
    Capture, CaptureEnded, CaptureKind, CaptureOptions, CaptureSource, MediaError, Picture,
    PictureSink, ScreenCapture, SoundSink,
};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

const DISPLAY: isize = 0x1001;
const WINDOW: isize = 0x2001;
const PROCESS: u32 = 4242;
/// The fake source draws at this rate; the engine limits it to what was asked for.
const SOURCE_FPS: u32 = 60;
const BLOCK_TIME: Duration = Duration::from_millis(20);

#[derive(Default)]
struct State {
    picture_end: Option<(u32, MediaError)>,
    sound_end: Option<(u32, MediaError)>,
    start_error: Option<MediaError>,
    /// Bumped by `end_now`; captures started before it are over.
    ended: Option<(u64, MediaError)>,
    generation: u64,
    wakers: Vec<std::sync::Weak<Signal>>,
}

#[derive(Clone)]
struct Shared(Arc<Mutex<State>>);

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// The generation a new capture belongs to.
    fn join(&self, wake: &Arc<Signal>) -> Result<u64, MediaError> {
        let mut state = self.state();
        if let Some(error) = state.start_error.clone() {
            return Err(error);
        }
        state.wakers.retain(|w| w.strong_count() > 0);
        state.wakers.push(Arc::downgrade(wake));
        Ok(state.generation)
    }

    fn ended(&self, generation: u64) -> Option<MediaError> {
        self.state()
            .ended
            .as_ref()
            .filter(|(at, _)| *at > generation)
            .map(|(_, error)| error.clone())
    }
}

pub(crate) struct Fake {
    size: (u32, u32),
    shared: Shared,
}

/// Synthetic `ScreenCapture`: one display and one window, a moving pattern and a tone.
pub struct FakeCapture {
    engine: Engine<Fake>,
    shared: Shared,
}

impl Default for FakeCapture {
    fn default() -> Self {
        Self::new(1280, 720)
    }
}

impl FakeCapture {
    /// A source of this size (clamped to 2..=4096 per side).
    pub fn new(width: u32, height: u32) -> Self {
        let shared = Shared(Arc::default());
        Self {
            engine: Engine {
                platform: Arc::new(Fake {
                    size: (width.clamp(2, 4096), height.clamp(2, 4096)),
                    shared: shared.clone(),
                }),
            },
            shared,
        }
    }

    /// Picture captures started from now end with `reason` after `pictures` frames.
    pub fn end_pictures_after(&self, pictures: u32, reason: &str) {
        self.shared.state().picture_end = Some((pictures, MediaError(reason.into())));
    }

    /// Sound captures started from now end with `reason` after `blocks` of 20 ms.
    pub fn end_sound_after(&self, blocks: u32, reason: &str) {
        self.shared.state().sound_end = Some((blocks, MediaError(reason.into())));
    }

    /// Every later start fails with `reason`.
    pub fn refuse_to_start(&self, reason: &str) {
        self.shared.state().start_error = Some(MediaError(reason.into()));
    }

    /// Ends every running capture now, as a closed window would.
    pub fn end_now(&self, reason: &str) {
        let mut state = self.shared.state();
        state.generation += 1;
        state.ended = Some((state.generation, MediaError(reason.into())));
        for wake in state.wakers.iter().filter_map(std::sync::Weak::upgrade) {
            wake.set();
        }
    }
}

impl ScreenCapture for FakeCapture {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        self.engine.sources()
    }
    fn thumbnail(&self, source: &CaptureSource, max: (u32, u32)) -> Option<Picture> {
        self.engine.thumbnail(source, max)
    }
    fn start(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        sink: PictureSink,
        ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        self.engine.start(source, options, sink, ended)
    }
    fn sound(&self, sink: SoundSink, ended: CaptureEnded) -> Result<Box<dyn Capture>, MediaError> {
        self.engine.sound(sink, ended)
    }
}

/// Coloured bars with a block that moves every frame.
fn draw(out: &mut [u8], width: usize, number: u32) {
    const BARS: [[u8; 3]; 4] = [[40, 40, 220], [40, 200, 40], [220, 60, 40], [200, 200, 200]];
    let height = out.len() / (width * 4);
    let block = (number as usize * 8) % width;
    for (y, row) in out.chunks_exact_mut(width * 4).enumerate() {
        for (x, pixel) in row.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let moving = y * 4 >= height * 3 && x >= block && x < block + width / 10 + 1;
            let colour = if moving {
                [240, 180, 100]
            } else {
                BARS[x * BARS.len() / width]
            };
            pixel[..3].copy_from_slice(&colour);
            pixel[3] = 255;
        }
    }
}

struct FakeFrames {
    shared: Shared,
    generation: u64,
    data: Vec<u8>,
    size: (u32, u32),
    number: u32,
    next: Instant,
    limit: Option<(u32, MediaError)>,
}

impl Frames for FakeFrames {
    fn newest(&mut self, take: &mut dyn FnMut(FrameView<'_>)) -> Result<bool, MediaError> {
        if let Some(error) = self.shared.ended(self.generation) {
            return Err(error);
        }
        if let Some((limit, error)) = &self.limit
            && self.number >= *limit
        {
            return Err(error.clone());
        }
        let now = Instant::now();
        if now < self.next {
            return Ok(false);
        }
        self.next = now + Duration::from_secs(1) / SOURCE_FPS;
        draw(&mut self.data, self.size.0 as usize, self.number);
        self.number += 1;
        take(FrameView {
            data: &self.data,
            stride: self.size.0 as usize * 4,
            width: self.size.0,
            height: self.size.1,
            source: self.size,
        });
        Ok(true)
    }
    fn closed(&self) -> bool {
        false
    }
    fn due_in(&self) -> Option<Duration> {
        Some(self.next.saturating_duration_since(Instant::now()))
    }
}

struct FakeTone {
    shared: Shared,
    generation: u64,
    blocks: u32,
    next: Instant,
    limit: Option<(u32, MediaError)>,
}

/// A 500 Hz triangle wave: ten whole cycles to the block.
fn tone() -> Vec<i16> {
    (0..960)
        .flat_map(|i| {
            let phase = i % 96;
            let value = if phase < 48 { phase } else { 96 - phase } - 24;
            [(value * 250) as i16; 2]
        })
        .collect()
}

impl Samples for FakeTone {
    fn read(&mut self, take: &mut dyn FnMut(&[i16])) -> Result<(), MediaError> {
        if let Some(error) = self.shared.ended(self.generation) {
            return Err(error);
        }
        let now = Instant::now();
        while self.next <= now {
            if let Some((limit, error)) = &self.limit
                && self.blocks >= *limit
            {
                return Err(error.clone());
            }
            take(&tone());
            self.blocks += 1;
            self.next += BLOCK_TIME;
            // Never deliver a backlog after a stall.
            if now.saturating_duration_since(self.next) > BLOCK_TIME * 5 {
                self.next = now;
            }
        }
        Ok(())
    }
    fn due_in(&self) -> Option<Duration> {
        Some(self.next.saturating_duration_since(Instant::now()))
    }
}

impl Platform for Fake {
    fn own_process(&self) -> u32 {
        1
    }
    fn monitors(&self) -> Result<Vec<Monitor>, MediaError> {
        Ok(vec![Monitor {
            handle: DISPLAY,
            device: "FAKE".into(),
            left: 0,
            top: 0,
            width: self.size.0,
            height: self.size.1,
            primary: true,
        }])
    }
    fn windows(&self) -> Result<Vec<Window>, MediaError> {
        Ok(vec![Window {
            handle: WINDOW,
            process: PROCESS,
            title: "Test pattern".into(),
            class: "Fake".into(),
            visible: true,
            cloaked: false,
            tool: false,
            width: self.size.0,
            height: self.size.1,
        }])
    }
    fn app_name(&self, _process: u32) -> String {
        "aaacord test".into()
    }
    fn window(&self, handle: isize) -> Option<WindowState> {
        (handle == WINDOW).then_some(WindowState {
            process: PROCESS,
            hidden_from_capture: false,
        })
    }
    fn monitor(&self, handle: isize) -> Option<Monitor> {
        self.monitors()
            .ok()?
            .into_iter()
            .find(|m| m.handle == handle)
    }
    fn still(&self, _source: &CaptureSource) -> Option<Still> {
        let still = pixels::picture_with(self.size.0, self.size.1, |out| {
            draw(out, self.size.0 as usize, 0);
        })?;
        Some(Still {
            data: still.bgra().to_vec(),
            width: still.width,
            height: still.height,
        })
    }
    fn video(
        &self,
        source: &CaptureSource,
        _options: CaptureOptions,
        wake: Arc<Signal>,
    ) -> Result<Box<dyn Frames>, MediaError> {
        if source.kind == CaptureKind::Window && source.handle != WINDOW {
            return Err(fail("Unknown fake source."));
        }
        let generation = self.shared.join(&wake)?;
        let count = self.size.0 as usize * self.size.1 as usize * 4;
        Ok(Box::new(FakeFrames {
            limit: self.shared.state().picture_end.clone(),
            shared: self.shared.clone(),
            generation,
            data: vec![0; count],
            size: self.size,
            number: 0,
            next: Instant::now(),
        }))
    }
    fn sound(&self, wake: Arc<Signal>) -> Result<Box<dyn Samples>, MediaError> {
        let generation = self.shared.join(&wake)?;
        Ok(Box::new(FakeTone {
            limit: self.shared.state().sound_end.clone(),
            shared: self.shared.clone(),
            generation,
            blocks: 0,
            next: Instant::now(),
        }))
    }
}
