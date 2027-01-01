//! Reading, the multi-instance merge and atomic saving of `workspace.json`.

use super::{ServerGroup, Settings};
use aaacord_types::DEMO_ID;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

const FILE_NAME: &str = "workspace.json";
/// .NET ticks (100 ns since year 1) at the Unix epoch.
const UNIX_EPOCH_TICKS: u128 = 621_355_968_000_000_000;

fn local_app_data() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// Windows keeps its existing profile. Linux never reads the legacy Windows profile.
#[cfg(not(target_os = "linux"))]
pub fn default_dir() -> Option<PathBuf> {
    local_app_data().map(|root| root.join("aaacord-rust-dev"))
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

/// The installed 0.10.0 client's settings file. Only a future, explicit import may use it;
/// nothing calls this yet.
pub fn legacy_settings_path() -> Option<PathBuf> {
    local_app_data().map(|root| root.join("RelayDiscord").join(FILE_NAME))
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

/// Counts of items imported from a legacy 0.10.0 `workspace.json` file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ImportReport {
    /// Number of account layouts present in the source file.
    pub profiles: usize,
    /// Number of non-empty saved account-tab entries present in the source file.
    pub account_tabs: usize,
    /// Total number of normalized [`ServerGroup`] entries across imported accounts.
    pub server_groups: usize,
    /// Number of normalized shortcuts copied from the source file.
    pub shortcuts: usize,
    /// Number of newly added unique emoji favorites merged from the source file.
    pub emoji_favorites: usize,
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

    /// Explicitly imports preferences and account data from a legacy 0.10.0 `workspace.json`.
    ///
    /// The source file is strictly read-only: it is never modified, renamed or deleted,
    /// even when it contains invalid JSON (which returns [`io::ErrorKind::InvalidData`]).
    /// Runtime fields (`active_profile_id`, `fresh_account_id`) are preserved.
    pub fn import_from(&mut self, source_path: &Path) -> io::Result<ImportReport> {
        let bytes = fs::read(source_path)?;
        let mut source = Self::from_json(&bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;

        // The legacy client has no Background setting. Keep a local wallpaper
        // when importing its palette, but honor a configured Rust add-on.
        if source.background == Default::default() {
            source.background = std::mem::take(&mut self.background);
        }
        // Nor does it have sound packs.
        if source.sound_pack == Default::default() {
            source.sound_pack = std::mem::take(&mut self.sound_pack);
        }
        let active_profile_id = self.active_profile_id.clone();
        let fresh_account_id = self.fresh_account_id.clone();
        let mut profiles = std::mem::take(&mut self.profiles);
        let mut account_tabs = std::mem::take(&mut self.account_tabs);
        let mut server_groups = std::mem::take(&mut self.server_groups);
        let mut emoji_favorites = std::mem::take(&mut self.emoji_favorites);
        let mut emoji_usage = std::mem::take(&mut self.emoji_usage);
        let mut gifs = self.gifs.take();
        let last_account_id = std::mem::take(&mut self.last_account_id);
        let mut extra = std::mem::take(&mut self.extra);

        let report_profiles = source.profiles.len();
        let report_account_tabs = source
            .account_tabs
            .keys()
            .filter(|id| !id.is_empty())
            .count();
        let report_server_groups = source.server_groups.values().map(Vec::len).sum();
        let report_shortcuts = source.shortcuts.len();

        let src_profiles = source.profiles;
        let src_account_tabs = source.account_tabs;
        let src_server_groups = source.server_groups;
        let src_emoji_favorites = source.emoji_favorites;
        let src_emoji_usage = source.emoji_usage;
        let src_gifs = source.gifs;
        let src_last_account_id = source.last_account_id;
        let src_extra = source.extra;

        // Copy user preferences (theme, palette, light, fonts, sizes, appearance,
        // messages, privacy, notifications, voice/audio options, sharing, shortcuts,
        // tray/window behavior, add-ons) from source while preserving runtime state.
        *self = Settings {
            profiles: Default::default(),
            account_tabs: Default::default(),
            server_groups: Default::default(),
            emoji_favorites: Default::default(),
            emoji_usage: Default::default(),
            gifs: None,
            last_account_id: String::new(),
            extra: Default::default(),
            active_profile_id,
            fresh_account_id,
            ..source
        };

        extra.extend(src_extra);
        self.extra = extra;

        for (id, layout) in src_profiles {
            match profiles.get_mut(&id) {
                Some(existing) => existing.take_from(&layout),
                None => {
                    profiles.insert(id, layout);
                }
            }
        }
        self.profiles = profiles;

        for (id, tabs) in src_account_tabs {
            if !id.is_empty() {
                account_tabs.insert(id, tabs);
            }
        }
        self.account_tabs = account_tabs;

        for (id, mut groups) in src_server_groups {
            if id.trim().is_empty() {
                continue;
            }
            ServerGroup::normalize_all(&mut groups);
            server_groups.insert(id, groups);
        }
        self.server_groups = server_groups;

        let mut seen_favorites: HashSet<String> = emoji_favorites.iter().cloned().collect();
        let before_favorites = emoji_favorites.len();
        for fav in src_emoji_favorites {
            if seen_favorites.insert(fav.clone()) {
                emoji_favorites.push(fav);
            }
        }
        let report_emoji_favorites = emoji_favorites.len() - before_favorites;
        self.emoji_favorites = emoji_favorites;

        for (emoji, count) in src_emoji_usage {
            let entry = emoji_usage.entry(emoji).or_insert(0);
            *entry = (*entry).max(count);
        }
        self.emoji_usage = emoji_usage;

        self.gifs = match (gifs.take(), src_gifs) {
            (None, src) => src,
            (Some(dst), None) => Some(dst),
            (Some(serde_json::Value::Object(mut dst)), Some(serde_json::Value::Object(src))) => {
                for (k, v) in src {
                    dst.entry(k).or_insert(v);
                }
                Some(serde_json::Value::Object(dst))
            }
            (Some(serde_json::Value::Array(mut dst)), Some(serde_json::Value::Array(src))) => {
                for item in src {
                    if !dst.contains(&item) {
                        dst.push(item);
                    }
                }
                Some(serde_json::Value::Array(dst))
            }
            (Some(dst), Some(_)) => Some(dst),
        };

        self.last_account_id = if !src_last_account_id.is_empty() {
            src_last_account_id
        } else {
            last_account_id
        };

        self.normalize();

        Ok(ImportReport {
            profiles: report_profiles,
            account_tabs: report_account_tabs,
            server_groups: report_server_groups,
            shortcuts: report_shortcuts,
            emoji_favorites: report_emoji_favorites,
        })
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
