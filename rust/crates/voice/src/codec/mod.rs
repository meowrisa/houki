//! Opus at 48 kHz, the per-speaker jitter buffers and the stereo mixer.

mod mixer;
mod opus;

pub use mixer::Mixer;
pub use opus::{Decoder, Encoder, OpusError};

pub const RATE: usize = 48_000;
/// Samples per channel in one 20 ms frame.
pub const SAMPLES: usize = 960;
/// Interleaved samples in one 20 ms stereo frame.
pub const STEREO: usize = SAMPLES * 2;
/// The Opus silence frame sent at the end of a talk spurt.
pub const SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];
/// Largest Opus frame accepted from a peer or produced by us.
pub const MAX_OPUS: usize = 1275;

/// Peak level of 16-bit PCM as 0 to 100.
pub fn level(samples: &[i16]) -> u32 {
    let peak = samples.iter().map(|s| s.unsigned_abs()).max().unwrap_or(0);
    (u32::from(peak) * 100 / 32_767).min(100)
}

/// One encoded frame, held inline so queueing it never allocates.
#[derive(Clone, Copy)]
pub struct OpusPacket {
    len: u16,
    data: [u8; MAX_OPUS],
}

impl Default for OpusPacket {
    fn default() -> Self {
        Self {
            len: 0,
            data: [0; MAX_OPUS],
        }
    }
}

impl std::fmt::Debug for OpusPacket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "OpusPacket({} bytes)", self.len)
    }
}

impl OpusPacket {
    pub fn as_slice(&self) -> &[u8] {
        &self.data[..usize::from(self.len)]
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Encodes interleaved PCM holding a whole frame for the encoder's channel count.
    pub fn encode(&mut self, encoder: &mut Encoder, pcm: &[i16]) -> Result<(), OpusError> {
        self.len = 0;
        let written = encoder.encode(pcm, &mut self.data)?;
        self.len = written as u16;
        Ok(())
    }
}
