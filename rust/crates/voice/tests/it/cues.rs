//! Cue PCM, stored choices, WAV scaling and the preference matrix.

use aaacord_voice::cues::{
    Clip, Cue, CueSettings, NONE, WaveError, choice_label, choices, choose, normalize_choice,
    parse_wave, resolve, scale_wave, silenced, wave,
};

fn sample(wav: &[u8], index: usize) -> i16 {
    i16::from_le_bytes([wav[44 + index * 2], wav[45 + index * 2]])
}

fn peak(wav: &[u8]) -> i32 {
    (0..(wav.len() - 44) / 2)
        .map(|i| i32::from(sample(wav, i)).abs())
        .max()
        .unwrap()
}

#[test]
fn every_cue_is_a_distinct_sound() {
    let waves: Vec<_> = Cue::ALL.iter().map(|&c| wave(c, 100)).collect();
    for (i, bytes) in waves.iter().enumerate() {
        assert_eq!(&bytes[..4], b"RIFF");
        let data = u32::from_le_bytes(bytes[40..44].try_into().unwrap());
        assert_eq!(data as usize, bytes.len() - 44);
        assert!(bytes[44..].iter().any(|&b| b != 0));
        assert!(!waves[..i].contains(bytes), "{:?}", Cue::ALL[i]);
    }
}

#[test]
fn choices_normalize() {
    assert_eq!(normalize_choice(""), "");
    assert_eq!(normalize_choice("  "), "");
    assert_eq!(normalize_choice("None"), NONE);
    assert_eq!(normalize_choice("Ping"), "cue:Ping");
    assert_eq!(normalize_choice("CUE:mention"), "cue:Mention");
    assert_eq!(normalize_choice("cue:Disconnect"), "cue:Disconnect");
    assert_eq!(normalize_choice(r"C:\sounds\a.WAV"), r"C:\sounds\a.WAV");
    for bad in [
        "a.mp3",
        "bad\u{1}.wav",
        "a|b.wav",
        r"\\server\share\a.wav",
        "//server/a.wav",
        "wav",
    ] {
        assert_eq!(normalize_choice(bad), "", "{bad:?}");
    }
    assert_eq!(normalize_choice(&format!("{}.wav", "a".repeat(257))), "");
    assert_eq!(choice_label(r"C:\sounds\a.wav"), "Custom: a.wav");
    assert_eq!(choice_label(""), "From sound pack");
    assert_eq!(choice_label("cue:Incoming"), "Incoming call");
    assert_eq!(choices("").len(), 13);
    let custom = choices(r"C:\sounds\a.wav");
    assert_eq!(custom.len(), 14);
    assert_eq!(custom[13].0, r"C:\sounds\a.wav");
}

#[test]
fn volume_scales_generated_and_custom_waves() {
    let full = wave(Cue::Ping, 100);
    let half = wave(Cue::Ping, 50);
    assert!(peak(&full) > 1000);
    assert!((peak(&half) - peak(&full) / 2).abs() <= 2);
    assert!(wave(Cue::Ping, 0)[44..].iter().all(|&b| b == 0));
    assert_eq!(wave(Cue::Ping, 900), full);

    let scaled = scale_wave(&full, 50);
    assert_eq!(scaled.len(), full.len());
    for i in 0..(full.len() - 44) / 2 {
        let want = (f64::from(sample(&full, i)) * 0.5).round() as i16;
        assert!((sample(&scaled, i) - want).abs() <= 1);
    }
    assert_eq!(&*scale_wave(&full, 100), &full[..]);
    assert_eq!(&*scale_wave(&[1, 2, 3], 50), [1, 2, 3]);
    // An oversized chunk length is clamped, leaving nothing to scale.
    let mut malformed = full.clone();
    malformed[16..20].copy_from_slice(&i32::MAX.to_le_bytes());
    assert_eq!(&*scale_wave(&malformed, 50), &malformed[..]);

    for (format, bits, data, expected) in [
        (1u16, 8u16, vec![228u8, 28], vec![178u8, 78]),
        (
            1,
            24,
            vec![0, 0, 100, 0, 0, 0x9c],
            vec![0, 0, 50, 0, 0, 0xce],
        ),
        (
            1,
            32,
            (-800_000i32).to_le_bytes().to_vec(),
            (-400_000i32).to_le_bytes().to_vec(),
        ),
        (
            3,
            32,
            0.5f32.to_le_bytes().to_vec(),
            0.25f32.to_le_bytes().to_vec(),
        ),
    ] {
        let file = custom(format, bits, 1, 48_000, &data);
        assert_eq!(scale_wave(&file, 50)[44..], expected[..]);
    }
}

