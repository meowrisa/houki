use aaacord_voice::cues::{Cue, SoundPack, builtin_wave};
use std::{fs, io, path::PathBuf};

fn main() -> io::Result<()> {
    let root = PathBuf::from(
        std::env::args_os()
            .nth(1)
            .expect("pass an output directory"),
    );
    for pack in SoundPack::BUILTINS {
        let dir = root.join(pack.label());
        fs::create_dir_all(&dir)?;
        for cue in Cue::ALL {
            fs::write(dir.join(cue.filename()), builtin_wave(&pack, cue, 100))?;
        }
    }
    Ok(())
}
