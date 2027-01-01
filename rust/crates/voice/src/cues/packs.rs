//! Original scores. Each note gives the start and duration in ms, then pitch in Hz.
use super::{Cue, SoundPack, mono_wave, wave};
use std::f64::consts::TAU;

const MS: usize = 48;
const RATE: usize = 1000 * MS;

type Note = (usize, usize, f64);

fn radio(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 61, 855.), (74, 88, 1140.)],
        Cue::Mention => &[(0, 56, 960.), (75, 56, 960.), (150, 122, 1440.)],
        Cue::Join => &[(0, 87, 620.), (98, 112, 930.)],
        Cue::Leave => &[(0, 92, 760.), (101, 119, 570.)],
        Cue::Disconnect => &[(0, 84, 760.), (96, 84, 570.), (213, 174, 380.)],
        Cue::Mute => &[(0, 42, 680.), (46, 63, 510.)],
        Cue::Unmute => &[(0, 42, 510.), (46, 63, 680.)],
        Cue::Deafen => &[(0, 54, 660.), (65, 84, 330.)],
        Cue::Undeafen => &[(0, 54, 330.), (65, 84, 660.)],
        Cue::Incoming => &[
            (0, 124, 720.),
            (150, 124, 960.),
            (300, 181, 1080.),
            (780, 124, 720.),
            (930, 124, 960.),
            (1080, 181, 1080.),
        ],
        Cue::Outgoing => &[
            (0, 350, 425.),
            (0, 350, 510.),
            (800, 350, 425.),
            (800, 350, 510.),
        ],
    }
}

fn blip(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 214, 740.), (48, 220, 988.)],
        Cue::Mention => &[(0, 172, 740.), (67, 215, 1109.), (150, 260, 1319.)],
        Cue::Join => &[(0, 190, 370.), (74, 236, 622.)],
        Cue::Leave => &[(0, 175, 554.), (84, 251, 330.)],
        Cue::Disconnect => &[(0, 170, 494.), (108, 179, 370.), (238, 298, 247.)],
        Cue::Mute => &[(0, 139, 494.)],
        Cue::Unmute => &[(0, 142, 494.)],
        Cue::Deafen => &[(0, 167, 370.), (64, 143, 247.)],
        Cue::Undeafen => &[(0, 152, 247.), (64, 148, 370.)],
        Cue::Incoming => &[
            (0, 420, 294.),
            (62, 286, 740.),
            (180, 295, 880.),
            (450, 318, 659.),
            (720, 418, 370.),
            (782, 283, 554.),
            (900, 260, 740.),
            (1170, 367, 494.),
        ],
        Cue::Outgoing => &[
            (0, 525, 330.),
            (82, 473, 494.),
            (856, 510, 330.),
            (938, 473, 494.),
        ],
    }
}

fn messenger(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 244, 830.61), (89, 280, 1244.51)],
        Cue::Mention => &[(0, 241, 622.25), (73, 232, 1046.5), (144, 291, 1396.91)],
        Cue::Join => &[(0, 220, 466.16), (62, 254, 698.46), (131, 306, 880.)],
        Cue::Leave => &[(0, 228, 830.61), (112, 306, 523.25)],
        Cue::Disconnect => &[(0, 214, 698.46), (106, 220, 523.25), (244, 365, 349.23)],
        Cue::Mute => &[(0, 69, 698.46), (39, 90, 466.16)],
        Cue::Unmute => &[(0, 69, 466.16), (39, 90, 698.46)],
        Cue::Deafen => &[(0, 75, 523.25), (50, 101, 311.13)],
        Cue::Undeafen => &[(0, 75, 311.13), (50, 101, 523.25)],
        Cue::Incoming => &[
            (0, 340, 523.25),
            (124, 365, 880.),
            (248, 421, 1046.5),
            (496, 391, 783.99),
            (868, 350, 587.33),
            (992, 391, 698.46),
            (1116, 470, 880.),
            (1364, 516, 659.25),
        ],
        Cue::Outgoing => &[
            (0, 502, 349.23),
            (134, 468, 523.25),
            (900, 502, 349.23),
            (1034, 468, 523.25),
        ],
    }
}

fn wood(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 184, 587.33), (54, 310, 880.)],
        Cue::Mention => &[(0, 180, 659.25), (87, 247, 880.), (177, 359, 1174.66)],
        Cue::Join => &[(0, 177, 329.63), (96, 271, 493.88)],
        Cue::Leave => &[(0, 178, 440.), (119, 258, 293.66)],
        Cue::Disconnect => &[(0, 170, 493.88), (132, 187, 329.63), (293, 307, 220.)],
        Cue::Mute => &[(0, 86, 440.), (57, 113, 329.63)],
        Cue::Unmute => &[(0, 91, 329.63), (57, 113, 440.)],
        Cue::Deafen => &[(0, 107, 392.), (83, 138, 220.)],
        Cue::Undeafen => &[(0, 107, 220.), (83, 138, 392.)],
        Cue::Incoming => &[
            (0, 284, 392.),
            (147, 281, 493.88),
            (294, 562, 783.99),
            (735, 255, 329.63),
            (882, 298, 440.),
            (1029, 594, 659.25),
        ],
        Cue::Outgoing => &[
            (0, 399, 293.66),
            (184, 595, 440.),
            (968, 399, 293.66),
            (1152, 595, 440.),
        ],
    }
}

