//! Original scores. Each note gives the start and duration in ms, then pitch in Hz.
use super::{Cue, SoundPack, mono_wave, wave};
use std::f64::consts::TAU;

const MS: usize = 48;
const RATE: usize = 1000 * MS;

type Note = (usize, usize, f64);

fn radio(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 95, 855.), (120, 136, 1140.)],
        Cue::Mention => &[(0, 87, 960.), (122, 87, 960.), (243, 189, 1440.)],
        Cue::Join => &[(0, 135, 620.), (159, 174, 930.)],
        Cue::Leave => &[(0, 143, 760.), (164, 184, 570.)],
        Cue::Disconnect => &[(0, 130, 760.), (156, 130, 570.), (345, 270, 380.)],
        Cue::Mute => &[(0, 65, 680.), (75, 98, 510.)],
        Cue::Unmute => &[(0, 65, 510.), (75, 98, 680.)],
        Cue::Deafen => &[(0, 84, 660.), (105, 130, 330.)],
        Cue::Undeafen => &[(0, 84, 330.), (105, 130, 660.)],
        Cue::Incoming => &[
            (0, 186, 720.),
            (225, 186, 960.),
            (450, 272, 1080.),
            (1170, 186, 720.),
            (1395, 186, 960.),
            (1620, 272, 1080.),
        ],
        Cue::Outgoing => &[
            (0, 525, 425.),
            (0, 525, 510.),
            (1200, 525, 425.),
            (1200, 525, 510.),
        ],
    }
}

fn blip(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 364, 740.), (70, 374, 988.)],
        Cue::Mention => &[(0, 292, 740.), (97, 366, 1109.), (218, 442, 1319.)],
        Cue::Join => &[(0, 323, 370.), (107, 401, 622.)],
        Cue::Leave => &[(0, 298, 554.), (122, 427, 330.)],
        Cue::Disconnect => &[(0, 289, 494.), (157, 304, 370.), (345, 507, 247.)],
        Cue::Mute => &[(0, 236, 494.)],
        Cue::Unmute => &[(0, 241, 494.)],
        Cue::Deafen => &[(0, 284, 370.), (93, 243, 247.)],
        Cue::Undeafen => &[(0, 258, 247.), (93, 252, 370.)],
        Cue::Incoming => &[
            (0, 693, 294.),
            (88, 472, 740.),
            (256, 487, 880.),
            (639, 525, 659.),
            (1022, 690, 370.),
            (1110, 467, 554.),
            (1278, 429, 740.),
            (1661, 606, 494.),
        ],
        Cue::Outgoing => &[
            (0, 866, 330.),
            (116, 780, 494.),
            (1216, 842, 330.),
            (1332, 780, 494.),
        ],
    }
}

fn messenger(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 390, 830.61), (125, 448, 1244.51)],
        Cue::Mention => &[(0, 386, 622.25), (102, 371, 1046.5), (202, 466, 1396.91)],
        Cue::Join => &[(0, 352, 466.16), (87, 406, 698.46), (183, 490, 880.)],
        Cue::Leave => &[(0, 365, 830.61), (157, 490, 523.25)],
        Cue::Disconnect => &[(0, 342, 698.46), (148, 352, 523.25), (342, 584, 349.23)],
        Cue::Mute => &[(0, 114, 698.46), (62, 160, 466.16)],
        Cue::Unmute => &[(0, 114, 466.16), (62, 160, 698.46)],
        Cue::Deafen => &[(0, 124, 523.25), (80, 176, 311.13)],
        Cue::Undeafen => &[(0, 124, 311.13), (80, 176, 523.25)],
        Cue::Incoming => &[
            (0, 493, 523.25),
            (164, 529, 880.),
            (327, 610, 1046.5),
            (655, 567, 783.99),
            (1146, 508, 587.33),
            (1309, 567, 698.46),
            (1473, 682, 880.),
            (1800, 748, 659.25),
        ],
        Cue::Outgoing => &[
            (0, 728, 349.23),
            (177, 679, 523.25),
            (1188, 728, 349.23),
            (1365, 679, 523.25),
        ],
    }
}

fn wood(cue: Cue) -> &'static [Note] {
    match cue {
        Cue::Ping => &[(0, 304, 587.33), (76, 512, 880.)],
        Cue::Mention => &[(0, 297, 659.25), (122, 408, 880.), (248, 592, 1174.66)],
        Cue::Join => &[(0, 292, 329.63), (134, 447, 493.88)],
        Cue::Leave => &[(0, 294, 440.), (167, 426, 293.66)],
        Cue::Disconnect => &[(0, 280, 493.88), (185, 309, 329.63), (410, 507, 220.)],
        Cue::Mute => &[(0, 142, 440.), (80, 186, 329.63)],
        Cue::Unmute => &[(0, 150, 329.63), (80, 186, 440.)],
        Cue::Deafen => &[(0, 177, 392.), (116, 228, 220.)],
        Cue::Undeafen => &[(0, 177, 220.), (116, 228, 392.)],
        Cue::Incoming => &[
            (0, 426, 392.),
            (194, 422, 493.88),
            (388, 843, 783.99),
            (970, 382, 329.63),
            (1164, 447, 440.),
            (1358, 891, 659.25),
        ],
        Cue::Outgoing => &[
            (0, 598, 293.66),
            (243, 892, 440.),
            (1278, 598, 293.66),
            (1521, 892, 440.),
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