fn custom(format: u16, bits: u16, channels: u16, rate: u32, data: &[u8]) -> Vec<u8> {
    let mut file = wave(Cue::Ping, 100)[..44].to_vec();
    file[20..22].copy_from_slice(&format.to_le_bytes());
    file[22..24].copy_from_slice(&channels.to_le_bytes());
    file[24..28].copy_from_slice(&rate.to_le_bytes());
    file[34..36].copy_from_slice(&bits.to_le_bytes());
    file[40..44].copy_from_slice(&(data.len() as u32).to_le_bytes());
    file.extend_from_slice(data);
    file
}

#[test]
fn waves_parse_and_play_at_the_render_rate() {
    let pcm = parse_wave(&wave(Cue::Join, 100)).unwrap();
    assert_eq!((pcm.rate, pcm.channels), (24_000, 1));
    let render = pcm.to_render();
    assert_eq!(render.len(), pcm.samples.len() * 4);
    assert_eq!(render[0], render[1]);

    let stereo = custom(1, 16, 2, 48_000, &[1, 0, 2, 0, 3, 0, 4, 0]);
    assert_eq!(parse_wave(&stereo).unwrap().to_render(), [1, 2, 3, 4]);
    for bad in [
        custom(1, 16, 0, 48_000, &[0; 4]),
        custom(1, 16, 1, 4_000, &[0; 4]),
        custom(2, 4, 1, 48_000, &[0; 4]),
        custom(1, 16, 2, 48_000, &[0; 2]),
        vec![0; 100],
    ] {
        assert_eq!(parse_wave(&bad), Err(WaveError));
    }

    let mut clip = Clip::from_wave(&stereo).unwrap();
    let mut out = [9i16; 3];
    assert!(clip.fill(&mut out));
    assert_eq!(out, [1, 2, 3]);
    assert!(!clip.fill(&mut out));
    assert_eq!(out, [4, 0, 0]);
}

#[test]
fn preference_matrix() {
    let custom = r"C:\sounds\join.wav";
    let mut settings = CueSettings {
        join_sound: custom.into(),
        ping_sound: "Ping".into(),
        mention_sound: "Mention".into(),
        call_sound: "none".into(),
        disconnect_sound: "cue:Disconnect".into(),
        ..CueSettings::default()
    };
    let play = |settings: &CueSettings, cue| choose(cue, false, settings).map(|s| (s.cue, s.file));
    let builtin = |c| Some((c, None));
    assert_eq!(
        play(&settings, Cue::Join),
        Some((Cue::Join, Some(custom.into())))
    );
    assert_eq!(play(&settings, Cue::Ping), builtin(Cue::Ping));
    assert_eq!(play(&settings, Cue::Mention), builtin(Cue::Mention));
    assert_eq!(play(&settings, Cue::Incoming), None, "none stays silent");
    assert_eq!(play(&settings, Cue::Disconnect), builtin(Cue::Disconnect));
    assert_eq!(play(&settings, Cue::Mute), builtin(Cue::Mute));

    settings.join_enabled = false;
    assert_eq!(play(&settings, Cue::Join), None);
    settings.ping_enabled = false;
    assert_eq!(play(&settings, Cue::Ping), None);
    settings.mention_enabled = false;
    assert_eq!(play(&settings, Cue::Mention), None);
    settings.call_sound = String::new();
    assert_eq!(play(&settings, Cue::Outgoing), builtin(Cue::Outgoing));
    settings.call_enabled = false;
    assert_eq!(play(&settings, Cue::Incoming), None);
    settings.disconnect_sounds = false;
    assert_eq!(play(&settings, Cue::Disconnect), None);
    assert_eq!(choose(Cue::Leave, true, &settings), None);
    assert_eq!(play(&settings, Cue::Leave), builtin(Cue::Leave));

    let mut settings = CueSettings::default();
    assert_eq!(
        choose(Cue::Leave, true, &settings).unwrap().cue,
        Cue::Disconnect
    );
    settings.notify_sound = false;
    assert_eq!(play(&settings, Cue::Ping), None);
    assert!(play(&settings, Cue::Join).is_some());
    settings.notify_sound = true;
    settings.message_pings = false;
    assert_eq!(play(&settings, Cue::Mention), None);
    settings.message_pings = true;
    settings.voice_sounds = false;
    for cue in [
        Cue::Join,
        Cue::Leave,
        Cue::Mute,
        Cue::Deafen,
        Cue::Disconnect,
    ] {
        assert_eq!(play(&settings, cue), None);
    }
    settings.ring_sounds = false;
    assert_eq!(play(&settings, Cue::Incoming), None);
    settings.notify_none = true;
    assert_eq!(play(&settings, Cue::Ping), None);

    let mut settings = CueSettings {
        sound_volume: 40,
        ..CueSettings::default()
    };
    assert_eq!(choose(Cue::Ping, false, &settings).unwrap().volume, 40);
    settings.sound_volume = 150;
    assert_eq!(choose(Cue::Ping, false, &settings).unwrap().volume, 100);
    settings.sound_volume = -5;
    assert_eq!(choose(Cue::Ping, false, &settings), None);
}

