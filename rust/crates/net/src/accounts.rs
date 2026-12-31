//! The saved-account file: a JSON array protected for the current user, with DPAPI on
//! Windows and a Secret Service key on Linux. The path is always the caller's choice.
//!
//! Saving merges by account id under a lock (on Windows the same named mutex the C# client
//! takes), then replaces the file atomically, so two running clients do not drop each
//! other's accounts.

use crate::secret::Secret;
use serde_json::{Map, Value};
#[cfg(not(target_os = "linux"))]
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
#[cfg(target_os = "linux")]
use std::sync::Arc;
use zeroize::{Zeroize as _, Zeroizing};

const ENTROPY: &[u8] = b"Relay.Accounts.v1";
const MAX_FILE: u64 = 4 * 1024 * 1024;

#[derive(Clone, PartialEq, Eq)]
pub struct StoredAccount {
    pub id: String,
    pub name: String,
    pub handle: String,
    pub avatar: String,
    /// The session token. An empty one removes the account on save.
    pub session_key: Secret,
}

/// Account ids and names stay out of logs.
impl std::fmt::Debug for StoredAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("StoredAccount(..)")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccountError {
    #[error("Couldn’t read the saved accounts.")]
    Read,
    #[error("Couldn’t write the saved accounts.")]
    Write,
    #[error("Another instance is writing the saved accounts.")]
    Busy,
    /// Linux only, as are the two below.
    #[error("Couldn’t reach a keyring (Secret Service).")]
    NoKeyring,
    #[error("The keyring is locked.")]
    Locked,
    #[error("The saved accounts’ key is no longer in the keyring.")]
    NoKey,
}

/// Saved accounts at one path. All calls block; keep them off the UI thread.
#[derive(Clone, Debug)]
pub struct AccountStore {
    path: PathBuf,
    #[cfg(target_os = "linux")]
    keys: Arc<dyn KeySource>,
}

impl AccountStore {
    /// `path` is the account file itself.
    pub fn new(path: impl Into<PathBuf>) -> Self {
        Self {
            path: path.into(),
            #[cfg(target_os = "linux")]
            keys: keyring::key_source(),
        }
    }

    /// A store with its own keys, for tests.
    #[cfg(target_os = "linux")]
    pub fn with_keys(path: impl Into<PathBuf>, keys: Arc<dyn KeySource>) -> Self {
        Self {
            path: path.into(),
            keys,
        }
    }

