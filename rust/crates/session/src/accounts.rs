//! Account slots and an explicit-path wrapper around [`aaacord_net::accounts::AccountStore`].
//!
//! By design there is **no** default path constructor and no reference to
//! `%LOCALAPPDATA%\RelayDiscord`. Callers must always pass an explicit file path.

use aaacord_net::accounts::{AccountError, AccountStore, StoredAccount};
use aaacord_net::error::Rejection;
use aaacord_net::gateway::{GatewayError, can_retry};
use aaacord_net::secret::Secret;
use aaacord_state::Workspace;
use aaacord_types::Id;
use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// One known account tracked in memory.
/// Process-local drafts hold unsent composer text only — never edits, uploads, or disk state.
#[derive(Clone)]
pub struct AccountSlot {
    pub id: Id,
    pub name: String,
    pub handle: String,
    pub avatar: String,
    pub status: String,
    pub session_key: Option<Secret>,
    drafts: HashMap<Id, String>,
}

/// Redacted so account IDs, names, and tokens never enter logs.
impl std::fmt::Debug for AccountSlot {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountSlot")
            .field("has_session_key", &self.session_key.is_some())
            .field("draft_count", &self.drafts.len())
            .finish_non_exhaustive()
    }
}

impl AccountSlot {
    pub fn new(
        id: impl Into<Id>,
        name: impl Into<String>,
        handle: impl Into<String>,
        avatar: impl Into<String>,
        session_key: Option<Secret>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            handle: handle.into(),
            avatar: avatar.into(),
            status: "Inactive".into(),
            session_key,
            drafts: HashMap::new(),
        }
    }

    pub fn from_stored(row: StoredAccount) -> Self {
        Self {
            id: row.id.into(),
            name: row.name,
            handle: row.handle,
            avatar: row.avatar,
            status: "Inactive".into(),
            session_key: (!row.session_key.is_empty()).then_some(row.session_key),
            drafts: HashMap::new(),
        }
    }

    pub fn to_stored(&self) -> Option<StoredAccount> {
        let key = self.session_key.as_ref().filter(|k| !k.is_empty())?;
        Some(StoredAccount {
            id: self.id.to_string(),
            name: self.name.clone(),
            handle: self.handle.clone(),
            avatar: self.avatar.clone(),
            session_key: key.clone(),
        })
    }

    pub fn clear_drafts(&mut self) {
        self.drafts.clear();
    }

    /// Saves unsent plain text drafts from `workspace` for this account only.
    pub fn keep_drafts(&mut self, workspace: &Workspace) {
        if workspace.id() != &self.id {
            return;
        }
        for room in workspace.rooms() {
            let text = if room.edit.is_some() {
                &room.before_edit
            } else {
                &room.draft
            };
            if room.channel.access.send && !room.sending && !text.is_empty() {
                self.drafts.insert(room.channel.id.clone(), text.clone());
            } else {
                self.drafts.remove(&room.channel.id);
            }
        }
    }

    /// Restores saved plain text drafts into empty sendable rooms of `workspace`.
    pub fn restore_drafts(&mut self, workspace: &mut Workspace) {
        if workspace.id() != &self.id {
            return;
        }
        let ids: Vec<Id> = self.drafts.keys().cloned().collect();
        for id in ids {
            let can_restore = workspace
                .room(&id)
                .is_some_and(|r| r.channel.access.send && r.draft.is_empty());
            if can_restore
                && let Some(text) = self.drafts.remove(&id)
                && let Some(room) = workspace.room_mut(&id)
            {
                room.draft = text;
            }
        }
    }
}

/// Whether a saved session token should be cleared after a failure.
pub fn should_clear_session_key(
    rejection: Option<Rejection>,
    gateway_error: Option<GatewayError>,
) -> bool {
    rejection.is_some()
        || matches!(gateway_error, Some(GatewayError::Closed(code)) if !can_retry(code))
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AccountStoreError {
    #[error("An explicit accounts file path is required.")]
    EmptyPath,
    #[error("{0}")]
    Store(AccountError),
}

/// What a finished [`AccountsManager::save_job`] dropped from the file.
pub type Dropped = Vec<String>;

/// Manages saved accounts at an explicit path and runs blocking DPAPI, keyring and file I/O off
/// the UI thread.
pub struct AccountsManager {
    store: AccountStore,
    /// One job at a time, in the order they were made.
    turn: Arc<tokio::sync::Mutex<()>>,
    pub slots: Vec<AccountSlot>,
    removed: HashSet<String>,
}

impl std::fmt::Debug for AccountsManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AccountsManager")
            .field("slot_count", &self.slots.len())
            .field("removed_count", &self.removed.len())
            .finish_non_exhaustive()
    }
}

