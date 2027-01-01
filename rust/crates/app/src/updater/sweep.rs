//! Clears what interrupted updates left behind.
use super::{
    InstallKind,
    apply::{BACKUP_PREFIX, DONE, PREFIX, discard_backup},
    verify::verify_payload,
};
use std::{
    fs,
    path::Path,
    time::{Duration, SystemTime},
};
use uuid::Uuid;

/// Anything younger may belong to an update still running.
const AGE: Duration = Duration::from_secs(24 * 60 * 60);

/// Blocking and best effort.
pub(crate) fn sweep(kind: &InstallKind) {
    let now = SystemTime::now();
    match kind {
        InstallKind::WindowsInstaller { install_dir }
        | InstallKind::WindowsPortable { install_dir } => {
            sweep_beside(install_dir, now);
            sweep_temp(&std::env::temp_dir(), now);
        }
        InstallKind::LinuxAppImage { appimage_path } => {
            if let Some(parent) = appimage_path.parent() {
                sweep_beside(parent, now);
            }
        }
        _ => {}
    }
}

fn is_id(text: &str) -> bool {
    text.len() == 36 && Uuid::try_parse(text).is_ok()
}

/// Old entries of `dir` with their names. Links are never listed, so never followed.
fn old_entries(
    dir: &Path,
    now: SystemTime,
) -> impl Iterator<Item = (String, fs::FileType, fs::DirEntry)> {
    fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(move |entry| {
            let name = entry.file_name().into_string().ok()?;
            // Neither call follows a link.
            let meta = entry.metadata().ok()?;
            let old = now
                .duration_since(meta.modified().ok()?)
                .is_ok_and(|age| age > AGE);
            (old && !meta.file_type().is_symlink()).then(|| (name, meta.file_type(), entry))
        })
}

pub(super) fn sweep_beside(dir: &Path, now: SystemTime) {
    for (name, kind, entry) in old_entries(dir, now) {
        if let Some(rest) = name.strip_prefix(PREFIX) {
            if kind.is_dir() && is_id(rest) {
                let _ = fs::remove_dir_all(entry.path());
            } else if kind.is_file()
                && rest
                    .strip_suffix(".AppImage.part")
                    .or_else(|| rest.strip_suffix(".probe"))
                    .is_some_and(is_id)
            {
                let _ = fs::remove_file(entry.path());
            }
        } else if kind.is_dir() && name.strip_prefix(BACKUP_PREFIX).is_some_and(is_id)
            // An unfinished swap or restore leaves no marker: those files may be the only copy.
            && verify_payload(dir).is_ok()
        {
            let backup = entry.path();
            if backup.join(DONE).is_file() {
                discard_backup(&backup);
            } else {
                // Succeeds only when empty.
                let _ = fs::remove_dir(backup);
            }
        }
    }
}

/// The folders downloaded setups ran from.
pub(super) fn sweep_temp(dir: &Path, now: SystemTime) {
    for (name, kind, entry) in old_entries(dir, now) {
        if kind.is_dir() && name.strip_prefix("houki-update-").is_some_and(is_id) {
            let _ = fs::remove_dir_all(entry.path());
        }
    }
}
