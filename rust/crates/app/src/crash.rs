//! A panic leaves one line in `crash.log` in the data folder, so an exit can be traced.
//! A formatted panic message can carry account or message data, so it is never written.

use std::any::Any;
use std::fs::{self, OpenOptions};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// The log starts over before it would grow past this.
const LIMIT: u64 = 64 * 1024;

/// Records every panic in `path`, then does what was done before. Tests never call this.
pub fn install(path: PathBuf) {
    let previous = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let location = info.location().map(ToString::to_string);
        let line = format!(
            "{} houki {} thread '{}' panicked at {}: {}\n",
            chrono::Local::now().format("%Y-%m-%d %H:%M:%S"),
            env!("CARGO_PKG_VERSION"),
            std::thread::current().name().unwrap_or("unnamed"),
            location.as_deref().unwrap_or("an unknown place"),
            message(info.payload()),
        );
        append(&path, &line);
        previous(info);
    }));
}

/// The part of a panic that is safe to keep: text fixed when the program was built.
fn message(payload: &(dyn Any + Send)) -> &str {
    if let Some(text) = payload.downcast_ref::<&'static str>() {
        return text;
    }
    match payload.downcast_ref::<String>() {
        // GPUI's re-entrancy panic names only a type, and is worth keeping.
        Some(text)
            if (text.starts_with("cannot update ") || text.starts_with("cannot read "))
                && text.ends_with(" while it is already being updated") =>
        {
            text
        }
        _ => "(message withheld)",
    }
}

/// Failures are ignored: there is nowhere left to report them.
fn append(path: &Path, line: &str) {
    if let Some(folder) = path.parent() {
        let _ = fs::create_dir_all(folder);
    }
    let size = fs::metadata(path).map_or(0, |file| file.len());
    let full = size + line.len() as u64 > LIMIT;
    let opened = OpenOptions::new()
        .create(true)
        .write(true)
        .append(!full)
        .truncate(full)
        .open(path);
    if let Ok(mut file) = opened {
        let _ = file.write_all(line.as_bytes());
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatted_messages_are_withheld() {
        assert_eq!(message(&"a fixed reason"), "a fixed reason");
        assert_eq!(message(&String::from("token abc123")), "(message withheld)");
        let lease = String::from("cannot update a::Shell while it is already being updated");
        assert_eq!(message(&lease), lease);
    }

    #[test]
    fn the_log_is_appended_to_and_stays_small() {
        let folder = std::env::temp_dir().join(format!("houki-crash-{}", std::process::id()));
        let path = folder.join("crash.log");
        append(&path, "one\n");
        append(&path, "two\n");
        assert_eq!(fs::read_to_string(&path).unwrap(), "one\ntwo\n");
        let long = "x".repeat(LIMIT as usize - 4);
        append(&path, &long);
        assert_eq!(fs::read_to_string(&path).unwrap(), long);
        let _ = fs::remove_dir_all(folder);
    }
}