impl AccountsManager {
    /// Creates a manager bound to `explicit_path`. Refuses empty paths and never falls back to
    /// `%LOCALAPPDATA%\RelayDiscord`.
    pub fn new(explicit_path: impl Into<PathBuf>) -> Result<Self, AccountStoreError> {
        let path = explicit_path.into();
        if path.as_os_str().is_empty() {
            return Err(AccountStoreError::EmptyPath);
        }
        Ok(Self {
            store: AccountStore::new(path),
            turn: Arc::default(),
            slots: Vec::new(),
            removed: HashSet::new(),
        })
    }

    pub fn path(&self) -> &Path {
        self.store.path()
    }

    pub fn find(&self, id: &str) -> Option<&AccountSlot> {
        self.slots.iter().find(|s| &*s.id == id)
    }

    pub fn find_mut(&mut self, id: &str) -> Option<&mut AccountSlot> {
        self.slots.iter_mut().find(|s| &*s.id == id)
    }

    /// Loads saved accounts via `spawn_blocking`.
    pub async fn load(&mut self) -> Result<usize, AccountStoreError> {
        let rows = self.load_job().await?;
        self.removed.clear();
        self.slots = rows.into_iter().map(AccountSlot::from_stored).collect();
        Ok(self.slots.len())
    }

    /// Reads the file without borrowing the manager, for a keyring that may ask to be
    /// unlocked. Hand the result to [`Self::merge_loaded`].
    pub fn load_job(
        &self,
    ) -> impl Future<Output = Result<Vec<StoredAccount>, AccountStoreError>> + Send + 'static {
        let store = self.store.clone();
        let turn = self.turn.clone();
        async move {
            let _turn = turn.lock_owned().await;
            tokio::task::spawn_blocking(move || store.load())
                .await
                .map_err(|_| AccountStoreError::Store(AccountError::Read))?
                .map_err(AccountStoreError::Store)
        }
    }

    /// Adds what the file holds. Accounts added, changed or removed here since then win.
    pub fn merge_loaded(&mut self, rows: Vec<StoredAccount>) {
        let mut known = std::mem::take(&mut self.slots);
        for row in rows {
            if let Some(index) = known.iter().position(|s| *s.id == *row.id) {
                self.slots.push(known.remove(index));
            } else if !self.removed.contains(&row.id) {
                self.slots.push(AccountSlot::from_stored(row));
            }
        }
        self.slots.append(&mut known);
    }

    /// Marks an account removed and clears its key and unsent drafts.
    pub fn remove(&mut self, id: &str) -> Option<AccountSlot> {
        let index = self.slots.iter().position(|s| &*s.id == id)?;
        let mut slot = self.slots.remove(index);
        slot.session_key = None;
        slot.clear_drafts();
        self.removed.insert(id.to_owned());
        Some(slot)
    }

    /// Clears a slot's saved key (e.g. after rejection or non-retryable close code).
    pub fn clear_key(&mut self, id: &str, reason: impl Into<String>) {
        if let Some(slot) = self.find_mut(id) {
            slot.session_key = None;
            slot.clear_drafts();
            slot.status = reason.into();
        }
        self.removed.insert(id.to_owned());
    }

    /// Inserts or updates a slot in memory without writing to disk.
    pub fn upsert(&mut self, slot: AccountSlot) {
        self.removed.remove(&*slot.id);
        match self.slots.iter().position(|s| s.id == slot.id) {
            Some(index) => self.slots[index] = slot,
            None => self.slots.push(slot),
        }
    }

    /// Persists current accounts and removals via `spawn_blocking`.
    pub async fn persist(&mut self) -> Result<(), AccountStoreError> {
        let dropped = self.save_job().await?;
        self.saved(&dropped);
        Ok(())
    }

    /// Writes the accounts and removals as they are now, without borrowing the manager.
    /// Report success to [`Self::saved`]; a failed removal is retried by the next save.
    pub fn save_job(
        &self,
    ) -> impl Future<Output = Result<Dropped, AccountStoreError>> + Send + 'static {
        let store = self.store.clone();
        let turn = self.turn.clone();
        let rows: Vec<StoredAccount> = self
            .slots
            .iter()
            .filter_map(AccountSlot::to_stored)
            .collect();
        let removed: Vec<String> = self.removed.iter().cloned().collect();
        async move {
            let _turn = turn.lock_owned().await;
            tokio::task::spawn_blocking(move || {
                let refs: Vec<&str> = removed.iter().map(String::as_str).collect();
                store.save(&rows, &refs).map(|()| removed)
            })
            .await
            .map_err(|_| AccountStoreError::Store(AccountError::Write))?
            .map_err(AccountStoreError::Store)
        }
    }

    pub fn saved(&mut self, dropped: &[String]) {
        for id in dropped {
            self.removed.remove(id);
        }
    }
}
