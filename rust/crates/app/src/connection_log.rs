//! `connection.log` in the data folder: why a gateway or voice connection dropped and
//! what was done about it. The events carry no ids or text, see
//! [`aaacord_types::diag`].

use aaacord_types::diag::{self, Event};
use chrono::{DateTime, Local};
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::mpsc;
use std::time::SystemTime;

/// A full log becomes `connection.old.log` and a new one starts.
const LIMIT: u64 = 256 * 1024;

/// Writes every later event to `path` from a thread of its own, which sleeps until
/// there is one. Tests, the demo and the benchmark never call this.
pub fn install(path: PathBuf) {
    let (events, queued) = mpsc::channel::<(SystemTime, Event)>();
    let writer = std::thread::Builder::new()
        .name("houki-connection-log".into())
        .spawn(move || {
            for (at, event) in queued {
                append(&path, &line(at.into(), event));
            }
        });
    if writer.is_ok() {
        diag::install(move |event| {
            let _ = events.send((SystemTime::now(), event));
        });
    }
}

fn line(at: DateTime<Local>, event: Event) -> String {
    format!(
        "{} houki {} {event:?}\n",
        at.format("%Y-%m-%d %H:%M:%S"),
        env!("CARGO_PKG_VERSION"),
    )
}

/// Failures are ignored: there is nowhere left to report them.
fn append(path: &Path, line: &str) {
    if let Some(folder) = path.parent() {
        let _ = fs::create_dir_all(folder);
    }
    let size = fs::metadata(path).map_or(0, |file| file.len());
    if size + line.len() as u64 > LIMIT {
        let _ = fs::rename(path, path.with_extension("old.log"));
    }
    if let Ok(mut file) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_has_the_time_the_version_and_the_event() {
        let written = line(Local::now(), Event::GatewayClosed { code: 4000 });
        assert!(written.ends_with(concat!(
            " houki ",
            env!("CARGO_PKG_VERSION"),
            " GatewayClosed { code: 4000 }\n"
        )));
        assert_eq!(written.find(" houki "), Some("2026-01-02 03:04:05".len()));
    }

    #[test]
    fn one_previous_file_is_kept() {
        let folder = std::env::temp_dir().join(format!("houki-connection-{}", std::process::id()));
        let (path, old) = (
            folder.join("connection.log"),
            folder.join("connection.old.log"),
        );
        append(&path, "one\n");
        append(&path, "two\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        let long = "x".repeat(LIMIT as usize - 4);
        append(&path, &long);
        assert_eq!(fs::read_to_string(&old).unwrap(), "one\ntwo\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), long);
        append(&path, "three\n");
        assert_eq!(fs::read_to_string(&old).unwrap(), long);
        assert_eq!(fs::read_to_string(&path).unwrap(), "three\n");
        let _ = fs::remove_dir_all(folder);
    }
}
