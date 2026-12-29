//! The one place a composed message leaves the composer. The demo appends it
//! locally; live sessions use the store's paced send queue instead of [`DemoSink`].

use crate::store::{MessageChange, Store, StoreEvent};
use aaacord_content::plain::safe_preview;
use aaacord_state::workspace::{QueuedSend, UploadSource};
use aaacord_types::{Attachment, Id, Post};
use chrono::Utc;
use gpui::{App, Entity};
use std::sync::Arc;

/// What the composer asks to have delivered.
#[derive(Clone, Debug)]
pub enum SendRequest {
    /// Drain `Room::send_queue`, which the composer has just filled.
    Queued { room: Id },
    /// Replace the text of one of the account's own messages.
    Edit {
        room: Id,
        message: Arc<Post>,
        text: String,
    },
}

/// Delivers composed messages.
///
/// The live implementation **must** pace every send with
/// [`aaacord_state::pacing::SendPacer`] before it reaches the network, ask for
/// the first-send confirmation, create the draft nonce, reuse it after an
/// uncertain result, and hand a failed message back with `Room::restore_draft`.
/// Nothing in this crate sends live traffic yet.
pub trait SendSink {
    fn submit(&self, store: &Entity<Store>, request: SendRequest, cx: &mut App);
}

/// The local demo: the message is saved in the workspace and goes nowhere.
pub struct DemoSink;

/// 100 ns ticks since year 1, the id shape of the C# demo, so it sorts last.
fn local_id() -> Id {
    let now = Utc::now();
    let ticks = 621_355_968_000_000_000i128 + i128::from(now.timestamp_micros()) * 10;
    ticks.to_string().into()
}

fn post_of(send: &QueuedSend) -> Post {
    let text = match &send.sticker {
        Some(sticker) if send.text.is_empty() => format!("[Sticker: {}]", sticker.name),
        _ => send.text.clone(),
    };
    let mut post = Post::new(local_id(), aaacord_types::DEMO_ID, "You", text, Utc::now());
    if let Some(reply) = &send.reply {
        post.reply_to = Some(reply.id.clone());
        post.quote = Some(format!("{}   {}", reply.author, safe_preview(&reply.text)).into());
    }
    post.attachments = send
        .uploads
        .iter()
        .map(|upload| Attachment {
            name: upload.file_name().into(),
            description: upload.description.clone(),
            size: upload.size,
            duration: match upload.source {
                UploadSource::Memo { seconds, .. } => seconds,
                _ => 0.,
            },
            content_type: if upload.is_memo() {
                "audio/ogg".into()
            } else {
                "".into()
            },
            ..Default::default()
        })
        .collect();
    post.stickers = send.sticker.iter().cloned().collect();
    if send.silent {
        post.flags |= Post::FLAG_SILENT;
    }
    post
}

impl SendSink for DemoSink {
    fn submit(&self, store: &Entity<Store>, request: SendRequest, cx: &mut App) {
        store.update(cx, |store, cx| match request {
            SendRequest::Queued { room } => {
                while let Some(send) = store
                    .workspace()
                    .room(&room)
                    .and_then(|r| r.send_queue.front().cloned())
                {
                    let post = post_of(&send);
                    let id = post.id.clone();
                    let added = StoreEvent::Messages {
                        room: room.clone(),
                        change: MessageChange::Added(id.clone()),
                    };
                    store.edit(
                        [added, StoreEvent::Composer(room.clone())],
                        cx,
                        |space, _| {
                            let Some(room) = space.room_mut(&room) else {
                                return;
                            };
                            room.send_queue.pop_front();
                            if room.at_latest && room.add(post) {
                                room.channel.last_id = Some(id);
                            }
                        },
                    );
                }
            }
            SendRequest::Edit {
                room,
                message,
                text,
            } => {
                let settings = store.settings();
                let log = settings.message_log && settings.log_edits;
                let updated = StoreEvent::Messages {
                    room: room.clone(),
                    change: MessageChange::Updated(message.id.clone()),
                };
                store.edit(
                    [updated, StoreEvent::Composer(room.clone())],
                    cx,
                    |space, _| {
                        let Some(room) = space.room_mut(&room) else {
                            return;
                        };
                        let Some(current) = room.message(&message.id) else {
                            return;
                        };
                        let mut next = (**current).clone();
                        if log && *next.text != *text {
                            next.history.push(next.text.clone());
                        }
                        next.text = text.into();
                        next.edited = true;
                        room.update(next);
                        if room.edit.as_ref().is_some_and(|e| e.id == message.id) {
                            room.finish_edit();
                        }
                    },
                );
            }
        });
    }
}
