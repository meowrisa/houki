//! Live [`SendSink`] routing composer submissions through [`LiveBridge`] and
//! [`aaacord_session::SendPipeline`].

use crate::{
    composer::{SendRequest, SendSink},
    store::Store,
};
use gpui::{App, Entity};

/// Routes composed messages and edits through [`Store::live`] (`SendPipeline` + `SendPacer`).
pub struct LiveSink;

impl SendSink for LiveSink {
    fn submit(&self, store: &Entity<Store>, request: SendRequest, cx: &mut App) {
        store.update(cx, |store, cx| match request {
            SendRequest::Queued { room } => {
                while let Some(draft) = store
                    .workspace()
                    .room(&room)
                    .and_then(|r| r.send_queue.front().cloned())
                {
                    store.edit([], cx, |space, _| {
                        if let Some(r) = space.room_mut(&room) {
                            r.send_queue.pop_front();
                        }
                    });
                    store.live_send_draft(&room, draft, cx);
                }
            }
            SendRequest::Edit {
                room,
                message,
                text,
            } => {
                store.live_edit_message(&room, &message.id, text, cx);
            }
        });
    }
}
