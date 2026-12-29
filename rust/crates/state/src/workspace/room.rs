//! A channel plus everything the client keeps about it while running.

use aaacord_types::{
    Channel, FRIENDS_ID, Id, NOTIFICATIONS_ID, Post, RoomKind, Sticker, Text, VoiceMember,
    compare_ids,
};
use indexmap::IndexMap;
use std::collections::{HashSet, VecDeque};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::SystemTime;

/// Messages kept per room.
pub const MESSAGE_LIMIT: usize = 2000;
pub const UPLOAD_LIMIT: usize = 10;
pub const UPLOAD_MAX_FILE: u64 = 20 * 1024 * 1024;
pub const UPLOAD_MAX_TOTAL: u64 = 24 * 1024 * 1024;

/// Where a staged attachment's bytes come from. This crate never reads them.
#[derive(Clone, Debug, PartialEq)]
pub enum UploadSource {
    /// The size and modification time recorded when picked, to detect a changed file.
    File {
        path: PathBuf,
        modified: Option<SystemTime>,
    },
    /// A pasted image.
    Clipboard(Arc<[u8]>),
    /// A recorded voice message.
    Memo {
        data: Arc<[u8]>,
        seconds: f64,
        waveform: Arc<[u8]>,
    },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Upload {
    pub name: Text,
    pub description: Text,
    pub spoiler: bool,
    pub size: u64,
    pub source: UploadSource,
}

impl Upload {
    /// The name sent to Discord.
    pub fn file_name(&self) -> String {
        if self.spoiler {
            format!("SPOILER_{}", self.name)
        } else {
            self.name.to_string()
        }
    }

    pub fn is_memo(&self) -> bool {
        matches!(self.source, UploadSource::Memo { .. })
    }

    /// Checks the per-message limits.
    pub fn validate(files: &[Upload]) -> Result<(), &'static str> {
        if files.len() > UPLOAD_LIMIT
            || files.iter().map(|f| f.size).sum::<u64>() > UPLOAD_MAX_TOTAL
        {
            return Err("A message can include up to 10 files and 24 MiB in total.");
        }
        Ok(())
    }
}

/// A message handed to the send queue.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct QueuedSend {
    pub text: String,
    pub reply: Option<Arc<Post>>,
    pub uploads: Vec<Upload>,
    pub sticker: Option<Sticker>,
    pub silent: bool,
    pub nonce: Option<Text>,
}

/// One channel, DM, thread or local page.
#[derive(Clone, Debug)]
pub struct Room {
    pub channel: Channel,
    /// The owning group. Set when the room is added to a workspace.
    pub group_id: Id,
    pub group_name: Text,
    /// Oldest first, unique ids, at most [`MESSAGE_LIMIT`]. Mutate through the methods.
    pub messages: Vec<Arc<Post>>,
    /// Voice participants by user id, in arrival order.
    pub listeners: IndexMap<Id, VoiceMember>,
    pub unread: u32,
    pub draft: String,
    pub reply: Option<Arc<Post>>,
    pub edit: Option<Arc<Post>>,
    /// The draft set aside while editing.
    pub before_edit: String,
    pub uploads: Vec<Upload>,
    pub sticker: Option<Sticker>,
    pub silent: bool,
    pub loaded: bool,
    pub loading: bool,
    pub history_end: bool,
    /// False while showing older history around a jumped-to message.
    pub at_latest: bool,
    /// Ids deleted while a history request was in flight.
    pub deleted_while_loading: Option<HashSet<Id>>,
    pub sending: bool,
    pub send_nonce: Option<Text>,
    pub send_queue: VecDeque<QueuedSend>,
    /// Set by the running send queue; raised to stop it.
    pub send_cancel: Option<Arc<AtomicBool>>,
    pub has_call: bool,
    pub ringing: bool,
}

impl Room {
    pub fn new(channel: Channel) -> Self {
        Self {
            channel,
            group_id: "".into(),
            group_name: "".into(),
            messages: Vec::new(),
            listeners: IndexMap::new(),
            unread: 0,
            draft: String::new(),
            reply: None,
            edit: None,
            before_edit: String::new(),
            uploads: Vec::new(),
            sticker: None,
            silent: false,
            loaded: false,
            loading: false,
            history_end: false,
            at_latest: true,
            deleted_while_loading: None,
            sending: false,
            send_nonce: None,
            send_queue: VecDeque::new(),
            send_cancel: None,
            has_call: false,
            ringing: false,
        }
    }

    pub(crate) fn page(id: &str, name: &str) -> Self {
        let mut channel = Channel::new(id, name, RoomKind::Page);
        channel.access.join = false;
        channel.access.send = false;
        channel.access.history = false;
        let mut room = Self::new(channel);
        room.group_name = "aaacord".into();
        room.loaded = true;
        room
    }

    pub fn id(&self) -> &Id {
        &self.channel.id
    }

    /// Friends and Notifications have no channel behind them.
    pub fn is_page(&self) -> bool {
        Self::is_page_id(&self.channel.id)
    }

    /// Whether `id` is a page of the app rather than a conversation. Pages cannot be a
    /// favorite, be marked read and so on.
    pub fn is_page_id(id: &str) -> bool {
        matches!(id, FRIENDS_ID | NOTIFICATIONS_ID)
    }

    /// The title shown on tabs: `#name` for text channels, the bare name otherwise.
    pub fn label(&self) -> Text {
        if self.channel.kind.is_dm() || self.channel.kind.is_voice() || self.is_page() {
            self.channel.name.clone()
        } else {
            format!("#{}", self.channel.name).into()
        }
    }

    pub fn memo_staged(&self) -> bool {
        matches!(self.uploads.as_slice(), [only] if only.is_memo())
    }

