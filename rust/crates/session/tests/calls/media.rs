//! A fake screen and fake codecs. Nothing here looks at the real desktop.

use crate::server::lock;
use aaacord_types::media::{
    AccessUnit, Capture, CaptureEnded, CaptureKind, CaptureOptions, CaptureSource, EncoderSettings,
    MediaError, Picture, PictureSink, ScreenCapture, SoundSink, VideoCodecs, VideoDecoder,
    VideoEncoder,
};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;
use tokio::sync::Notify;

pub fn source(handle: isize) -> CaptureSource {
    CaptureSource {
        kind: CaptureKind::Window,
        handle,
        process: 4242,
        title: "Test pattern".into(),
        detail: "aaacord test".into(),
    }
}

pub fn picture(colour: u8) -> Picture {
    Picture::new(64, 36, vec![colour; 64 * 36 * 4]).unwrap()
}

struct Running<S> {
    id: u64,
    sink: S,
    ended: Option<CaptureEnded>,
}

#[derive(Default)]
pub struct ScreenState {
    next: u64,
    pictures: Vec<Running<PictureSink>>,
    sounds: Vec<Running<SoundSink>>,
    /// Sinks of captures already closed, to deliver late.
    stale: Vec<PictureSink>,
    /// Every picture capture started.
    pub started: Vec<(CaptureSource, CaptureOptions)>,
    pub sound_started: usize,
    pub listed: usize,
    pub refuse: Option<&'static str>,
    pub refuse_sound: bool,
    /// Starts and thumbnails wait while this is set.
    pub held: bool,
    waiting: usize,
    /// Captures started now wait on the system's chooser until `choose`.
    pub choosing: bool,
    chosen: Vec<Box<dyn FnOnce() + Send>>,
    pub thumbnailing: usize,
    pub most_thumbnailing: usize,
    pub thumbnails: usize,
}

#[derive(Default)]
struct Shared {
    state: Mutex<ScreenState>,
    released: Condvar,
    changed: Notify,
}

#[derive(Clone, Default)]
pub struct Screen(Arc<Shared>);

impl Screen {
    pub fn state<R>(&self, read: impl FnOnce(&mut ScreenState) -> R) -> R {
        read(&mut lock(&self.0.state))
    }

    /// Picture captures open now.
    pub fn open(&self) -> usize {
        self.state(|s| s.pictures.len())
    }

    pub fn sound_open(&self) -> usize {
        self.state(|s| s.sounds.len())
    }

    pub fn starts(&self) -> usize {
        self.state(|s| s.started.len())
    }

    /// How many calls are held.
    pub fn waiting(&self) -> usize {
        self.state(|s| s.waiting)
    }

    pub fn show(&self, colour: u8) {
        self.state(|s| {
            for capture in &mut s.pictures {
                (capture.sink)(picture(colour));
            }
        });
    }

    pub fn show_late(&self, colour: u8) {
        self.state(|s| {
            for sink in &mut s.stale {
                sink(picture(colour));
            }
        });
    }

    /// 20 ms of a loud square wave into every open sound capture.
    pub fn sound(&self) {
        let block: Vec<i16> = (0..1920)
            .map(|i| if (i / 96) % 2 == 0 { 8000 } else { -8000 })
            .collect();
        self.state(|s| {
            for capture in &mut s.sounds {
                (capture.sink)(&block);
            }
        });
    }

    /// The source closes.
    pub fn end(&self, reason: &str) {
        let ended: Vec<CaptureEnded> = self.state(|s| {
            s.pictures
                .iter_mut()
                .filter_map(|c| c.ended.take())
                .collect()
        });
        for ended in ended {
            ended(MediaError(reason.into()));
        }
    }

    pub fn end_sound(&self) {
        let ended: Vec<CaptureEnded> =
            self.state(|s| s.sounds.iter_mut().filter_map(|c| c.ended.take()).collect());
        for ended in ended {
            ended(MediaError("lost".into()));
        }
    }

    /// The user answers the system's chooser.
    pub fn choose(&self) {
        for then in self.state(|s| std::mem::take(&mut s.chosen)) {
            then();
        }
    }

    pub fn hold(&self) {
        self.state(|s| s.held = true);
    }

    pub fn release(&self) {
        self.state(|s| s.held = false);
        self.0.released.notify_all();
    }

    fn pass(&self) {
        let mut state = lock(&self.0.state);
        state.waiting += 1;
        self.0.changed.notify_waiters();
        while state.held {
            let (next, timeout) = self
                .0
                .released
                .wait_timeout(state, Duration::from_secs(10))
                .unwrap();
            state = next;
            assert!(!timeout.timed_out(), "a held call was never released");
        }
        state.waiting -= 1;
    }

    /// Waits for the fake to reach a state.
    pub async fn until(&self, what: &str, done: impl Fn(&Self) -> bool) {
        let wait = async {
            loop {
                let changed = self.0.changed.notified();
                tokio::pin!(changed);
                changed.as_mut().enable();
                if done(self) {
                    return;
                }
                changed.await;
            }
        };
        tokio::time::timeout(Duration::from_secs(10), wait)
            .await
            .unwrap_or_else(|_| panic!("{what}"));
    }
}