    /// The file the C# client keeps beside a settings file: `<settings>.accounts`.
    pub fn beside(settings: impl AsRef<Path>) -> Self {
        let mut path = settings.as_ref().as_os_str().to_owned();
        path.push(".accounts");
        Self::new(PathBuf::from(path))
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A missing file is an empty list; an unreadable one is an error.
    #[cfg(not(target_os = "linux"))]
    pub fn load(&self) -> Result<Vec<StoredAccount>, AccountError> {
        let protected = match std::fs::metadata(&self.path) {
            Err(e) if e.kind() == ErrorKind::NotFound => return Ok(Vec::new()),
            Ok(meta) if meta.len() <= MAX_FILE => {
                std::fs::read(&self.path).map_err(|_| AccountError::Read)?
            }
            _ => return Err(AccountError::Read),
        };
        let plain = sys::unprotect(&protected, ENTROPY).ok_or(AccountError::Read)?;
        parse(&plain).ok_or(AccountError::Read)
    }

    /// Merges `accounts` into the file and drops `removed` ids. Nothing is written when the
    /// existing file cannot be read.
    #[cfg(not(target_os = "linux"))]
    pub fn save(&self, accounts: &[StoredAccount], removed: &[&str]) -> Result<(), AccountError> {
        let _lock = sys::lock_file(&self.path).ok_or(AccountError::Busy)?;
        let mut loaded = self.load();
        for _ in 0..4 {
            if loaded.is_ok() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
            loaded = self.load();
        }
        let mut rows = loaded?;
        merge(&mut rows, accounts, removed);
        if rows.is_empty() {
            return match std::fs::remove_file(&self.path) {
                Err(e) if e.kind() != ErrorKind::NotFound => Err(AccountError::Write),
                _ => Ok(()),
            };
        }
        let plain = serialize(&rows).ok_or(AccountError::Write)?;
        let protected = sys::protect(&plain, ENTROPY).ok_or(AccountError::Write)?;
        let mut temp = self.path.as_os_str().to_owned();
        temp.push(format!(".{}.tmp", uuid::Uuid::new_v4().simple()));
        let temp = PathBuf::from(temp);
        let written =
            std::fs::write(&temp, &protected).and_then(|()| std::fs::rename(&temp, &self.path));
        if written.is_err() {
            let _ = std::fs::remove_file(&temp);
        }
        written.map_err(|_| AccountError::Write)
    }
}

fn merge(rows: &mut Vec<StoredAccount>, accounts: &[StoredAccount], removed: &[&str]) {
    rows.retain(|row| !removed.contains(&row.id.as_str()));
    for account in accounts.iter().filter(|a| !a.id.is_empty()) {
        let index = rows.iter().position(|row| row.id == account.id);
        match (index, account.session_key.is_empty()) {
            (Some(i), true) => drop(rows.remove(i)),
            (Some(i), false) => rows[i] = account.clone(),
            (None, false) => rows.push(account.clone()),
            (None, true) => {}
        }
    }
}

fn valid(row: &StoredAccount) -> bool {
    (1..=32).contains(&row.id.len())
        && row.id.bytes().all(|b| b.is_ascii_digit())
        && (1..=128).contains(&row.name.encode_utf16().count())
        && (1..=1024).contains(&row.session_key.expose().encode_utf16().count())
}

/// `None` means the content is not the expected shape, as a `JsonException` would.
fn parse(plain: &[u8]) -> Option<Vec<StoredAccount>> {
    let rows = match serde_json::from_slice::<Value>(plain).ok()? {
        Value::Null => return Some(Vec::new()),
        Value::Array(rows) => rows,
        _ => return None,
    };
    let mut accounts = Vec::new();
    for row in rows {
        let mut row = match row {
            Value::Null => continue,
            Value::Object(row) => row,
            _ => return None,
        };
        let mut take = |key: &str| match row.remove(key) {
            None | Some(Value::Null) => Some(String::new()),
            Some(Value::String(s)) => Some(s),
            Some(_) => None,
        };
        let account = StoredAccount {
            id: take("Id")?,
            name: take("Name")?,
            handle: take("Handle")?,
            avatar: take("Avatar")?,
            session_key: Secret::new(take("SessionKey")?),
        };
        if valid(&account) {
            accounts.push(account);
        }
    }
    Some(accounts)
}

fn serialize(rows: &[StoredAccount]) -> Option<Zeroizing<Vec<u8>>> {
    let mut values = Value::Array(
        rows.iter()
            .map(|row| {
                let mut map = Map::new();
                map.insert("Id".into(), row.id.as_str().into());
                map.insert("Name".into(), row.name.as_str().into());
                map.insert("Handle".into(), row.handle.as_str().into());
                map.insert("Avatar".into(), row.avatar.as_str().into());
                map.insert("SessionKey".into(), row.session_key.expose().into());
                Value::Object(map)
            })
            .collect(),
    );
    // Reserve once so growth does not leave unwiped copies of the tokens behind.
    let capacity: usize = rows
        .iter()
        .map(|r| {
            128 + 6
                * (r.id.len()
                    + r.name.len()
                    + r.handle.len()
                    + r.avatar.len()
                    + r.session_key.expose().len())
        })
        .sum();
    let mut out = Zeroizing::new(Vec::with_capacity(capacity));
    let result = serde_json::to_writer(&mut *out, &values);
    if let Value::Array(items) = &mut values {
        for item in items {
            if let Some(Value::String(key)) = item.get_mut("SessionKey") {
                key.zeroize();
            }
        }
    }
    result.ok().map(|()| out)
}

#[cfg(windows)]
mod sys {
    use sha2::{Digest, Sha256};
    use std::path::Path;
    use windows_sys::Win32::Foundation::{
        CloseHandle, HANDLE, LocalFree, WAIT_ABANDONED, WAIT_OBJECT_0,
    };
    use windows_sys::Win32::Security::Cryptography::{
        CRYPT_INTEGER_BLOB, CRYPTPROTECT_UI_FORBIDDEN, CryptProtectData, CryptUnprotectData,
    };
    use windows_sys::Win32::System::Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject};
    use zeroize::{Zeroize as _, Zeroizing};

