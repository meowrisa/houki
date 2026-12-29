#![allow(dead_code)]

use aaacord_state::settings::Settings;
use aaacord_state::sidebar::{self, Row, RowKind, SidebarInput};
use aaacord_state::{Workspace, sample};
use chrono::{DateTime, TimeZone, Utc};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};

/// A temporary directory removed on drop. Tests never touch real application data.
pub struct Temp(PathBuf);

impl Temp {
    pub fn new() -> Self {
        static SERIAL: AtomicU32 = AtomicU32::new(0);
        let dir = std::env::temp_dir().join(format!(
            "aaacord-state-test-{}-{}",
            std::process::id(),
            SERIAL.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        Self(dir)
    }

    pub fn path(&self) -> &Path {
        &self.0
    }

    pub fn file(&self, name: &str) -> PathBuf {
        self.0.join(name)
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

pub fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 28, 12, 0, 0).unwrap()
}

/// The restored demo with its settings.
pub fn demo() -> (Workspace, Settings) {
    let mut settings = Settings::default();
    let mut space = sample::create(settings.profile_mut("demo"), now());
    space.restore(true, settings.profile_mut("demo"));
    (space, settings)
}

pub fn rows(space: &Workspace, settings: &Settings) -> Vec<Row> {
    sidebar::rows(&SidebarInput::new(space, settings))
}

pub fn search(space: &Workspace, settings: &Settings, query: &str) -> Vec<Row> {
    sidebar::rows(&SidebarInput {
        query,
        ..SidebarInput::new(space, settings)
    })
}

pub fn index(rows: &[Row], id: &str) -> usize {
    rows.iter()
        .position(|r| &*r.id == id && !matches!(r.kind, RowKind::Participant { .. }))
        .unwrap_or_else(|| panic!("no row {id}"))
}

pub fn row<'a>(rows: &'a [Row], id: &str) -> &'a Row {
    &rows[index(rows, id)]
}

pub fn has(rows: &[Row], id: &str) -> bool {
    rows.iter().any(|r| &*r.id == id)
}

pub fn has_label(rows: &[Row], label: &str) -> bool {
    rows.iter().any(|r| &*r.label == label)
}

pub fn participants<'a>(rows: &'a [Row], section: &str) -> Vec<&'a Row> {
    rows.iter()
        .filter(|r| {
            matches!(r.kind, RowKind::Participant { .. }) && r.group_id.as_deref() == Some(section)
        })
        .collect()
}
