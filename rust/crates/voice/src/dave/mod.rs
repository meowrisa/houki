//! DAVE end-to-end encryption over Discord's libdave 1.3.0.
//!
//! The library is loaded at run time ([`Dave::load_beside_executable`]) so the app starts
//! without it; voice then fails closed with [`DaveError::Missing`]. [`DaveGroup`] is
//! the MLS group state for one RTC connection and [`protocol::DaveProtocol`] drives it
//! from voice gateway opcodes 11, 13 and 21 to 31.

mod ffi;
mod group;
pub mod protocol;

pub use group::{DaveGroup, MediaKind, Outcome};

use sha2::Digest;
use std::path::Path;
use std::sync::Arc;

#[cfg(target_os = "linux")]
pub const DLL_NAME: &str = "libdave.so";
#[cfg(target_os = "linux")]
pub const DLL_SHA256: &str = match option_env!("HOUKI_LIBDAVE_SHA256") {
    Some(digest) => digest,
    None => "", // Never load an unverified library in a bare Cargo build.
};
#[cfg(not(target_os = "linux"))]
pub const DLL_NAME: &str = "libdave.dll";
/// SHA-256 of the 1.3.0 Windows x64 `libdave.dll` pinned by `build.ps1`.
#[cfg(not(target_os = "linux"))]
pub const DLL_SHA256: &str = "1764d01a717acc27e6f89d168b26674289999b36ff4690fd963e8c4acf84602e";
/// The only DAVE protocol version this client offers or accepts.
pub const PROTOCOL_VERSION: u16 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum DaveError {
    #[error("Voice needs libdave beside the app. Reinstall Houki.")]
    Missing,
    #[error("Discord voice requires DAVE v1.")]
    Incompatible,
    #[error("Unexpected libdave checksum.")]
    Checksum,
    #[error("DAVE initialization failed.")]
    Init,
    #[error("Oversized DAVE response.")]
    Oversized,
    #[error("Missing voice identity.")]
    Identity,
    #[error("Voice participant limit reached.")]
    Participants,
    #[error("Unexpected DAVE transition.")]
    Transition,
    #[error("Missing DAVE transition.")]
    MissingTransition,
    #[error("Could not initialize DAVE group.")]
    KeyPackage,
    #[error("DAVE epoch unavailable.")]
    Epoch,
    #[error("Invalid DAVE epoch.")]
    InvalidEpoch,
    #[error("Invalid screen source.")]
    VideoSource,
    #[error("DAVE could not protect outgoing media.")]
    Encrypt,
    #[error("Early DAVE message.")]
    Early,
    #[error("Voice group could not be verified.")]
    Unverified,
    #[error("Voice protection changed. Left the call.")]
    Downgrade,
    #[error("Unsupported DAVE version.")]
    Version,
}

/// A loaded libdave module. Cheap to clone.
#[derive(Clone)]
pub struct Dave {
    api: Arc<ffi::Api>,
}

impl std::fmt::Debug for Dave {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Dave")
    }
}

impl Dave {
    /// Loads libdave from the directory holding the running executable.
    pub fn load_beside_executable() -> Result<Self, DaveError> {
        let executable = std::env::current_exe().map_err(|_| DaveError::Missing)?;
        let directory = executable.parent().ok_or(DaveError::Missing)?;
        #[cfg(target_os = "linux")]
        {
            let beside = directory.join(DLL_NAME);
            let path = option_env!("HOUKI_DEV_LIBDAVE").map_or(beside.as_path(), Path::new);
            Self::load_verified(path, DLL_SHA256)
        }
        #[cfg(not(target_os = "linux"))]
        Self::load(&directory.join(DLL_NAME))
    }

    /// Loads the module at an absolute `path` and silences its log sink.
    pub fn load(path: &Path) -> Result<Self, DaveError> {
        Ok(Self {
            api: ffi::Api::load(path)?,
        })
    }

    /// As [`Dave::load`], after checking the file against a lowercase hex SHA-256.
    pub fn load_verified(path: &Path, sha256: &str) -> Result<Self, DaveError> {
        let bytes = std::fs::read(path).map_err(|_| DaveError::Missing)?;
        let digest: String = sha2::Sha256::digest(&bytes)
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if digest != sha256 {
            return Err(DaveError::Checksum);
        }
        Self::load(path)
    }

    pub fn max_protocol_version(&self) -> u16 {
        self.api.max_protocol_version()
    }
}
