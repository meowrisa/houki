//! Saved accounts on Linux: XChaCha20-Poly1305 under a random key that only the Secret Service
//! (GNOME Keyring, KWallet, KeePassXC) holds. There is no file or plaintext fallback.
//!
//! File: `HKAC`, version 1, 16-byte key id, 24-byte nonce, ciphertext. The header and the
//! entropy are the associated data. An unreadable file is only ever replaced by a new
//! sign-in, and a copy of it stays beside the new one.

use super::{AccountError, AccountStore, ENTROPY, MAX_FILE, StoredAccount, merge, parse};
use chacha20poly1305::aead::{Aead as _, KeyInit as _, Payload};
use chacha20poly1305::{XChaCha20Poly1305, XNonce};
use futures_lite::future;
use oo7::dbus::{Collection, Service, ServiceError};
use rand::RngCore as _;
use std::collections::HashMap;
use std::fs::{DirBuilder, File, OpenOptions, Permissions, TryLockError};
use std::io::{ErrorKind, Write as _};
use std::os::unix::fs::{DirBuilderExt as _, OpenOptionsExt as _, PermissionsExt as _};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};
use zeroize::Zeroizing;

const MAGIC: &[u8; 4] = b"HKAC";
const VERSION: u8 = 1;
const HEADER: usize = 4 + 1 + 16;
const NONCE: usize = 24;

pub type KeyId = [u8; 16];

#[derive(Clone)]
pub struct Key {
    pub id: KeyId,
    pub bytes: Zeroizing<[u8; 32]>,
}

impl std::fmt::Debug for Key {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Key(..)")
    }
}

impl Key {
    pub fn random() -> Self {
        let mut key = Self {
            id: [0; 16],
            bytes: Zeroizing::new([0; 32]),
        };
        rand::rngs::OsRng.fill_bytes(&mut key.id);
        rand::rngs::OsRng.fill_bytes(&mut *key.bytes);
        key
    }
}

/// Where the key lives. Calls block, for as long as an unlock prompt stays open.
pub trait KeySource: Send + Sync + std::fmt::Debug {
    /// The key with this id. `NoKey` only when the keyring can be read and does not hold it.
    fn find(&self, id: &KeyId) -> Result<Key, AccountError>;
    /// The key new files are sealed with, made on first use.
    fn current(&self) -> Result<Key, AccountError>;
}

static SOURCE: OnceLock<Arc<dyn KeySource>> = OnceLock::new();

/// Chooses the keyring for every later [`AccountStore::new`]. Only the first call counts.
/// Without one nothing is saved, so no test reaches the real keyring by accident.
pub fn set_key_source(source: Arc<dyn KeySource>) {
    let _ = SOURCE.set(source);
}

pub(super) fn key_source() -> Arc<dyn KeySource> {
    SOURCE.get().cloned().unwrap_or_else(|| Arc::new(NoKeyring))
}

#[derive(Debug)]
struct NoKeyring;

impl KeySource for NoKeyring {
    fn find(&self, _: &KeyId) -> Result<Key, AccountError> {
        Err(AccountError::NoKeyring)
    }
    fn current(&self) -> Result<Key, AccountError> {
        Err(AccountError::NoKeyring)
    }
}

/// Keys kept in memory, for tests.
#[derive(Debug, Default)]
pub struct MemoryKeys {
    keys: Mutex<Vec<Key>>,
    failure: Mutex<Option<AccountError>>,
}

impl MemoryKeys {
    /// Every later call fails with `error`, as a locked or missing keyring would.
    pub fn fail(&self, error: Option<AccountError>) {
        *self.failure.lock().unwrap_or_else(PoisonError::into_inner) = error;
    }

    /// Loses every key, as a reset keyring would.
    pub fn forget(&self) {
        self.keys
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .clear();
    }

    fn check(&self) -> Result<(), AccountError> {
        match *self.failure.lock().unwrap_or_else(PoisonError::into_inner) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }
}

impl KeySource for MemoryKeys {
    fn find(&self, id: &KeyId) -> Result<Key, AccountError> {
        self.check()?;
        let keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        let key = keys.iter().find(|key| key.id == *id);
        key.cloned().ok_or(AccountError::NoKey)
    }

    fn current(&self) -> Result<Key, AccountError> {
        self.check()?;
        let mut keys = self.keys.lock().unwrap_or_else(PoisonError::into_inner);
        if keys.is_empty() {
            keys.push(Key::random());
        }
        Ok(keys[0].clone())
    }
}

