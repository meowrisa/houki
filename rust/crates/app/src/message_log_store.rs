//! On-disk storage for the message logger's edits and deletions.
//!
//! Each account's entries live in one JSON file beside the settings file, newest first,
//! so switching accounts keeps them apart. Writes are atomic, and a missing or corrupt file
//! simply reads as empty.

use aaacord_state::settings::MessageLogRetention;
use serde::{Deserialize, Serialize};
use std::{
    fs, io,
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

/// Most entries kept while the log only lasts for the session.
pub const SESSION_LOG_CAP: usize = 200;
/// Most entries kept for each account when the log persists.
pub const PERSISTENT_LOG_CAP: usize = 2000;

/// One logged edit or deletion, kept in memory and on disk.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub struct LoggedMessageChange {
    pub account_id: String,
    /// Unix seconds (UTC).
    pub recorded_at: i64,
    #[serde(default)]
    pub room_id: Option<String>,
    #[serde(default)]
    pub message_id: Option<String>,
    #[serde(default)]
    pub previous_text: Option<String>,
    pub display: String,
}

/// The log file written next to the settings file.
pub fn log_path_beside(settings_path: &Path) -> PathBuf {
    settings_path.with_file_name("message_log.json")
}

/// Drops expired entries and enforces the cap for `retention`, assuming newest-first order.
/// Returns whether anything changed.
pub fn prune(
    entries: &mut Vec<LoggedMessageChange>,
    retention: MessageLogRetention,
    now_ts: i64,
) -> bool {
    let before = entries.len();
    if let Some(max_age) = retention.max_age_secs() {
        entries.retain(|entry| now_ts.saturating_sub(entry.recorded_at) <= max_age);
    }
    let cap = if retention.persists() {
        PERSISTENT_LOG_CAP
    } else {
        SESSION_LOG_CAP
    };
    if entries.len() > cap {
        entries.truncate(cap);
    }
    entries.len() != before
}

/// Reads every account's entries. A missing or unreadable file reads as empty.
pub fn load_all(path: &Path) -> Vec<LoggedMessageChange> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    serde_json::from_str(&text).unwrap_or_default()
}

/// Reads one account's entries and drops the ones `retention` no longer keeps.
pub fn load_for_account(
    path: &Path,
    account_id: &str,
    retention: MessageLogRetention,
    now_ts: i64,
) -> Vec<LoggedMessageChange> {
    let mut entries: Vec<_> = load_all(path)
        .into_iter()
        .filter(|entry| entry.account_id == account_id)
        .collect();
    prune(&mut entries, retention, now_ts);
    entries
}

/// Replaces one account's entries, keeping the other accounts' entries intact.
pub fn save_for_account(
    path: &Path,
    account_id: &str,
    account_entries: &[LoggedMessageChange],
    retention: MessageLogRetention,
    now_ts: i64,
) -> io::Result<()> {
    let mut mine: Vec<_> = account_entries
        .iter()
        .filter(|entry| entry.account_id == account_id)
        .cloned()
        .collect();
    prune(&mut mine, retention, now_ts);
    let others = load_all(path)
        .into_iter()
        .filter(|entry| entry.account_id != account_id);
    let all: Vec<_> = mine.into_iter().chain(others).collect();
    write_all(path, &all)
}

/// Removes one account's entries, deleting the file when no account has any left.
pub fn clear_account(path: &Path, account_id: &str) -> io::Result<()> {
    let mut entries = load_all(path);
    entries.retain(|entry| entry.account_id != account_id);
    write_all(path, &entries)
}

/// Deletes the log file, treating a missing file as success.
pub fn delete_file(path: &Path) -> io::Result<()> {
    match fs::remove_file(path) {
        Ok(()) => Ok(()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error),
    }
}

