//! Voice memos: mono Ogg Opus at 32 kbit/s with a waveform, at most 90 seconds.

use crate::audio::lock;
use crate::codec::{Decoder, Encoder, MAX_OPUS, SAMPLES, level};
use crate::devices::{AudioDevices, AudioStream, DeviceError};
use ogg::reading::PacketReader;
use ogg::writing::{PacketWriteEndInfo, PacketWriter};
use std::io::Cursor;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::{Arc, Mutex};

const RATE: usize = 48_000;
pub const MAX_SECONDS: usize = 90;
const MAX_BYTES: usize = 2 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum MemoError {
    #[error("Record between 0.2 and 90 seconds.")]
    Length,
    #[error("Expected Ogg Opus.")]
    Format,
    #[error("Unsupported voice memo.")]
    Unsupported,
    #[error("Empty recording.")]
    Empty,
    #[error("Could not encode the recording.")]
    Encode,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Memo {
    /// An Ogg Opus file.
    pub bytes: Vec<u8>,
    pub seconds: f64,
    /// Up to 256 peak values, one per 100 ms.
    pub waveform: Vec<u8>,
}

impl Memo {
    /// Encodes 48 kHz mono.
    pub fn encode(samples: &[i16]) -> Result<Self, MemoError> {
        if !(RATE / 5..=RATE * MAX_SECONDS).contains(&samples.len()) {
            return Err(MemoError::Length);
        }
        let mut encoder = Encoder::new(1, 32_000).map_err(|_| MemoError::Encode)?;
        let skip = encoder.lookahead() as usize;
        let mut serial = [0u8; 4];
        getrandom::fill(&mut serial).map_err(|_| MemoError::Encode)?;
        let serial = u32::from_le_bytes(serial);
        let mut writer = PacketWriter::new(Vec::new());
        let mut write = |data: Vec<u8>, end, granule| {
            writer
                .write_packet(data, serial, end, granule)
                .map_err(|_| MemoError::Encode)
        };

        let mut head = b"OpusHead\x01\x01".to_vec();
        head.extend_from_slice(&(skip as u16).to_le_bytes());
        head.extend_from_slice(&(RATE as u32).to_le_bytes());
        head.extend_from_slice(&[0, 0, 0]);
        write(head, PacketWriteEndInfo::EndPage, 0)?;
        let mut tags = b"OpusTags".to_vec();
        tags.extend_from_slice(&7u32.to_le_bytes());
        tags.extend_from_slice(b"aaacord");
        tags.extend_from_slice(&0u32.to_le_bytes());
        write(tags, PacketWriteEndInfo::EndPage, 0)?;

        // Flush the encoder delay; the final granule trims the padding.
        let total = samples.len() + skip;
        let frames = total.div_ceil(SAMPLES);
        let mut frame = [0i16; SAMPLES];
        let mut packet = [0u8; MAX_OPUS];
        for index in 0..frames {
            let start = (index * SAMPLES).min(samples.len());
            let count = SAMPLES.min(samples.len() - start);
            frame[..count].copy_from_slice(&samples[start..start + count]);
            frame[count..].fill(0);
            let written = encoder
                .encode(&frame, &mut packet)
                .map_err(|_| MemoError::Encode)?;
            let last = index + 1 == frames;
            let end = if last {
                PacketWriteEndInfo::EndStream
            } else {
                PacketWriteEndInfo::NormalPacket
            };
            let granule = if last { total } else { (index + 1) * SAMPLES };
            write(packet[..written].to_vec(), end, granule as u64)?;
        }

        let mut waveform = vec![0u8; (samples.len() / (RATE / 10)).clamp(1, 256)];
        let bins = waveform.len();
        for (i, sample) in samples.iter().enumerate() {
            let bin = &mut waveform[i * bins / samples.len()];
            *bin = (*bin).max((sample.unsigned_abs() / 128).min(255) as u8);
        }
        Ok(Self {
            bytes: writer.into_inner(),
            seconds: samples.len() as f64 / RATE as f64,
            waveform,
        })
    }

    /// Decodes a memo to 48 kHz interleaved stereo for playback.
    pub fn decode(bytes: &[u8]) -> Result<Vec<i16>, MemoError> {
        if !(48..=MAX_BYTES).contains(&bytes.len())
            || !bytes.starts_with(b"OggS")
            || !bytes[..bytes.len().min(256)]
                .windows(8)
                .any(|w| w == b"OpusHead")
        {
            return Err(MemoError::Format);
        }
        let mut reader = PacketReader::new(Cursor::new(bytes));
        let mut next = || reader.read_packet().map_err(|_| MemoError::Unsupported);
        let head = next()?.ok_or(MemoError::Format)?;
        if head.data.len() < 19 || !head.data.starts_with(b"OpusHead") {
            return Err(MemoError::Format);
        }
        let skip = usize::from(u16::from_le_bytes([head.data[10], head.data[11]]));
        next()?
            .filter(|p| p.data.starts_with(b"OpusTags"))
            .ok_or(MemoError::Format)?;
        let mut decoder = Decoder::new().map_err(|_| MemoError::Unsupported)?;
        let mut frame = vec![0i16; 5760 * 2];
        let mut out = Vec::new();
        let limit = (MAX_SECONDS + 1) * RATE * 2;
        let mut end = None;
        while let Some(packet) = next()? {
            if packet.data.is_empty() {
                continue;
            }
            let samples = decoder
                .decode(Some(&packet.data), &mut frame, 5760)
                .map_err(|_| MemoError::Unsupported)?;
            if samples == 0 || out.len() > limit {
                return Err(MemoError::Unsupported);
            }
            out.extend_from_slice(&frame[..samples * 2]);
            if packet.last_in_stream() {
                end = Some(packet.absgp_page());
            }
        }
        if let Some(end) = end
            && let Ok(end) = usize::try_from(end)
        {
            out.truncate(end.saturating_mul(2).min(out.len()));
        }
        out.drain(..(skip * 2).min(out.len()));
        if out.is_empty() {
            return Err(MemoError::Empty);
        }
        Ok(out)
    }
}

#[derive(Default)]
struct Recording {
    samples: Mutex<Vec<i16>>,
    level: AtomicU32,
    ended: AtomicBool,
}

/// Records one memo. Stops itself at 90 seconds or when the device goes away.
#[derive(Default)]
pub struct MemoRecorder {
    shared: Arc<Recording>,
    input: Option<Box<dyn AudioStream>>,
}

impl MemoRecorder {
    pub fn start(&mut self, devices: &dyn AudioDevices, endpoint: &str) -> Result<(), DeviceError> {
        if self.input.is_some() || self.ended() {
            return Err(DeviceError::Backend("already recording".into()));
        }
        let sink = self.shared.clone();
        let lost = self.shared.clone();
        self.input = Some(devices.capture(
            endpoint,
            Box::new(move |mono| {
                if sink.ended.load(Ordering::Acquire) {
                    return;
                }
                let mut samples = lock(&sink.samples);
                let left = MAX_SECONDS * RATE - samples.len();
                let next = &mono[..mono.len().min(left)];
                sink.level.store(level(next), Ordering::Relaxed);
                samples.extend_from_slice(next);
                if mono.len() >= left {
                    sink.ended.store(true, Ordering::Release);
                }
            }),
            Box::new(move || lost.ended.store(true, Ordering::Release)),
        )?);
        Ok(())
    }

    pub fn level(&self) -> u32 {
        self.shared.level.load(Ordering::Relaxed)
    }

    pub fn seconds(&self) -> f64 {
        lock(&self.shared.samples).len() as f64 / RATE as f64
    }

    pub fn ended(&self) -> bool {
        self.shared.ended.load(Ordering::Acquire)
    }

    /// Closes the microphone and returns what was recorded.
    pub fn stop(&mut self) -> Vec<i16> {
        self.shared.ended.store(true, Ordering::Release);
        self.input = None;
        lock(&self.shared.samples).clone()
    }
}