/// The session bus's `org.freedesktop.secrets`. A connection lasts one call, so nothing
/// stays awake and no key stays in memory.
#[derive(Debug, Default)]
pub struct SecretService;

/// For calls that ask the user nothing.
const CALL: Duration = Duration::from_secs(10);
/// For calls that may wait on an unlock prompt.
const PROMPT: Duration = Duration::from_secs(600);
const SCHEMA: (&str, &str) = ("xdg:schema", "cool.marisa.houki.AccountsKey");
const KEY_ID: &str = "houki-key-id";

impl KeySource for SecretService {
    fn find(&self, id: &KeyId) -> Result<Key, AccountError> {
        outside_tokio(|| async_io::block_on(find(id)))
    }

    fn current(&self) -> Result<Key, AccountError> {
        outside_tokio(|| async_io::block_on(current()))
    }
}

/// Runs `work` on a thread of its own. zbus would otherwise use the session's Tokio runtime,
/// which stops at quit while a save may still be waiting on the keyring.
fn outside_tokio<T: Send>(
    work: impl FnOnce() -> Result<T, AccountError> + Send,
) -> Result<T, AccountError> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .name("houki-keyring".into())
            .spawn_scoped(scope, work)
            .map_err(|_| AccountError::NoKeyring)?
            .join()
            .unwrap_or(Err(AccountError::NoKeyring))
    })
}

async fn within<T>(
    limit: Duration,
    late: AccountError,
    work: impl Future<Output = Result<T, oo7::dbus::Error>>,
) -> Result<T, AccountError> {
    future::or(
        async { work.await.map_err(|error| explain(&error)) },
        async {
            async_io::Timer::after(limit).await;
            Err(late)
        },
    )
    .await
}

fn explain(error: &oo7::dbus::Error) -> AccountError {
    use oo7::dbus::Error;
    match error {
        Error::Dismissed | Error::Service(ServiceError::IsLocked(_)) => AccountError::Locked,
        _ => AccountError::NoKeyring,
    }
}

async fn call<T>(
    work: impl Future<Output = Result<T, oo7::dbus::Error>>,
) -> Result<T, AccountError> {
    within(CALL, AccountError::NoKeyring, work).await
}

async fn prompted<T>(
    work: impl Future<Output = Result<T, oo7::dbus::Error>>,
) -> Result<T, AccountError> {
    within(PROMPT, AccountError::Locked, work).await
}

async fn unlock(collection: &Collection) -> Result<(), AccountError> {
    if call(collection.is_locked()).await? {
        prompted(collection.unlock(None)).await?;
    }
    Ok(())
}

/// The first usable key among a collection's items: the one with `id`, or any of ours.
async fn search(collection: &Collection, id: Option<&KeyId>) -> Result<Option<Key>, AccountError> {
    let wanted = id.map(|id| hex(id));
    let mut attributes = HashMap::from([SCHEMA]);
    if let Some(wanted) = &wanted {
        attributes.insert(KEY_ID, wanted);
    }
    // No prompt can have been answered yet, so "locked" only means this one hides its items.
    let items = match call(collection.search_items(&attributes)).await {
        Err(AccountError::Locked) => return Ok(None),
        items => items?,
    };
    for item in items {
        let id = match id {
            Some(id) => Some(*id),
            None => call(item.attributes())
                .await?
                .get(KEY_ID)
                .and_then(|text| unhex(text.as_bytes())),
        };
        let Some(id) = id else { continue };
        if call(item.is_locked()).await? {
            prompted(item.unlock(None)).await?;
        }
        let secret = call(item.secret()).await?;
        if let Some(bytes) = unhex::<32>(secret.as_bytes()) {
            return Ok(Some(Key {
                id,
                bytes: Zeroizing::new(bytes),
            }));
        }
    }
    Ok(None)
}

async fn find(id: &KeyId) -> Result<Key, AccountError> {
    let service = call(Service::new()).await?;
    let collections = call(service.collections()).await?;
    for collection in &collections {
        if let Some(key) = search(collection, Some(id)).await? {
            return Ok(key);
        }
    }
    // Some services list nothing from a locked collection.
    match call(service.with_alias(Service::DEFAULT_COLLECTION)).await? {
        Some(default) => {
            unlock(&default).await?;
            search(&default, Some(id)).await?.ok_or(AccountError::NoKey)
        }
        None => {
            for collection in &collections {
                if call(collection.is_locked()).await? {
                    return Err(AccountError::Locked);
                }
            }
            Err(AccountError::NoKey)
        }
    }
}