/// One-pole filters at two different cutoffs give the key and mallet a
/// repeatable, band-limited burst of noise.
#[derive(Default)]
struct Noise {
    seed: u32,
    low: f64,
    high: f64,
}

impl Noise {
    fn sample(&mut self) -> f64 {
        self.seed = self.seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let white = f64::from(self.seed as i32) / f64::from(i32::MAX);
        self.low += 0.31 * (white - self.low);
        self.high += 0.095 * (self.low - self.high);
        self.low - self.high
    }
}

/// The user packs use Houki for any cue they do not supply.
pub fn builtin_wave(pack: &SoundPack, cue: Cue, volume: i32) -> Vec<u8> {
    let notes = match pack {
        SoundPack::Radio => radio(cue),
        SoundPack::Blip => blip(cue),
        SoundPack::Messenger => messenger(cue),
        SoundPack::Wood => wood(cue),
        _ => return wave(cue, volume),
    };
    let end = notes.iter().map(|(at, len, _)| at + len).max().unwrap();
    let mut samples = vec![0.; end * MS];
    let mut noise = Noise::default();
    for &(at, len, hz) in notes {
        let note = &mut samples[at * MS..(at + len) * MS];
        for (i, sample) in note.iter_mut().enumerate() {
            let ms = i as f64 / MS as f64;
            let u = ms / len as f64;
            let p = TAU * hz * ms / 1000.;
            let release = (((len as f64 - ms) / 12.).min(1.)).powi(2);
            let value = match pack {
                SoundPack::Radio => {
                    let key = (-ms / 7.).exp() + 0.6 * ((ms - len as f64) / 8.).exp();
                    let reed = (p + 0.36 * (p * 2.01).sin()).sin() + 0.14 * (p * 2.).sin();
                    (ms / 5.).min(1.) * (1. - 0.32 * u) * reed
                        + 1.25 * key * (ms / 1.2).min(1.) * noise.sample()
                }
                SoundPack::Blip => {
                    // Integrate a linear glide. Ordinary notes settle quickly
                    // from just below pitch, the toggles sweep a wider range.
                    let phase = match cue {
                        Cue::Mute | Cue::Deafen => p * (1.25 - 0.33 * u),
                        Cue::Unmute | Cue::Undeafen => p * (0.74 + 0.33 * u),
                        _ => p - 0.15 * TAU * hz * 0.014 * (1. - (-ms / 14.).exp()),
                    };
                    let body = phase.sin() - 0.085 * (3. * phase).sin();
                    (ms / 11.).min(1.) * (-3.6 * u).exp() * body
                }
                SoundPack::Messenger => {
                    let strike = (-6. * u).exp();
                    let bell = (p + 0.85 * strike * (p * 2.74).sin()).sin();
                    let sparkle = 0.30 * (p * 2.004).sin() + 0.19 * strike * (p * 4.13).sin();
                    (ms / 4.).min(1.) * (-3. * u).exp() * (bell + sparkle)
                }
                SoundPack::Wood => {
                    let mallet = 0.50 * noise.sample() * (-ms / 4.).exp();
                    let modes = 0.22 * (p * 3.94).sin() + 0.09 * (p * 6.27).sin();
                    let bar = p.sin() + (-9. * u).exp() * modes;
                    let chime = if len >= 300 {
                        0.25 * (p * 2.006).sin() * (-2.2 * u).exp()
                    } else {
                        0.
                    };
                    (ms / 2.6).min(1.) * ((-3.8 * u).exp() * bar + chime + mallet)
                }
                _ => unreachable!(),
            };
            *sample += release * value;
        }
    }

    if *pack == SoundPack::Messenger {
        // Early reflections, each a little darker than the last.
        samples.resize((end + 89) * MS, 0.);
        for (delay, level) in [(23, 0.15), (49, 0.095), (89, 0.05)] {
            let mut reflected = 0.;
            for i in 0..end * MS {
                reflected += 0.22 * (samples[i] - reflected);
                samples[i + delay * MS] += reflected * level;
            }
        }
    }

    // Fade before removing the mean, including the noise at the edges.
    let last = samples.len() - 1;
    for (i, x) in samples.iter_mut().enumerate() {
        *x *= (i.min(last - i) as f64 / MS as f64).min(1.);
    }
    let target = match cue {
        Cue::Mute | Cue::Unmute | Cue::Deafen | Cue::Undeafen => 0.069,
        Cue::Mention => 0.086,
        Cue::Outgoing => 0.075,
        _ => 0.079,
    };
    // Match the active part, excluding gaps in the rings and quiet tails.
    let mut energy = 0.;
    let mut count = 0;
    for block in samples.chunks(10 * MS) {
        let sum = block.iter().map(|x| x * x).sum::<f64>();
        if sum > 0.0025 * block.len() as f64 {
            energy += sum;
            count += block.len();
        }
    }
    let gain = target * (count as f64 / energy).sqrt() * f64::from(volume.clamp(0, 100)) / 100.;
    let dc = samples.iter().sum::<f64>() / (samples.len() - MS - 1) as f64;
    mono_wave(
        RATE,
        samples.into_iter().enumerate().map(|(i, x)| {
            let fade = (i.min(last - i) as f64 / MS as f64).min(1.);
            ((x - dc * fade) * gain * 32767.) as i16
        }),
    )
}