    fn blob(data: &[u8]) -> Option<CRYPT_INTEGER_BLOB> {
        Some(CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(data.len()).ok()?,
            pbData: data.as_ptr().cast_mut(),
        })
    }

    fn crypt(data: &[u8], entropy: &[u8], protect: bool) -> Option<Zeroizing<Vec<u8>>> {
        let (input, entropy) = (blob(data)?, blob(entropy)?);
        let mut output = CRYPT_INTEGER_BLOB {
            cbData: 0,
            pbData: std::ptr::null_mut(),
        };
        // SAFETY: the input blobs point at live slices and DPAPI only reads them; `output` is
        // allocated by the call and released below.
        let ok = unsafe {
            if protect {
                CryptProtectData(
                    &input,
                    std::ptr::null(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    std::ptr::null_mut(),
                    &entropy,
                    std::ptr::null(),
                    std::ptr::null(),
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut output,
                )
            }
        };
        if ok == 0 || output.pbData.is_null() {
            return None;
        }
        // SAFETY: on success DPAPI returns `cbData` initialized bytes owned by us until
        // `LocalFree`. They are copied, wiped and then freed, and not used afterwards.
        unsafe {
            let bytes = std::slice::from_raw_parts_mut(output.pbData, output.cbData as usize);
            let copy = Zeroizing::new(bytes.to_vec());
            bytes.zeroize();
            LocalFree(output.pbData.cast());
            Some(copy)
        }
    }

    pub fn protect(data: &[u8], entropy: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        crypt(data, entropy, true)
    }

    pub fn unprotect(data: &[u8], entropy: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        crypt(data, entropy, false)
    }

    /// Must be released on the thread that took it, so it never crosses an await.
    pub struct FileLock(HANDLE);

    impl Drop for FileLock {
        fn drop(&mut self) {
            // SAFETY: the handle is a mutex this thread owns.
            unsafe {
                ReleaseMutex(self.0);
                CloseHandle(self.0);
            }
        }
    }

    /// `Local\RelayFile-<hash of the full path>`, shared with the C# client.
    pub fn lock_name(path: &Path) -> Option<String> {
        let full = std::path::absolute(path).ok()?;
        let digest = Sha256::digest(full.to_string_lossy().as_bytes());
        let key: String = digest.iter().take(16).map(|b| format!("{b:02X}")).collect();
        Some(format!("Local\\RelayFile-{key}"))
    }

    pub fn lock_file(path: &Path) -> Option<FileLock> {
        let name: Vec<u16> = lock_name(path)?.encode_utf16().chain([0]).collect();
        // SAFETY: `name` is NUL terminated and outlives the call.
        let handle = unsafe { CreateMutexW(std::ptr::null(), 0, name.as_ptr()) };
        if handle.is_null() {
            return None;
        }
        // SAFETY: `handle` is a valid mutex handle.
        match unsafe { WaitForSingleObject(handle, 2000) } {
            WAIT_OBJECT_0 | WAIT_ABANDONED => Some(FileLock(handle)),
            _ => {
                // SAFETY: the handle is ours and was not acquired.
                unsafe { CloseHandle(handle) };
                None
            }
        }
    }
}

#[cfg(target_os = "linux")]
mod keyring;
#[cfg(target_os = "linux")]
pub use keyring::{Key, KeyId, KeySource, MemoryKeys, SecretService, set_key_source};

/// Saved accounts exist only on Windows and Linux; elsewhere every read and write fails.
#[cfg(not(any(windows, target_os = "linux")))]
mod sys {
    use std::path::Path;
    use zeroize::Zeroizing;

    pub fn protect(_: &[u8], _: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        None
    }
    pub fn unprotect(_: &[u8], _: &[u8]) -> Option<Zeroizing<Vec<u8>>> {
        None
    }
    pub struct FileLock;

    pub fn lock_file(_: &Path) -> Option<FileLock> {
        None
    }
}

#[cfg(all(test, any(windows, target_os = "linux")))]
mod tests;
