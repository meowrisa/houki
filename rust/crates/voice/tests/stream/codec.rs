//! A stand-in H.264 codec: parameter sets and a slice that carries the picture's size
//! and one colour. It checks that each codec stays on the thread that made it.

use aaacord_types::media::{
    AccessUnit, EncoderSettings, MediaError, Picture, VideoCodecs, VideoDecoder, VideoEncoder,
};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

#[derive(Default)]
pub struct Log {
    pub encoders: Vec<EncoderSettings>,
    pub bitrates: Vec<u32>,
    pub encoded: u64,
    pub keys: u64,
    pub decoders: u64,
    pub dropped: u64,
    pub wrong_thread: u64,
    /// Decode calls that must fail.
    pub fail_decodes: u32,
    pub refuse_bitrate: bool,
}

#[derive(Clone, Default)]
pub struct Fake {
    pub log: Arc<Mutex<Log>>,
    /// Decode to a 2x2 picture, so a measurement is not about filling pixels.
    pub tiny: bool,
}

impl Fake {
    pub fn log<R>(&self, read: impl FnOnce(&mut Log) -> R) -> R {
        read(&mut self.log.lock().unwrap())
    }
}

/// Never zero, so no payload byte can look like a start code.
fn put(out: &mut Vec<u8>, value: u32) {
    out.extend((0..8).map(|i| 0x10 | ((value >> (28 - 4 * i)) & 15) as u8));
}

fn get(data: &[u8]) -> u32 {
    data[..8]
        .iter()
        .fold(0, |v, b| (v << 4) | u32::from(b & 15))
}

const SPS: [u8; 10] = [0, 0, 0, 1, 0x67, 0x42, 0xc0, 0x1f, 0xda, 0x01];
const PPS: [u8; 8] = [0, 0, 0, 1, 0x68, 0xce, 0x3c, 0x80];

struct Owner {
    codec: Fake,
    thread: ThreadId,
}

impl Owner {
    fn new(codec: &Fake) -> Self {
        Self {
            codec: codec.clone(),
            thread: std::thread::current().id(),
        }
    }

    fn check(&self) {
        if std::thread::current().id() != self.thread {
            self.codec.log(|log| log.wrong_thread += 1);
        }
    }
}

impl Drop for Owner {
    fn drop(&mut self) {
        self.check();
        self.codec.log(|log| log.dropped += 1);
    }
}

struct Encoder {
    owner: Owner,
    settings: EncoderSettings,
}

impl VideoEncoder for Encoder {
    fn encode(
        &mut self,
        picture: &Picture,
        key: bool,
        out: &mut AccessUnit,
    ) -> Result<bool, MediaError> {
        self.owner.check();
        let s = self.settings;
        assert_eq!(
            (picture.width, picture.height),
            (s.width, s.height),
            "the publisher hands over pictures of the encoder size"
        );
        if key {
            out.data.extend_from_slice(&SPS);
            out.data.extend_from_slice(&PPS);
            out.data.extend_from_slice(&[0, 0, 0, 1, 0x65, 0x88, 0x84]);
        } else {
            out.data.extend_from_slice(&[0, 0, 0, 1, 0x41, 0x9a, 0x21]);
        }
        put(&mut out.data, s.width);
        put(&mut out.data, s.height);
        put(&mut out.data, u32::from(picture.bgra()[0]));
        let size = (s.bitrate / 8 / s.fps) as usize;
        out.data.resize(size.max(out.data.len()), 0x5a);
        out.key = key;
        self.owner.codec.log(|log| {
            log.encoded += 1;
            log.keys += u64::from(key);
        });
        Ok(true)
    }

    fn set_bitrate(&mut self, bitrate: u32) -> Result<(), MediaError> {
        self.owner.check();
        if self.owner.codec.log(|log| {
            log.bitrates.push(bitrate);
            log.refuse_bitrate
        }) {
            return Err(MediaError("no".into()));
        }
        self.settings.bitrate = bitrate;
        Ok(())
    }
}

struct Decoder(Owner);

impl VideoDecoder for Decoder {
    fn decode(&mut self, unit: &AccessUnit) -> Result<Option<Picture>, MediaError> {
        self.0.check();
        let fail = self.0.codec.log(|log| {
            let fail = log.fail_decodes > 0;
            log.fail_decodes = log.fail_decodes.saturating_sub(1);
            fail
        });
        if fail {
            return Err(MediaError("broken".into()));
        }
        let slice = unit
            .data
            .windows(5)
            .position(|w| w[..4] == [0, 0, 0, 1] && matches!(w[4] & 31, 1 | 5))
            .map(|at| &unit.data[at + 7..])
            .filter(|rest| rest.len() >= 24)
            .ok_or_else(|| MediaError("not a fake frame".into()))?;
        let (width, height, colour) = if self.0.codec.tiny {
            (2, 2, get(&slice[16..]))
        } else {
            (get(slice), get(&slice[8..]), get(&slice[16..]))
        };
        Ok(Picture::new(
            width,
            height,
            vec![colour as u8; width as usize * height as usize * 4],
        ))
    }
}

impl VideoCodecs for Fake {
    fn encoder(&self, settings: EncoderSettings) -> Result<Box<dyn VideoEncoder>, MediaError> {
        self.log(|log| log.encoders.push(settings));
        Ok(Box::new(Encoder {
            owner: Owner::new(self),
            settings,
        }))
    }

    fn decoder(&self) -> Result<Box<dyn VideoDecoder>, MediaError> {
        self.log(|log| log.decoders += 1);
        Ok(Box::new(Decoder(Owner::new(self))))
    }
}

pub fn picture(width: u32, height: u32, colour: u8) -> Picture {
    Picture::new(
        width,
        height,
        vec![colour; width as usize * height as usize * 4],
    )
    .unwrap()
}