struct Handle {
    screen: Screen,
    id: u64,
}

impl Capture for Handle {
    fn when_ready(&mut self, then: Box<dyn FnOnce() + Send>) -> bool {
        self.screen.state(|s| {
            if s.choosing {
                s.chosen.push(then);
            }
            s.choosing
        })
    }
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.screen.state(|s| {
            if let Some(at) = s.pictures.iter().position(|c| c.id == self.id) {
                let gone = s.pictures.remove(at);
                s.stale.push(gone.sink);
            }
            s.sounds.retain(|c| c.id != self.id);
        });
        self.screen.0.changed.notify_waiters();
    }
}

impl ScreenCapture for Screen {
    fn sources(&self) -> Result<Vec<CaptureSource>, MediaError> {
        self.state(|s| s.listed += 1);
        Ok(vec![source(1), source(2)])
    }

    fn thumbnail(&self, _: &CaptureSource, _: (u32, u32)) -> Option<Picture> {
        self.state(|s| {
            s.thumbnailing += 1;
            s.most_thumbnailing = s.most_thumbnailing.max(s.thumbnailing);
        });
        self.pass();
        self.state(|s| {
            s.thumbnailing -= 1;
            s.thumbnails += 1;
        });
        Some(picture(7))
    }

    fn start(
        &self,
        source: &CaptureSource,
        options: CaptureOptions,
        sink: PictureSink,
        ended: CaptureEnded,
    ) -> Result<Box<dyn Capture>, MediaError> {
        self.state(|s| s.started.push((source.clone(), options)));
        self.pass();
        let id = self.state(|s| {
            if let Some(reason) = s.refuse {
                return Err(MediaError(reason.into()));
            }
            s.next += 1;
            s.pictures.push(Running {
                id: s.next,
                sink,
                ended: Some(ended),
            });
            Ok(s.next)
        })?;
        self.0.changed.notify_waiters();
        Ok(Box::new(Handle {
            screen: self.clone(),
            id,
        }))
    }

    fn sound(&self, sink: SoundSink, ended: CaptureEnded) -> Result<Box<dyn Capture>, MediaError> {
        let id = self.state(|s| {
            s.sound_started += 1;
            if s.refuse_sound {
                return Err(MediaError(
                    "Stream sound needs a newer version of Windows.".into(),
                ));
            }
            s.next += 1;
            s.sounds.push(Running {
                id: s.next,
                sink,
                ended: Some(ended),
            });
            Ok(s.next)
        })?;
        self.0.changed.notify_waiters();
        Ok(Box::new(Handle {
            screen: self.clone(),
            id,
        }))
    }
}

// --- Codecs -----------------------------------------------------------------------------

/// A stand-in H.264: parameter sets and a slice carrying the picture's size and colour.
pub struct Codecs;

const SPS: [u8; 10] = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0xda, 0x01];
const PPS: [u8; 8] = [0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];

/// Never zero, so no payload byte can look like a start code.
fn put(out: &mut Vec<u8>, value: u32) {
    out.extend((0..8).map(|i| 0x10 | ((value >> (28 - 4 * i)) & 15) as u8));
}

fn get(data: &[u8]) -> u32 {
    data[..8]
        .iter()
        .fold(0, |v, b| (v << 4) | u32::from(b & 15))
}

struct Encoder;

impl VideoEncoder for Encoder {
    fn encode(
        &mut self,
        picture: &Picture,
        key: bool,
        out: &mut AccessUnit,
    ) -> Result<bool, MediaError> {
        out.data.clear();
        if key {
            out.data.extend_from_slice(&SPS);
            out.data.extend_from_slice(&PPS);
            out.data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84]);
        } else {
            out.data.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9a, 0x21]);
        }
        put(&mut out.data, picture.width);
        put(&mut out.data, picture.height);
        put(&mut out.data, u32::from(picture.bgra()[0]));
        out.key = key;
        Ok(true)
    }

    fn set_bitrate(&mut self, _: u32) -> Result<(), MediaError> {
        Ok(())
    }
}

struct Decoder;

impl VideoDecoder for Decoder {
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, MediaError> {
        let slice = unit
            .data
            .windows(5)
            .position(|w| w[..4] == [0, 0, 0, 1] && matches!(w[4] & 31, 1 | 5))
            .map(|at| &unit.data[at + 7..])
            .filter(|rest| rest.len() >= 24)
            .ok_or_else(|| MediaError("not a fake frame".into()))?;
        let (width, height, colour) = (get(slice), get(&slice[8..]), get(&slice[16..]));
        Ok(Picture::new(
            width,
            height,
            vec![colour as u8; width as usize * height as usize * 4],
        ))
    }
}

impl VideoCodecs for Codecs {
    fn encoder(&self, _: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
        Ok(Box::new(Encoder))
    }

    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError> {
        Ok(Box::new(Decoder))
    }
}
