//! Fake accounts in a fresh temp directory only. On Linux the keys stay in memory.

use super::*;

struct Temp(
    PathBuf,
    #[cfg(target_os = "linux")] std::sync::Arc<MemoryKeys>,
);

impl Temp {
    fn new() -> Self {
        let dir = std::env::temp_dir().join(format!(
            "aaacord-accounts-{}",
            uuid::Uuid::new_v4().simple()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        Self(
            dir,
            #[cfg(target_os = "linux")]
            std::sync::Arc::default(),
        )
    }

    #[cfg(windows)]
    fn store(&self) -> AccountStore {
        AccountStore::beside(self.0.join("workspace.json"))
    }

    #[cfg(target_os = "linux")]
    fn store(&self) -> AccountStore {
        AccountStore::with_keys(self.0.join("workspace.json.accounts"), self.1.clone())
    }

    /// Protects arbitrary content the way the store would.
    #[cfg(windows)]
    fn protect(&self, plain: &[u8]) -> Vec<u8> {
        sys::protect(plain, ENTROPY).unwrap().to_vec()
    }

    #[cfg(target_os = "linux")]
    fn protect(&self, plain: &[u8]) -> Vec<u8> {
        keyring::seal(plain, ENTROPY, &self.1.current().unwrap()).unwrap()
    }

    /// Whether `file` opens with this entropy.
    #[cfg(windows)]
    fn opens_with(&self, file: &[u8], entropy: &[u8]) -> bool {
        sys::unprotect(file, entropy).is_some()
    }

    #[cfg(target_os = "linux")]
    fn opens_with(&self, file: &[u8], entropy: &[u8]) -> bool {
        keyring::open(file, entropy, &self.1.current().unwrap()).is_some()
    }

    fn files(&self) -> Vec<String> {
        std::fs::read_dir(&self.0)
            .unwrap()
            .map(|e| e.unwrap().file_name().to_string_lossy().into_owned())
            .collect()
    }
}

impl Drop for Temp {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

fn account(id: &str, name: &str, key: &str) -> StoredAccount {
    StoredAccount {
        id: id.into(),
        name: name.into(),
        handle: name.to_lowercase(),
        avatar: String::new(),
        session_key: key.into(),
    }
}

fn ids(store: &AccountStore) -> Vec<String> {
    store.load().unwrap().into_iter().map(|a| a.id).collect()
}

#[test]
fn round_trip_is_encrypted_and_atomic() {
    let temp = Temp::new();
    let store = temp.store();
    assert!(store.path().ends_with("workspace.json.accounts"));
    assert_eq!(store.load(), Ok(vec![]));
    let mika = account("1", "Mika", "offline-fixture-1");
    store.save(std::slice::from_ref(&mika), &[]).unwrap();
    assert_eq!(store.load(), Ok(vec![mika.clone()]));
    let raw = std::fs::read(store.path()).unwrap();
    assert!(!raw.windows(7).any(|w| w == b"offline") && !raw.windows(4).any(|w| w == b"Mika"));
    assert_eq!(
        temp.files(),
        ["workspace.json.accounts"],
        "no temp file left behind"
    );
    assert!(!format!("{mika:?}").contains("offline") && !format!("{mika:?}").contains("Mika"));
}

/// Saved-account JSON bytes including malformed rows that should be skipped.
#[test]
fn reads_the_csharp_format() {
    let temp = Temp::new();
    let store = temp.store();
    let json = concat!(
        r#"[{"Id":"1","Name":"Mika","Handle":null,"Avatar":null,"SessionKey":"offline-fixture-1","Extra":1},"#,
        r#"null,{"Id":"demo","Name":"x","SessionKey":"k"},{"Id":"2","Name":"","SessionKey":"k"},{"Id":"3","Name":"n","SessionKey":""}]"#
    );
    std::fs::write(store.path(), temp.protect(json.as_bytes())).unwrap();
    let rows = store.load().unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(
        (
            rows[0].name.as_str(),
            rows[0].handle.as_str(),
            rows[0].session_key.expose()
        ),
        ("Mika", "", "offline-fixture-1")
    );
    let written = serialize(&rows).unwrap();
    // Key order depends on serde_json's `preserve_order`, which a workspace build enables.
    assert_eq!(
        serde_json::from_slice::<Value>(&written).unwrap(),
        serde_json::from_str::<Value>(
            r#"[{"Avatar":"","Handle":"","Id":"1","Name":"Mika","SessionKey":"offline-fixture-1"}]"#
        )
        .unwrap()
    );
    // Another entropy cannot read it.
    let file = std::fs::read(store.path()).unwrap();
    assert!(temp.opens_with(&file, ENTROPY) && !temp.opens_with(&file, b"other"));
}

#[test]
fn saves_merge_across_instances() {
    let temp = Temp::new();
    let (first, second) = (temp.store(), temp.store());
    first.save(&[account("1", "Mika", "a")], &[]).unwrap();
    second.save(&[account("2", "Rowan", "b")], &[]).unwrap();
    assert_eq!(ids(&first), ["1", "2"]);
    first.save(&[account("1", "Mika", "c")], &[]).unwrap();
    assert_eq!(second.load().unwrap()[0].session_key.expose(), "c");
    second.save(&[account("2", "Rowan", "")], &[]).unwrap();
    assert_eq!(ids(&first), ["1"]);
    first.save(&[], &["1"]).unwrap();
    assert_eq!(
        temp.files(),
        Vec::<String>::new(),
        "the empty store removes its file"
    );
}

#[test]
fn concurrent_saves_keep_every_account() {
    let temp = Temp::new();
    let threads: Vec<_> = (1..=8)
        .map(|i| {
            let store = temp.store();
            // A slow disk can keep a writer waiting past the lock's limit.
            std::thread::spawn(move || {
                loop {
                    match store.save(&[account(&i.to_string(), "n", "k")], &[]) {
                        Err(AccountError::Busy) => {}
                        done => return done,
                    }
                }
            })
        })
        .collect();
    for thread in threads {
        thread.join().unwrap().unwrap();
    }
    assert_eq!(ids(&temp.store()).len(), 8);
}

#[test]
fn unreadable_file_is_never_overwritten() {
    let temp = Temp::new();
    let store = temp.store();
    for content in [b"not protected".to_vec(), temp.protect(b"{\"Id\":1}")] {
        std::fs::write(store.path(), &content).unwrap();
        assert_eq!(store.load(), Err(AccountError::Read));
        assert_eq!(store.save(&[], &["1"]), Err(AccountError::Read));
        // Linux lets a new sign-in replace it and keeps a copy; see `linux`.
        #[cfg(windows)]
        assert_eq!(
            store.save(&[account("1", "Mika", "k")], &[]),
            Err(AccountError::Read)
        );
        assert_eq!(std::fs::read(store.path()).unwrap(), content);
    }
}

#[test]
fn lock_is_shared_and_held() {
    let temp = Temp::new();
    let store = temp.store();
    #[cfg(windows)]
    let held = sys::lock_file(store.path()).unwrap();
    #[cfg(target_os = "linux")]
    let held = keyring::lock_file(store.path()).unwrap();
    let other = temp.store();
    let blocked = std::thread::spawn(move || other.save(&[account("1", "n", "k")], &[]))
        .join()
        .unwrap();
    assert_eq!(blocked, Err(AccountError::Busy));
    drop(held);
    store.save(&[account("1", "n", "k")], &[]).unwrap();
}

#[cfg(windows)]
#[test]
fn lock_is_named_for_the_path() {
    let name = sys::lock_name(Temp::new().store().path()).unwrap();
    assert!(name.starts_with("Local\\RelayFile-") && name.len() == "Local\\RelayFile-".len() + 32);
}

/// Expected value computed with the C# expression for this exact path.
#[cfg(windows)]
#[test]
fn lock_name_matches_dotnet() {
    let name = sys::lock_name(Path::new(r"C:\aaacord-fixture\workspace.json.accounts")).unwrap();
    assert_eq!(name, "Local\\RelayFile-6596D7FD531D925AC1E52E577C11B1BB");
}

#[cfg(target_os = "linux")]
#[path = "linux_tests.rs"]
mod linux;