async fn current() -> Result<Key, AccountError> {
    let service = call(Service::new()).await?;
    // Makes the collection on a new keyring, which asks for its password.
    let collection = prompted(service.default_collection()).await?;
    unlock(&collection).await?;
    if let Some(key) = search(&collection, None).await? {
        return Ok(key);
    }
    let key = Key::random();
    let id = hex(&key.id);
    let secret = Zeroizing::new(hex(&*key.bytes));
    let attributes = HashMap::from([SCHEMA, (KEY_ID, id.as_str())]);
    prompted(collection.create_item(
        "Houki saved sign-in key",
        &attributes,
        oo7::Secret::text(secret.as_str()),
        true,
        None,
    ))
    .await?;
    Ok(key)
}

/// Keys are stored as text: some keyrings keep a secret as their password string.
fn hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        for nibble in [byte >> 4, byte & 15] {
            text.push(char::from_digit(nibble.into(), 16).unwrap_or('0'));
        }
    }
    text
}

fn unhex<const N: usize>(text: &[u8]) -> Option<[u8; N]> {
    if text.len() != N * 2 {
        return None;
    }
    let digit = |b: u8| char::from(b).to_digit(16);
    let mut bytes = [0; N];
    for (byte, pair) in bytes.iter_mut().zip(text.as_chunks::<2>().0) {
        *byte = u8::try_from(digit(pair[0])? * 16 + digit(pair[1])?).ok()?;
    }
    Some(bytes)
}

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Header {
    Ours(KeyId),
    /// Written by a later Houki: never replaced.
    Newer,
    Foreign,
}

pub(super) fn header(file: &[u8]) -> Header {
    match file.strip_prefix(MAGIC) {
        Some([VERSION, rest @ ..]) => rest
            .first_chunk::<16>()
            .map_or(Header::Foreign, |id| Header::Ours(*id)),
        Some([version, ..]) if *version > VERSION => Header::Newer,
        _ => Header::Foreign,
    }
}

pub(super) fn seal(plain: &[u8], entropy: &[u8], key: &Key) -> Option<Vec<u8>> {
    let mut file = Vec::with_capacity(HEADER + NONCE + plain.len() + 16);
    file.extend_from_slice(MAGIC);
    file.push(VERSION);
    file.extend_from_slice(&key.id);
    let mut nonce = [0; NONCE];
    rand::rngs::OsRng.fill_bytes(&mut nonce);
    let aad = [&file[..], entropy].concat();
    let sealed = XChaCha20Poly1305::new((&*key.bytes).into())
        .encrypt(
            &XNonce::from(nonce),
            Payload {
                msg: plain,
                aad: &aad,
            },
        )
        .ok()?;
    file.extend_from_slice(&nonce);
    file.extend_from_slice(&sealed);
    Some(file)
}

pub(super) fn open(file: &[u8], entropy: &[u8], key: &Key) -> Option<Zeroizing<Vec<u8>>> {
    if header(file) != Header::Ours(key.id) {
        return None;
    }
    let (head, rest) = file.split_at_checked(HEADER)?;
    let (nonce, sealed) = rest.split_first_chunk::<NONCE>()?;
    let aad = [head, entropy].concat();
    XChaCha20Poly1305::new((&*key.bytes).into())
        .decrypt(
            &XNonce::from(*nonce),
            Payload {
                msg: sealed,
                aad: &aad,
            },
        )
        .ok()
        .map(Zeroizing::new)
}

fn folder(path: &Path) -> &Path {
    path.parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."))
}

/// Creates the folder, or takes it back from group and others.
fn private_folder(folder: &Path) -> std::io::Result<()> {
    DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)?;
    let mode = std::fs::metadata(folder)?.permissions().mode();
    if mode & 0o077 != 0 {
        // A folder that is not ours stays as it is; the file is 0600 either way.
        let _ = std::fs::set_permissions(folder, Permissions::from_mode(mode & 0o7700));
    }
    Ok(())
}

