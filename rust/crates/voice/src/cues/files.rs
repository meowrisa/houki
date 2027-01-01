//! Folder discovery and playback both run off the UI thread. Resolve names
//! afresh on each play so replacing a WAV takes effect immediately. Symlinks
//! and junctions are followed, both for pack folders and for the files in them.

use super::{Cue, MAX_DATA, Sound, SoundPack, builtin_wave, readable, scale_wave};
use std::{fs, io::Read, path::Path};

pub fn user_packs(root: &Path) -> Vec<SoundPack> {
    let mut folders = Vec::new();
    let mut local = false;
    let Ok(entries) = fs::read_dir(root) else {
        return folders;
    };
    for entry in entries.flatten() {
        let (Ok(meta), Ok(name)) = (fs::metadata(entry.path()), entry.file_name().into_string())
        else {
            continue;
        };
        if meta.is_dir()
            && let Some(pack) = SoundPack::folder(&name)
        {
            folders.push(pack);
        } else if meta.is_file()
            && Path::new(&name)
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        {
            local = true;
        }
    }
    folders.sort_by_cached_key(|pack| pack.label().to_lowercase());
    if local {
        folders.insert(0, SoundPack::Local);
    }
    folders
}

fn load(path: &Path, volume: i32) -> Option<Vec<u8>> {
    // Looked at before opening: a link may lead to a pipe or device that never ends.
    let meta = path.metadata().ok()?;
    if !meta.is_file() || meta.len() > MAX_DATA as u64 {
        return None;
    }
    let mut data = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_DATA as u64 + 1)
        .read_to_end(&mut data)
        .ok()?;
    if data.len() > MAX_DATA {
        return None;
    }
    readable(&data).ok()?;
    if volume == 100 {
        Some(data)
    } else {
        Some(scale_wave(&data, volume).into_owned())
    }
}

impl Cue {
    fn alternate(self) -> Option<Self> {
        Some(match self {
            Self::Mention => Self::Ping,
            Self::Disconnect => Self::Leave,
            Self::Outgoing => Self::Incoming,
            Self::Deafen => Self::Mute,
            Self::Undeafen => Self::Unmute,
            _ => return None,
        })
    }
}

impl Sound {
    /// Reads at most 32 MiB per candidate. An unreadable override falls
    /// through to the pack, then to the original Houki cue.
    pub fn wav(&self) -> Vec<u8> {
        let volume = i32::from(self.volume);
        self.file
            .as_deref()
            .and_then(|path| load(Path::new(path), volume))
            .or_else(|| self.folder_wave(volume))
            .unwrap_or_else(|| builtin_wave(&self.pack, self.cue, volume))
    }

    fn folder_wave(&self, volume: i32) -> Option<Vec<u8>> {
        let root = self.sounds_dir.as_deref()?;
        // Only descend into directories returned by the filesystem. Never
        // append a settings string to the path.
        let dir = match &self.pack {
            SoundPack::Local => root.to_owned(),
            SoundPack::Folder(name) => fs::read_dir(root)
                .ok()?
                .flatten()
                .find(|e| {
                    e.file_name() == name.as_str()
                        && fs::metadata(e.path()).is_ok_and(|m| m.is_dir())
                })?
                .path(),
            _ => return None,
        };
        let primary = self.cue.filename();
        let alternate = self.cue.alternate().map(Cue::filename);
        let mut fallback = None;
        for entry in fs::read_dir(dir).ok()?.flatten() {
            let name = entry.file_name();
            if name.eq_ignore_ascii_case(&primary) {
                if let Some(wav) = load(&entry.path(), volume) {
                    return Some(wav);
                }
            } else if alternate
                .as_ref()
                .is_some_and(|a| name.eq_ignore_ascii_case(a))
                && fs::metadata(entry.path()).is_ok_and(|m| m.is_file())
            {
                fallback = Some(entry.path());
            }
        }
        load(&fallback?, volume)
    }
}