fn write_all(path: &Path, entries: &[LoggedMessageChange]) -> io::Result<()> {
    if entries.is_empty() {
        return delete_file(path);
    }
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let json = serde_json::to_string(entries)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    let temp = temp_path(path);
    let result = fs::write(&temp, json).and_then(|()| fs::rename(&temp, path));
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn temp_path(path: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("message_log.json");
    let suffix = NEXT.fetch_add(1, Ordering::Relaxed);
    path.with_file_name(format!(".{name}.{}.{suffix}.tmp", std::process::id()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new() -> Self {
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let dir = std::env::temp_dir().join(format!(
                "houki-message-log-test-{}-{id}",
                std::process::id()
            ));
            fs::create_dir_all(&dir).expect("temp test directory");
            Self(dir)
        }

        fn settings_path(&self) -> PathBuf {
            self.0.join("settings.json")
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn entry(account: &str, recorded_at: i64, text: &str) -> LoggedMessageChange {
        LoggedMessageChange {
            account_id: account.to_owned(),
            recorded_at,
            room_id: Some("room-1".into()),
            message_id: Some(format!("message-{text}")),
            previous_text: Some(text.to_owned()),
            display: format!("logged {text}"),
        }
    }

    #[test]
    fn prune_applies_age_windows() {
        let now = 1_700_000_000i64;
        let day = 86_400i64;
        let ages = [0, 2 * day, 4 * day, 8 * day, 40 * day];
        let entries = || -> Vec<LoggedMessageChange> {
            ages.iter()
                .enumerate()
                .map(|(index, age)| entry("acc", now - *age, &format!("m{index}")))
                .collect()
        };

        let mut days3 = entries();
        assert!(prune(&mut days3, MessageLogRetention::Days3, now));
        assert_eq!(
            days3.iter().map(|e| e.display.as_str()).collect::<Vec<_>>(),
            ["logged m0", "logged m1"]
        );
        assert!(!prune(&mut days3, MessageLogRetention::Days3, now));

        let mut days7 = entries();
        assert!(prune(&mut days7, MessageLogRetention::Days7, now));
        assert_eq!(days7.len(), 3);

        let mut month1 = entries();
        assert!(prune(&mut month1, MessageLogRetention::Month1, now));
        assert_eq!(month1.len(), 4);

        let mut never = entries();
        assert!(!prune(&mut never, MessageLogRetention::Never, now));
        assert_eq!(never.len(), 5);

        let mut on_close = entries();
        assert!(!prune(&mut on_close, MessageLogRetention::OnClose, now));
        assert_eq!(on_close.len(), 5);

        let mut future = vec![entry("acc", now + 60, "future")];
        assert!(!prune(&mut future, MessageLogRetention::Days3, now));
        assert_eq!(future.len(), 1);
    }

    #[test]
    fn prune_enforces_caps() {
        let now = 1_700_000_000i64;
        let many: Vec<_> = (0..PERSISTENT_LOG_CAP + 25)
            .map(|index| entry("acc", now - index as i64, &format!("m{index}")))
            .collect();

        let mut persistent = many.clone();
        assert!(prune(&mut persistent, MessageLogRetention::Never, now));
        assert_eq!(persistent.len(), PERSISTENT_LOG_CAP);
        assert_eq!(persistent[0].display, "logged m0");
        let last = format!("logged m{}", PERSISTENT_LOG_CAP - 1);
        assert_eq!(persistent[PERSISTENT_LOG_CAP - 1].display, last);

        let mut session = many;
        assert!(prune(&mut session, MessageLogRetention::OnClose, now));
        assert_eq!(session.len(), SESSION_LOG_CAP);
        assert_eq!(session[0].display, "logged m0");
    }

    #[test]
    fn roundtrip_and_corrupt_file() {
        let dir = TempDir::new();
        let path = log_path_beside(&dir.settings_path());
        assert_eq!(path, dir.0.join("message_log.json"));
        assert!(load_all(&path).is_empty());

        let now = 1_700_000_000i64;
        let items = vec![entry("acc", now, "first"), entry("acc", now - 10, "second")];
        save_for_account(&path, "acc", &items, MessageLogRetention::Days7, now).expect("save");
        assert_eq!(
            load_for_account(&path, "acc", MessageLogRetention::Days7, now),
            items
        );
        assert_eq!(load_all(&path).len(), 2);

        fs::write(&path, "{ not json").expect("write corrupt");
        assert!(load_all(&path).is_empty());
        assert!(load_for_account(&path, "acc", MessageLogRetention::Never, now).is_empty());

        save_for_account(&path, "acc", &[], MessageLogRetention::Days7, now)
            .expect("clear via save");
        assert!(!path.exists());
        delete_file(&path).expect("deleting a missing file succeeds");
    }

    #[test]
    fn accounts_are_isolated() {
        let dir = TempDir::new();
        let path = log_path_beside(&dir.settings_path());
        let now = 1_700_000_000i64;
        let a = vec![entry("a", now, "a1")];
        let b = vec![entry("b", now, "b1"), entry("b", now - 1, "b2")];
        save_for_account(&path, "a", &a, MessageLogRetention::Days7, now).expect("save a");
        save_for_account(&path, "b", &b, MessageLogRetention::Days7, now).expect("save b");
        assert_eq!(
            load_for_account(&path, "a", MessageLogRetention::Days7, now),
            a
        );
        assert_eq!(
            load_for_account(&path, "b", MessageLogRetention::Days7, now),
            b
        );

        let a2 = vec![entry("a", now + 1, "a2")];
        save_for_account(&path, "a", &a2, MessageLogRetention::Days7, now + 1).expect("update a");
        assert_eq!(
            load_for_account(&path, "a", MessageLogRetention::Days7, now + 1),
            a2
        );
        assert_eq!(
            load_for_account(&path, "b", MessageLogRetention::Days7, now + 1),
            b
        );

        clear_account(&path, "a").expect("clear a");
        assert!(load_for_account(&path, "a", MessageLogRetention::Days7, now + 1).is_empty());
        assert_eq!(
            load_for_account(&path, "b", MessageLogRetention::Days7, now + 1),
            b
        );

        clear_account(&path, "b").expect("clear b");
        assert!(!path.exists());
    }
}