    pub fn message(&self, id: &str) -> Option<&Arc<Post>> {
        self.position(id).map(|index| &self.messages[index])
    }

    pub fn position(&self, id: &str) -> Option<usize> {
        self.messages
            .binary_search_by(|p| compare_ids(&p.id, id))
            .ok()
    }

    /// Inserts in id order, ignoring a duplicate id and dropping the oldest past the limit.
    /// Returns whether the message is now in the room.
    pub fn add(&mut self, post: impl Into<Arc<Post>>) -> bool {
        let post = post.into();
        // New messages nearly always belong at the end.
        let index = match self.messages.last() {
            Some(last) if compare_ids(&last.id, &post.id).is_ge() => {
                match self
                    .messages
                    .binary_search_by(|p| compare_ids(&p.id, &post.id))
                {
                    Ok(_) => return false,
                    Err(index) => index,
                }
            }
            _ => self.messages.len(),
        };
        if self.messages.len() >= MESSAGE_LIMIT {
            if index == 0 {
                return false;
            }
            self.messages.remove(0);
            self.messages.insert(index - 1, post);
        } else {
            self.messages.insert(index, post);
        }
        true
    }

    /// Replaces the message with the same id.
    pub fn update(&mut self, post: impl Into<Arc<Post>>) -> bool {
        let post = post.into();
        let Some(index) = self.position(&post.id) else {
            return false;
        };
        self.messages[index] = post;
        true
    }

    fn note_deletion(&mut self, id: &str) {
        if self.loading {
            self.deleted_while_loading
                .get_or_insert_default()
                .insert(id.into());
        }
    }

    /// Removes a deleted message, keeping a late history page from bringing it back.
    pub fn remove(&mut self, id: &str) -> Option<Arc<Post>> {
        self.note_deletion(id);
        self.position(id).map(|index| self.messages.remove(index))
    }

    /// Keeps a deleted message visible for the message log.
    pub fn mark_deleted(&mut self, id: &str) -> bool {
        self.note_deletion(id);
        let Some(index) = self.position(id) else {
            return false;
        };
        Arc::make_mut(&mut self.messages[index]).deleted = true;
        true
    }

    /// Folds a history page (oldest first) into the room. `snapshot` is the message list
    /// taken when the request started: anything added or replaced since then wins over the
    /// page. `older` prepends; otherwise the page replaces what was loaded.
    pub fn merge_history(
        &mut self,
        history: impl IntoIterator<Item = Post>,
        snapshot: &[Arc<Post>],
        older: bool,
    ) {
        let initial: IndexMap<&str, &Arc<Post>> = snapshot.iter().map(|p| (&*p.id, p)).collect();
        let arrived: Vec<Arc<Post>> = self
            .messages
            .iter()
            .filter(|p| initial.get(&*p.id).is_none_or(|old| !Arc::ptr_eq(old, p)))
            .cloned()
            .collect();
        let changed: HashSet<&str> = arrived.iter().map(|p| &*p.id).collect();
        let deleted = self.deleted_while_loading.as_ref();
        let mut available: Vec<Post> = history
            .into_iter()
            .filter(|p| !deleted.is_some_and(|d| d.contains(&p.id)) && !changed.contains(&*p.id))
            .collect();
        if older {
            let room = MESSAGE_LIMIT.saturating_sub(self.messages.len());
            available.drain(..available.len().saturating_sub(room));
            for post in available {
                self.add(post);
            }
            return;
        }
        self.messages.clear();
        for post in available {
            self.add(post);
        }
        for post in arrived {
            self.add(post);
        }
        self.at_latest = true;
    }

    /// Asks a running send queue to stop.
    pub fn cancel_send(&self) {
        if let Some(cancel) = &self.send_cancel {
            cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Moves the composer's contents into the send queue and clears the composer.
    pub fn queue_draft(&mut self, nonce: Option<Text>) {
        self.send_queue.push_back(QueuedSend {
            text: std::mem::take(&mut self.draft),
            reply: self.reply.take(),
            uploads: std::mem::take(&mut self.uploads),
            sticker: self.sticker.take(),
            silent: std::mem::take(&mut self.silent),
            nonce,
        });
        self.send_nonce = None;
    }

    /// Returns a failed send to the composer, unless the user has started another message.
    pub fn restore_draft(&mut self, send: QueuedSend) -> bool {
        if !self.draft.is_empty()
            || !self.uploads.is_empty()
            || self.sticker.is_some()
            || self.reply.is_some()
        {
            return false;
        }
        self.draft = send.text;
        self.reply = send.reply;
        self.uploads = send.uploads;
        self.sticker = send.sticker;
        self.silent = send.silent;
        self.send_nonce = send.nonce;
        true
    }

    /// Starts editing a message, setting the draft aside.
    pub fn begin_edit(&mut self, message: Arc<Post>) {
        if self.edit.is_none() {
            self.before_edit = std::mem::take(&mut self.draft);
        }
        self.draft = message.text.to_string();
        self.edit = Some(message);
    }

    pub fn finish_edit(&mut self) {
        self.edit = None;
        self.draft = std::mem::take(&mut self.before_edit);
    }

    /// Frees the loaded messages; they are fetched again on the next visit.
    pub(crate) fn evict(&mut self) {
        self.messages = Vec::new();
        self.loaded = false;
    }

    /// Drops everything kept about a room that is going away.
    pub(crate) fn clear(&mut self) {
        self.cancel_send();
        self.messages = Vec::new();
        self.draft.clear();
        self.before_edit.clear();
        self.reply = None;
        self.edit = None;
        self.uploads.clear();
        self.sticker = None;
        self.send_queue.clear();
        self.listeners.clear();
    }
}