#[test]
fn dnd_and_deafen_matrix() {
    let settings = CueSettings::default();
    for cue in Cue::ALL {
        let toggle = matches!(cue, Cue::Deafen | Cue::Undeafen);
        let notification = matches!(
            cue,
            Cue::Ping | Cue::Mention | Cue::Incoming | Cue::Outgoing
        );
        assert!(!silenced(cue, false, false));
        assert_eq!(silenced(cue, true, false), notification, "{cue:?}");
        assert_eq!(silenced(cue, false, true), !toggle, "{cue:?}");
        assert_eq!(
            resolve(cue, false, true, false, &settings).is_none(),
            notification
        );
    }
}

#[test]
fn mute_sounds_have_their_own_switch_under_the_voice_master() {
    let toggles = [Cue::Mute, Cue::Unmute, Cue::Deafen, Cue::Undeafen];
    let mut settings = CueSettings {
        mute_enabled: false,
        ..CueSettings::default()
    };
    for cue in toggles {
        assert_eq!(choose(cue, false, &settings), None);
    }
    assert!(choose(Cue::Join, false, &settings).is_some());
    settings.mute_enabled = true;
    settings.voice_sounds = false;
    for cue in toggles {
        assert_eq!(choose(cue, false, &settings), None);
    }
}

#[test]
fn pack_levels_duration_and_identity() {
    use aaacord_voice::cues::{SoundPack, builtin_wave};
    use sha2::{Digest, Sha256};

    let mut hashes = std::collections::HashSet::new();
    let mut original = Sha256::new();
    for pack in SoundPack::BUILTINS {
        let mut ping = 0.;
        for cue in Cue::ALL {
            let bytes = builtin_wave(&pack, cue, 100);
            assert_eq!(bytes, builtin_wave(&pack, cue, 100));
            assert!(hashes.insert(Sha256::digest(&bytes)), "{pack:?} {cue:?}");
            let pcm = parse_wave(&bytes).unwrap();
            let houki = pack == SoundPack::Houki;
            if houki {
                original.update(&bytes);
            }
            assert_eq!(pcm.rate, if houki { 24000 } else { 48000 });
            assert_eq!(pcm.channels, 1);
            let samples = pcm.samples;
            let ms = samples.len() * 1000 / pcm.rate as usize;
            let range = match cue {
                Cue::Incoming | Cue::Outgoing if houki => 850..=2500,
                Cue::Incoming | Cue::Outgoing => 1000..=2500,
                Cue::Mute | Cue::Unmute | Cue::Deafen | Cue::Undeafen => 70..=250,
                Cue::Ping | Cue::Mention => 100..=600,
                _ => 100..=800,
            };
            assert!(range.contains(&ms), "{pack:?} {cue:?}: {ms}");
            assert_eq!((samples[0], samples[samples.len() - 1]), (0, 0));
            assert!(peak(&bytes) < 16000);
            assert!((peak(&builtin_wave(&pack, cue, 50)) * 2 - peak(&bytes)).abs() <= 2);
            let mean = samples.iter().map(|&s| f64::from(s)).sum::<f64>() / samples.len() as f64;
            assert!(mean.abs() < 1., "{pack:?} {cue:?}: {mean}");
            let active: Vec<_> = samples
                .chunks(pcm.rate as usize / 100)
                .map(|block| {
                    block
                        .iter()
                        .map(|&s| (f64::from(s) / 32768.).powi(2))
                        .sum::<f64>()
                        / block.len() as f64
                })
                .filter(|&energy| energy > 0.0001)
                .collect();
            let rms = (active.iter().sum::<f64>() / active.len() as f64).sqrt();
            assert!((0.060..0.110).contains(&rms), "{pack:?} {cue:?}: {rms}");
            match cue {
                Cue::Ping => ping = rms,
                Cue::Mention => assert!(rms > ping),
                _ => {}
            }
        }
    }
    // All eleven full-volume WAVs, in Cue::ALL order, before packs were added.
    assert_eq!(
        original.finalize().as_slice(),
        &[
            0x58, 0xf8, 0x9d, 0x47, 0xb0, 0x19, 0xc4, 0x63, 0x67, 0xd7, 0x68, 0x48, 0x66, 0x25,
            0xa2, 0x7d, 0xd4, 0x4c, 0x0b, 0x2e, 0x27, 0x30, 0xe1, 0xc5, 0xce, 0x7b, 0xf5, 0xb0,
            0xce, 0x5c, 0xa3, 0x07
        ]
    );
}

