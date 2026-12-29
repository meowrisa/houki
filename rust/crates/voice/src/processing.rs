//! Microphone processing: input gain and framing, RNNoise with a strength mix, and
//! the voice-activity gate with its release tail. Nothing here allocates per frame.

use crate::codec::STEREO;
use nnnoiseless::DenoiseState;

const BLOCK: usize = DenoiseState::FRAME_SIZE; // 10 ms at 48 kHz

/// Cuts device chunks of any size into 20 ms stereo frames. Partial speech must not
/// cross a mute, a key release, a device change or a new media session: drop the
/// framer or call [`Framer::reset`].
pub struct Framer {
    buffer: Box<[i16; STEREO]>,
    count: usize,
}

impl Default for Framer {
    fn default() -> Self {
        Self {
            buffer: Box::new([0; STEREO]),
            count: 0,
        }
    }
}

impl Framer {
    pub fn reset(&mut self) {
        self.count = 0;
    }

    /// Applies `gain` percent to mono input and calls `submit` for each full frame.
    pub fn push(&mut self, mono: &[i16], gain: i32, mut submit: impl FnMut(&mut [i16])) {
        let gain = gain.clamp(0, 200);
        for &value in mono {
            let sample = (i32::from(value) * gain / 100).clamp(-32_768, 32_767) as i16;
            self.buffer[self.count] = sample;
            self.buffer[self.count + 1] = sample;
            self.count += 2;
            if self.count == STEREO {
                self.count = 0;
                submit(&mut self.buffer[..]);
            }
        }
    }
}

/// RNNoise, blended with the dry signal by strength. The dry path is delayed one
/// 10 ms block so both line up with the denoiser's latency.
pub struct SpeechProcessor {
    state: Box<DenoiseState<'static>>,
    input: [f32; BLOCK],
    output: [f32; BLOCK],
    delayed: [f32; BLOCK],
    strength: f32,
}

impl SpeechProcessor {
    /// `strength` is 0 to 100.
    pub fn new(strength: i32) -> Self {
        Self {
            state: DenoiseState::new(),
            input: [0.0; BLOCK],
            output: [0.0; BLOCK],
            delayed: [0.0; BLOCK],
            strength: strength.clamp(0, 100) as f32 / 100.0,
        }
    }

    /// Processes 20 ms of stereo in place and returns the speech probability, 0 to 100.
    /// Returns `None` and leaves other lengths untouched.
    pub fn process(&mut self, stereo: &mut [i16]) -> Option<u32> {
        if stereo.len() != STEREO {
            return None;
        }
        let mut probability = 0.0f32;
        for block in stereo.as_chunks_mut::<{ BLOCK * 2 }>().0 {
            for (input, pair) in self.input.iter_mut().zip(block.as_chunks::<2>().0) {
                *input = f32::from(pair[0]);
            }
            probability = probability.max(self.state.process_frame(&mut self.output, &self.input));
            for (i, pair) in block.as_chunks_mut::<2>().0.iter_mut().enumerate() {
                let sample =
                    self.delayed[i] * (1.0 - self.strength) + self.output[i] * self.strength;
                self.delayed[i] = self.input[i];
                let value = sample.round_ties_even().clamp(-32_768.0, 32_767.0) as i16;
                pair.fill(value);
            }
        }
        Some((probability * 100.0).clamp(0.0, 100.0) as u32)
    }
}

/// Opens on a frame peak at or above the threshold and stays open for the release time.
#[derive(Default)]
pub struct VoiceActivity {
    tail: u32,
}

impl VoiceActivity {
    pub fn pass(&mut self, peak: u32, threshold: i32, release_ms: i32) -> bool {
        if i64::from(peak) >= i64::from(threshold) {
            self.tail = release_ms.max(0) as u32 / 20;
            true
        } else if self.tail > 0 {
            self.tail -= 1;
            true
        } else {
            false
        }
    }
}