/// An `flock` on the folder, so no lock file is left behind. Released on drop.
pub(super) struct FileLock(#[allow(dead_code)] File);

pub(super) fn lock_file(path: &Path) -> Option<FileLock> {
    let folder = File::open(folder(path)).ok()?;
    let started = Instant::now();
    loop {
        match folder.try_lock() {
            Ok(()) => return Some(FileLock(folder)),
            Err(TryLockError::WouldBlock) if started.elapsed() < Duration::from_secs(2) => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Err(_) => return None,
        }
    }
}

fn beside(path: &Path, suffix: &str) -> PathBuf {
    let mut name = path.as_os_str().to_owned();
    name.push(format!(".{}{suffix}", uuid::Uuid::new_v4().simple()));
    PathBuf::from(name)
}

/// Replaces `path` atomically with a file only we can read. No `fsync`, as on Windows: it
/// can take seconds under the lock, and the filesystem flushes a rename over a file.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let temp = beside(path, ".tmp");
    let written = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)
        .and_then(|mut file| file.write_all(bytes))
        .and_then(|()| std::fs::rename(&temp, path));
    if written.is_err() {
        let _ = std::fs::remove_file(&temp);
    }
    written
}

impl AccountStore {
    /// A missing file is an empty list. May wait for the keyring to be unlocked.
    pub fn load(&self) -> Result<Vec<StoredAccount>, AccountError> {
        let Some(file) = self.read()? else {
            return Ok(Vec::new());
        };
        let Header::Ours(id) = header(&file) else {
            return Err(AccountError::Read);
        };
        let key = self.keys.find(&id)?;
        open(&file, ENTROPY, &key)
            .and_then(|plain| parse(&plain))
            .ok_or(AccountError::Read)
    }

    fn read(&self) -> Result<Option<Vec<u8>>, AccountError> {
        match std::fs::metadata(&self.path) {
            Err(e) if e.kind() == ErrorKind::NotFound => Ok(None),
            Ok(meta) if meta.is_file() && meta.len() <= MAX_FILE => std::fs::read(&self.path)
                .map(Some)
                .map_err(|_| AccountError::Read),
            _ => Err(AccountError::Read),
        }
    }

    /// Merges `accounts` into the file and drops `removed` ids. An unreadable file is left
    /// alone unless there is a sign-in to keep, and then a copy of it stays beside the new one.
    pub fn save(&self, accounts: &[StoredAccount], removed: &[&str]) -> Result<(), AccountError> {
        let sign_in = accounts
            .iter()
            .any(|a| !a.id.is_empty() && !a.session_key.is_empty());
        if !sign_in && self.read()?.is_none() {
            return Ok(());
        }
        private_folder(folder(&self.path)).map_err(|_| AccountError::Write)?;
        // Another instance may write between our asking for the key and taking the lock.
        for _ in 0..8 {
            let seen = self.read()?;
            // The key comes first: a prompt may stay open for minutes and must not hold the lock.
            let (key, mut unreadable) = match seen.as_deref().map(header) {
                None => (self.keys.current()?, false),
                Some(Header::Newer) => return Err(AccountError::Read),
                Some(Header::Ours(id)) => match self.keys.find(&id) {
                    Ok(key) => (key, false),
                    Err(AccountError::NoKey) if sign_in => (self.keys.current()?, true),
                    Err(error) => return Err(error),
                },
                Some(Header::Foreign) if sign_in => (self.keys.current()?, true),
                Some(Header::Foreign) => return Err(AccountError::Read),
            };
            let _lock = lock_file(&self.path).ok_or(AccountError::Busy)?;
            let now = self.read()?;
            let mut rows = match now.as_deref() {
                _ if unreadable && now != seen => continue,
                _ if unreadable => Vec::new(),
                None => Vec::new(),
                Some(file) => match header(file) {
                    Header::Newer => return Err(AccountError::Read),
                    Header::Ours(id) if id != key.id => continue,
                    _ => match open(file, ENTROPY, &key).and_then(|plain| parse(&plain)) {
                        Some(rows) => rows,
                        None if sign_in => {
                            unreadable = true;
                            Vec::new()
                        }
                        None => return Err(AccountError::Read),
                    },
                },
            };
            merge(&mut rows, accounts, removed);
            if rows.is_empty() {
                return match std::fs::remove_file(&self.path) {
                    Err(e) if e.kind() != ErrorKind::NotFound => Err(AccountError::Write),
                    _ => Ok(()),
                };
            }
            if unreadable {
                std::fs::copy(&self.path, beside(&self.path, ".old"))
                    .map_err(|_| AccountError::Write)?;
            }
            let plain = super::serialize(&rows).ok_or(AccountError::Write)?;
            let file = seal(&plain, ENTROPY, &key).ok_or(AccountError::Write)?;
            return write_private(&self.path, &file).map_err(|_| AccountError::Write);
        }
        Err(AccountError::Busy)
    }
}