#[test]
fn folder_packs_overrides_and_fallbacks() {
    use aaacord_voice::cues::{SoundPack, builtin_wave, user_packs};
    use std::fs;
    let temp = std::env::temp_dir().join(format!("houki-cues-{}", std::process::id()));
    let root = temp.join("sounds");
    let folder = root.join("Radio");
    fs::create_dir_all(&folder).unwrap();
    let pack = SoundPack::Folder("Radio".into());
    let mut s = CueSettings {
        sound_volume: 63,
        pack: pack.clone(),
        sounds_dir: Some(root.clone()),
        ..Default::default()
    };
    let play = |s: &CueSettings, cue| choose(cue, false, s).unwrap().wav();
    fs::write(root.join("ignored.mp3"), b"").unwrap();
    assert_eq!(user_packs(&root), std::slice::from_ref(&pack));
    let file = wave(Cue::Undeafen, 100);
    let scaled = scale_wave(&file, 63).into_owned();
    fs::write(root.join("Ping.WaV"), &file).unwrap();
    assert_eq!(user_packs(&root), [SoundPack::Local, pack.clone()]);
    s.pack = SoundPack::Local;
    assert_eq!(play(&s, Cue::Ping), scaled);
    s.pack = pack.clone();
    for (cue, alternate) in [
        (Cue::Mention, "pING.WaV"),
        (Cue::Outgoing, "INCOMING.wav"),
        (Cue::Disconnect, "Leave.wav"),
        (Cue::Deafen, "mute.wav"),
        (Cue::Undeafen, "unmute.wav"),
    ] {
        let primary = folder.join(cue.filename());
        let backup = folder.join(alternate);
        assert_eq!(play(&s, cue), wave(cue, 63));
        fs::write(&backup, &file).unwrap();
        assert_eq!(play(&s, cue), scaled);
        fs::write(&primary, b"RIFF").unwrap();
        assert_eq!(play(&s, cue), scaled);
        let other = wave(Cue::Join, 100);
        fs::write(&primary, &other).unwrap();
        assert_eq!(play(&s, cue), scale_wave(&other, 63).as_ref());
        fs::File::options()
            .write(true)
            .open(&primary)
            .unwrap()
            .set_len(32 * 1024 * 1024 + 1)
            .unwrap();
        assert_eq!(play(&s, cue), scaled);
        fs::write(&backup, b"broken").unwrap();
        assert_eq!(play(&s, cue), wave(cue, 63));
        fs::remove_file(primary).unwrap();
        fs::remove_file(backup).unwrap();
    }
    fs::write(folder.join("join.WAV"), &file).unwrap();
    s.ping_sound = "cue:Join".into();
    assert_eq!(play(&s, Cue::Ping), scaled);
    s.ping_sound = "none".into();
    assert!(s.preview(Cue::Ping).is_none());
    let custom = temp.join("custom.wav");
    s.join_sound = custom.to_str().unwrap().into();
    assert_eq!(play(&s, Cue::Join), scaled);
    fs::write(&custom, b"broken").unwrap();
    assert_eq!(play(&s, Cue::Join), scaled);
    let other = wave(Cue::Leave, 100);
    fs::write(&custom, &other).unwrap();
    assert_eq!(play(&s, Cue::Join), scale_wave(&other, 63).as_ref());
    fs::remove_file(custom).unwrap();
    fs::remove_dir_all(&folder).unwrap();
    assert_eq!(play(&s, Cue::Join), wave(Cue::Join, 63));
    s.pack = SoundPack::Blip;
    assert_eq!(play(&s, Cue::Join), builtin_wave(&s.pack, Cue::Join, 63));
    s.disconnect_sound = s.join_sound.clone();
    assert_eq!(
        choose(Cue::Leave, true, &s).unwrap().wav(),
        builtin_wave(&s.pack, Cue::Disconnect, 63)
    );
    fs::write(temp.join("join.wav"), &file).unwrap();
    s.pack = SoundPack::Folder("..".into());
    assert_eq!(play(&s, Cue::Join), wave(Cue::Join, 63));
    // Two dots inside a name are not a way out of the folder.
    let dotted = root.join("Wait.. what");
    fs::create_dir(&dotted).unwrap();
    let listed = SoundPack::folder("Wait.. what").unwrap();
    assert_eq!(user_packs(&root), [SoundPack::Local, listed.clone()]);
    fs::write(dotted.join("join.wav"), &file).unwrap();
    s.pack = listed;
    s.join_sound.clear();
    assert_eq!(play(&s, Cue::Join), scaled);
    fs::remove_dir_all(temp).unwrap();
}

