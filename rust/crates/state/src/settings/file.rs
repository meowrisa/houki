//! Reading, the multi-instance merge and atomic saving of `workspace.json`.

use super::{ServerGroup, Settings};
use aaacord_types::DEMO_ID;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const FILE_NAME: &str = "workspace.json";
/// .NET ticks (100 ns since year 1) at the Unix epoch.
const UNIX_EPOCH_TICKS: u128 = 621_355_968_000_000_000;

/// Windows keeps its existing profile. Linux never reads the legacy Windows profile.
#[cfg(not(target_os = "linux"))]
pub fn default_dir() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(|root| PathBuf::from(root).join("aaacord-rust-dev"))
}

#[cfg(target_os = "linux")]
pub fn default_dir() -> Option<PathBuf> {
    let absolute = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
    };
    absolute("XDG_CONFIG_HOME")
        .or_else(|| absolute("HOME").map(|home| home.join(".config")))
        .map(|config| config.join("houki"))
}

pub fn default_settings_path() -> Option<PathBuf> {
    default_dir().map(|dir| dir.join(FILE_NAME))
}

fn suffixed(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(suffix);
    PathBuf::from(name)
}

fn since_epoch() -> std::time::Duration {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
}

impl Settings {
    /// Parses and normalizes the stored JSON. A top-level `null` reads as the defaults.
    pub fn from_json(bytes: &[u8]) -> Result<Self, serde_json::Error> {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut settings: Settings =
            serde_json::from_slice::<Option<Settings>>(bytes)?.unwrap_or_default();
        settings.normalize();
        Ok(settings)
    }

    /// Reads a settings file. A missing file gives the defaults. Invalid JSON is moved to
    /// `<file>.invalid-<ticks>` and gives the defaults. Other I/O errors are returned, so a
    /// file that merely could not be read is never overwritten by mistake.
    pub fn read(path: &Path) -> io::Result<Self> {
        let bytes = match fs::read(path) {
            Ok(bytes) => bytes,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(Self::default()),
            Err(error) => return Err(error),
        };
        match Self::from_json(&bytes) {
            Ok(settings) => Ok(settings),
            Err(_) => {
                let ticks = UNIX_EPOCH_TICKS + since_epoch().as_nanos() / 100;
                fs::rename(path, suffixed(path, &format!(".invalid-{ticks}")))?;
                Ok(Self::default())
            }
        }
    }

    /// Folds account data owned by other running instances into this one.
    ///
    /// This instance's active account wins for its layout, tabs and server groups (an
    /// empty local `server_groups` entry is preserved when its key exists locally, so
    /// deleting all groups during this session is kept); every other account is taken
    /// from disk and its server groups are normalized.
    pub fn merge_from_disk(&mut self, path: &Path) {
        self.normalize_account_tabs();
        let owner = self.active_profile_id.clone().filter(|id| !id.is_empty());
        let active = owner
            .clone()
            .unwrap_or_else(|| self.last_account_id.clone());
        if let Some(owner) = owner
            && owner != DEMO_ID
            && self.fresh_account_id.as_deref() != Some(owner.as_str())
            && let Some(layout) = self.profiles.get(&owner)
        {
            let entry = super::AccountTabs {
                tabs: layout.tabs.clone(),
                current: layout.current.clone(),
                ..Default::default()
            };
            self.account_tabs.insert(owner, entry);
        }
        let Some(mut disk) = fs::read(path)
            .ok()
            .and_then(|bytes| Self::from_json(&bytes).ok())
        else {
            return;
        };
        disk.normalize_account_tabs();
        for (id, source) in disk.profiles {
            match self.profiles.get_mut(&id) {
                Some(_) if id == active => {}
                Some(existing) => existing.take_from(&source),
                None => {
                    self.profiles.insert(id, source);
                }
            }
        }
        let fresh = self.fresh_account_id.as_deref();
        for (id, source) in disk.account_tabs {
            if id == active && fresh != Some(id.as_str()) && self.account_tabs.contains_key(&id) {
                continue;
            }
            self.account_tabs.insert(id, source);
        }
        for (id, mut groups) in disk.server_groups {
            if id.trim().is_empty() {
                continue;
            }
            if id == active && self.server_groups.contains_key(&id) {
                continue;
            }
            ServerGroup::normalize_all(&mut groups);
            self.server_groups.insert(id, groups);
        }
        if self.last_account_id.is_empty() {
            self.last_account_id = disk.last_account_id;
        }
    }

    /// Merges with the file on disk, then replaces it atomically through a unique temporary file.
    pub fn save(&mut self, path: &Path) -> io::Result<()> {
        static SERIAL: AtomicU64 = AtomicU64::new(0);
        self.merge_from_disk(path);
        let bytes = serde_json::to_vec(self).map_err(io::Error::other)?;
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)?;
        }
        let serial = SERIAL.fetch_add(1, Ordering::Relaxed);
        let temp = suffixed(
            path,
            &format!(
                ".{}-{:x}-{serial}.tmp",
                std::process::id(),
                since_epoch().as_nanos()
            ),
        );
        let result = fs::File::create_new(&temp)
            .and_then(|mut file| file.write_all(&bytes))
            .and_then(|()| fs::rename(&temp, path));
        if result.is_err() {
            let _ = fs::remove_file(&temp);
        }
        result
    }
}
