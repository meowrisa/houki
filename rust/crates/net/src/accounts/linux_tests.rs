use super::*;
use std::os::unix::fs::PermissionsExt as _;
use std::sync::Arc;

fn mode(path: &Path) -> u32 {
    std::fs::metadata(path).unwrap().permissions().mode() & 0o777
}

fn copies(temp: &Temp) -> Vec<PathBuf> {
    temp.files()
        .iter()
        .filter(|name| name.ends_with(".old"))
        .map(|name| temp.0.join(name))
        .collect()
}

#[test]
fn file_and_folder_are_private_and_every_write_is_sealed_afresh() {
    let temp = Temp::new();
    std::fs::set_permissions(&temp.0, std::fs::Permissions::from_mode(0o755)).unwrap();
    let store = temp.store();
    let mika = account("1", "Mika", "offline-fixture-1");
    store.save(std::slice::from_ref(&mika), &[]).unwrap();
    assert_eq!((mode(store.path()), mode(&temp.0)), (0o600, 0o700));
    let first = std::fs::read(store.path()).unwrap();
    store.save(&[mika], &[]).unwrap();
    let second = std::fs::read(store.path()).unwrap();
    assert!(first.starts_with(b"HKAC\x01") && first[..21] == second[..21]);
    assert_ne!(first[21..45], second[21..45], "a fresh nonce");
}

#[test]
fn any_changed_byte_is_refused() {
    let temp = Temp::new();
    let store = temp.store();
    store.save(&[account("1", "Mika", "k")], &[]).unwrap();
    let file = std::fs::read(store.path()).unwrap();
    // The ends of the magic, version, key id, nonce and ciphertext with its tag.
    for at in [0, 3, 4, 5, 20, 21, 44, 45, file.len() - 1] {
        let mut changed = file.clone();
        changed[at] ^= 1;
        std::fs::write(store.path(), &changed).unwrap();
        // A changed key id names a key nobody has; a changed version may look newer.
        assert!(
            matches!(store.load(), Err(AccountError::Read | AccountError::NoKey)),
            "byte {at}"
        );
    }
    std::fs::write(store.path(), &file[..30]).unwrap();
    assert_eq!(store.load(), Err(AccountError::Read));
}

#[test]
fn a_locked_or_absent_keyring_changes_nothing() {
    let temp = Temp::new();
    let store = temp.store();
    for error in [AccountError::NoKeyring, AccountError::Locked] {
        temp.1.fail(Some(error));
        assert_eq!(store.load(), Ok(vec![]), "no file, no keyring needed");
        assert_eq!(store.save(&[], &["1"]), Ok(()));
        assert_eq!(store.save(&[account("1", "Mika", "k")], &[]), Err(error));
        assert_eq!(temp.files(), Vec::<String>::new(), "no plaintext fallback");
    }
    temp.1.fail(None);
    store.save(&[account("1", "Mika", "k")], &[]).unwrap();
    let file = std::fs::read(store.path()).unwrap();
    for error in [AccountError::NoKeyring, AccountError::Locked] {
        temp.1.fail(Some(error));
        assert_eq!(store.load(), Err(error));
        assert_eq!(store.save(&[account("2", "Rowan", "r")], &[]), Err(error));
        assert_eq!(store.save(&[], &["1"]), Err(error));
        assert_eq!(std::fs::read(store.path()).unwrap(), file);
    }
}

#[test]
fn a_lost_key_keeps_a_copy_and_takes_a_new_sign_in() {
    let temp = Temp::new();
    let store = temp.store();
    store.save(&[account("1", "Mika", "k")], &[]).unwrap();
    let old = std::fs::read(store.path()).unwrap();
    temp.1.forget();
    assert_eq!(store.load(), Err(AccountError::NoKey));
    assert_eq!(store.save(&[], &["1"]), Err(AccountError::NoKey));
    assert_eq!(std::fs::read(store.path()).unwrap(), old);
    store.save(&[account("2", "Rowan", "r")], &[]).unwrap();
    assert_eq!(ids(&store), ["2"]);
    let kept = copies(&temp);
    assert_eq!(kept.len(), 1);
    assert_eq!(std::fs::read(&kept[0]).unwrap(), old);
    assert_eq!(mode(&kept[0]), 0o600);
}

#[test]
fn a_damaged_file_keeps_a_copy_and_a_newer_one_is_left_alone() {
    let temp = Temp::new();
    let store = temp.store();
    std::fs::write(store.path(), b"garbage").unwrap();
    store.save(&[account("1", "Mika", "k")], &[]).unwrap();
    assert_eq!(ids(&store), ["1"]);
    assert_eq!(std::fs::read(&copies(&temp)[0]).unwrap(), b"garbage");

    let newer = b"HKAC\x02 something later";
    std::fs::write(store.path(), newer).unwrap();
    assert_eq!(store.load(), Err(AccountError::Read));
    assert_eq!(
        store.save(&[account("2", "Rowan", "r")], &[]),
        Err(AccountError::Read)
    );
    assert_eq!(std::fs::read(store.path()).unwrap(), newer);
    assert_eq!(copies(&temp).len(), 1);
}

#[test]
fn a_store_without_a_chosen_keyring_saves_nothing() {
    let temp = Temp::new();
    let store = AccountStore::beside(temp.0.join("workspace.json"));
    assert_eq!(
        store.save(&[account("1", "Mika", "k")], &[]),
        Err(AccountError::NoKeyring)
    );
    assert_eq!(temp.files(), Vec::<String>::new());
    let _: Arc<MemoryKeys> = temp.1.clone();
}

/// Against a real Secret Service. Only inside `dbus-run-session` with a throwaway keyring:
/// `HOUKI_KEYRING_STEP` picks the step, `HOUKI_KEYRING_DIR` holds the file between processes.
#[test]
#[ignore = "needs a private Secret Service"]
fn real_secret_service() {
    assert_eq!(
        std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref(),
        Ok("1"),
        "only inside a private session bus"
    );
    let dir = PathBuf::from(std::env::var_os("HOUKI_KEYRING_DIR").unwrap());
    let step = std::env::var("HOUKI_KEYRING_STEP").unwrap();
    let store =
        AccountStore::with_keys(dir.join("workspace.json.accounts"), Arc::new(SecretService));
    let started = std::time::Instant::now();
    let mika = account("1", "Mika", "offline-fixture-1");
    match step.as_str() {
        "save" => store.save(&[mika], &[]).unwrap(),
        "load" => assert_eq!(store.load(), Ok(vec![mika])),
        "add" => {
            store
                .save(&[account("2", "Rowan", "offline-fixture-2")], &[])
                .unwrap();
            assert_eq!(ids(&store), ["1", "2"]);
        }
        "print" => println!("load: {:?}", store.load().map(|rows| rows.len())),
        "print-save" => println!("save: {:?}", store.save(&[mika], &[])),
        "remove" => {
            store.save(&[], &["1", "2"]).unwrap();
            assert!(!store.path().exists());
        }
        other => panic!("unknown step {other}"),
    }
    println!("{step}: {:?}", started.elapsed());
}