#[cfg(unix)]
#[test]
fn linked_folders_and_files_play_but_pipes_and_devices_are_not_opened() {
    use aaacord_voice::cues::{SoundPack, user_packs};
    use std::{fs, os::unix::fs::symlink};
    let temp = std::env::temp_dir().join(format!("houki-cue-links-{}", std::process::id()));
    let (root, elsewhere) = (temp.join("sounds"), temp.join("elsewhere"));
    fs::create_dir_all(&root).unwrap();
    fs::create_dir_all(&elsewhere).unwrap();
    let file = wave(Cue::Undeafen, 100);
    fs::write(elsewhere.join("real.wav"), &file).unwrap();
    symlink(elsewhere.join("real.wav"), elsewhere.join("join.wav")).unwrap();
    symlink(&elsewhere, root.join("Linked")).unwrap();
    symlink(elsewhere.join("real.wav"), root.join("leave.wav")).unwrap();
    symlink(temp.join("gone"), root.join("Broken")).unwrap();
    let linked = SoundPack::Folder("Linked".into());
    assert_eq!(user_packs(&root), [SoundPack::Local, linked.clone()]);
    let mut s = CueSettings {
        pack: linked,
        sounds_dir: Some(root.clone()),
        ..Default::default()
    };
    let play = |s: &CueSettings, cue| choose(cue, false, s).unwrap().wav();
    assert_eq!(play(&s, Cue::Join), file);
    s.pack = SoundPack::Local;
    assert_eq!(play(&s, Cue::Leave), file);

    // A pipe nobody writes to, and a device without an end.
    let pipe = root.join("ping.wav");
    assert!(
        std::process::Command::new("mkfifo")
            .arg(&pipe)
            .status()
            .unwrap()
            .success()
    );
    symlink("/dev/zero", root.join("mute.wav")).unwrap();
    symlink(&pipe, root.join("unmute.wav")).unwrap();
    let (done, finished) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        for cue in [Cue::Ping, Cue::Mute, Cue::Unmute] {
            assert_eq!(play(&s, cue), wave(cue, 100), "{cue:?}");
        }
        s.ping_sound = pipe.to_str().unwrap().into();
        assert_eq!(play(&s, Cue::Ping), wave(Cue::Ping, 100));
        done.send(()).unwrap();
    });
    finished
        .recv_timeout(std::time::Duration::from_secs(20))
        .expect("a pipe or device was opened");
    fs::remove_dir_all(temp).unwrap();
}

#[test]
fn a_capped_clip_is_cut_before_it_is_resampled() {
    use std::time::Duration;
    // Two seconds of the Join chime's format, at its 24 kHz.
    let mut file = wave(Cue::Join, 100);
    let data = 2 * 24_000 * 2;
    file.truncate(44);
    file[4..8].copy_from_slice(&(36 + data as u32).to_le_bytes());
    file[40..44].copy_from_slice(&(data as u32).to_le_bytes());
    file.resize(44 + data, 1);
    let whole = Clip::from_wave(&file).unwrap();
    assert_eq!(whole.duration(), Duration::from_secs(2));
    let cut = Clip::from_wave_capped(&file, Duration::from_millis(500)).unwrap();
    assert_eq!(cut.duration(), Duration::from_millis(500));
    let mut out = vec![0; 96_000];
    assert!(!cut.clone().fill(&mut out));
    assert_eq!(out.iter().filter(|&&s| s != 0).count(), 48_000);
    let long = Clip::from_wave_capped(&file, Duration::from_secs(9)).unwrap();
    assert_eq!(long.duration(), whole.duration());
}
