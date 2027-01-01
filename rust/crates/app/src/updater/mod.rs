//! Houki release checks and user-initiated updates.
//!
//! TLS with a host allowlist guards against network impersonation. SHA-256 and
//! GitHub's optional asset digest detect corruption, truncation and CDN mix-ups.
//! We require a newer stable version and validate executable headers, archive
//! paths and expansion limits to prevent downgrades, zip slip and zip bombs.
//! This is not an offline-key signature or Authenticode verification. Someone
//! controlling the GitHub account, repository, CI or release could replace both
//! the binary and its checksums.

mod apply;
pub mod github;
mod install;
mod sweep;
mod verify;

#[cfg(test)]
mod tests;

pub use apply::handle_helper;
pub(crate) use apply::take_failure;
pub(crate) use apply::{ApplyOutcome, prepare};
pub use install::InstallKind;
pub(crate) use sweep::sweep;

use std::{fmt, io};

#[derive(Debug)]
pub enum UpdateError {
    Offline,
    ManagedByNix,
    SelfUpdateUnsupported,
    Invalid(&'static str),
    /// The backup folder holds the only copy of some files.
    RestoreFailed,
    Network,
    Io(io::Error),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Offline => "Update checks are disabled in offline mode.",
            Self::ManagedByNix => "Updates are managed by Nix.",
            Self::SelfUpdateUnsupported => "This installation must be updated manually.",
            Self::Invalid(message) => message,
            Self::RestoreFailed => {
                "Couldn’t fully restore Houki. Original files remain in the backup folder."
            }
            Self::Network => "Couldn’t retrieve the release from GitHub. Please try again later.",
            Self::Io(error) => return write!(f, "Couldn’t update Houki. {error}"),
        })
    }
}

impl From<io::Error> for UpdateError {
    fn from(error: io::Error) -> Self {
        Self::Io(error)
    }
}

type Result<T> = std::result::Result<T, UpdateError>;
