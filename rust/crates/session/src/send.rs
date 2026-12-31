//! Paced live send pipeline wired to [`aaacord_state::pacing::SendPacer`].
//!
//! Enforces:
//! - First-send confirmation per account (`SendPacer::needs_first_confirmation`).
//! - Pacing delay before every live send (`SendPacer::delay`).
//! - Draft nonce generation and reuse after `Error::Uncertain` (`SendPacer::retry`).
//! - Failed draft restoration via [`Room::restore_draft`].
//! - Immediate session stop (never retried) on `Error::SessionRejected`.
//! - Uploads, replies, edits, deletes, reactions, silent flag, and `allowed_mentions`.

use aaacord_content::parse::parse_post;
use aaacord_net::api::{ActivityInviteDraft, Draft, Upload as NetUpload, VoiceMemo, new_nonce};
use aaacord_net::error::{Error, Rejection};
use aaacord_net::rest::Session;
use aaacord_state::pacing::{Retry, SendPacer, first_send_prompt, send_signature};
use aaacord_state::workspace::{QueuedSend, Room, Upload, UploadSource};
use aaacord_types::activity::InviteKind;
use aaacord_types::{Id, Post, Reaction};
use chrono::{DateTime, Utc};
use serde_json::Value;
use std::time::Duration;
use tokio::sync::watch;

/// Outcome of attempting to send one queued draft through [`SendPipeline`].
#[derive(Clone, Debug, PartialEq)]
pub enum SendOutcome {
    Sent(Box<Post>),
    NeedsFirstConfirmation {
        prompt: String,
    },
    WaitBeforeRetry {
        reason: &'static str,
    },
    Declined {
        status: u16,
        code: Option<i64>,
        message: String,
        restored: bool,
    },
    Uncertain {
        reason: String,
        nonce: Id,
        restored: bool,
    },
    SessionRejected {
        rejection: Rejection,
        message: &'static str,
        restored: bool,
    },
    RateLimited {
        retry_after: Duration,
        local: bool,
        restored: bool,
    },
    Invalid {
        message: &'static str,
        restored: bool,
    },
    Canceled {
        restored: bool,
    },
    Offline,
}

/// Outcome of edit, delete, or reaction operations.
#[derive(Clone, Debug, PartialEq)]
pub enum MutationOutcome<T> {
    Ok(T),
    SessionRejected {
        rejection: Rejection,
        message: &'static str,
    },
    Declined {
        status: u16,
        code: Option<i64>,
        message: String,
    },
    RateLimited {
        retry_after: Duration,
        local: bool,
    },
    Uncertain {
        reason: String,
    },
    Invalid {
        message: &'static str,
    },
    Offline,
}

/// Computes the `allowed_mentions` payload for outgoing text (mirrors `content::compose`).
pub fn outgoing_allowed_mentions(text: &str) -> Value {
    aaacord_content::compose::allowed_mentions(text)
}

/// Converts a staged state [`Upload`] into a network [`NetUpload`].
pub fn convert_upload(upload: &Upload) -> Result<NetUpload, Error> {
    const CHANGED: Error = Error::Invalid("An attachment changed. Remove it and select it again.");
    let mut converted = match &upload.source {
        UploadSource::File { path, modified } => {
            let file = NetUpload::file(path)?;
            if file.size() != upload.size {
                return Err(CHANGED);
            }
            if let Some(expected) = modified {
                let actual = std::fs::metadata(path).ok().and_then(|m| m.modified().ok());
                if actual.as_ref() != Some(expected) {
                    return Err(CHANGED);
                }
            }
            file
        }
        UploadSource::Clipboard(bytes) => {
            NetUpload::bytes(upload.name.to_string(), bytes.to_vec())?
        }
        UploadSource::Memo {
            data,
            seconds,
            waveform,
        } => NetUpload::voice_memo(
            data.to_vec(),
            VoiceMemo {
                seconds: *seconds,
                waveform: waveform.to_vec(),
            },
        )?,
    };
    converted.description = upload.description.to_string();
    converted.spoiler = upload.spoiler;
    if upload.source.is_file_like() && !upload.name.is_empty() {
        converted.rename(upload.name.to_string());
    }
    Ok(converted)
}

trait UploadSourceExt {
    fn is_file_like(&self) -> bool;
}

impl UploadSourceExt for UploadSource {
    fn is_file_like(&self) -> bool {
        !matches!(self, Self::Memo { .. })
    }
}

/// Content signature used for nonce reuse across `Error::Uncertain`.
pub fn draft_signature(draft: &QueuedSend) -> String {
    send_signature(
        &draft.text,
        draft.reply.as_ref().map(|p| &*p.id),
        draft.sticker.as_ref().map(|s| &*s.id),
        draft.uploads.iter().map(|u| {
            let memo = match &u.source {
                UploadSource::Memo { seconds, .. } => Some(*seconds),
                _ => None,
            };
            (&*u.name, u.size, &*u.description, u.spoiler, memo)
        }),
    )
}

/// Paced live send controller owning a single account's [`SendPacer`].
#[derive(Default)]
pub struct SendPipeline {
    pacer: SendPacer,
}

impl std::fmt::Debug for SendPipeline {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SendPipeline")
            .field(
                "needs_first_confirmation",
                &self.pacer.needs_first_confirmation(),
            )
            .finish()
    }
}

impl SendPipeline {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn pacer(&self) -> &SendPacer {
        &self.pacer
    }

    pub fn pacer_mut(&mut self) -> &mut SendPacer {
        &mut self.pacer
    }

    pub fn needs_first_confirmation(&self) -> bool {
        self.pacer.needs_first_confirmation()
    }

    pub fn confirm_first_send(&mut self) {
        self.pacer.confirm_first_send();
    }

    pub fn reset(&mut self) {
        self.pacer.reset();
    }

    /// Prepares a queued draft for live sending: checks unconfirmed nonce reuse,
    /// enforces first-send confirmation, and computes a fresh nonce when needed.
    pub fn prepare_live_draft(
        &mut self,
        room_id: &str,
        room_label: &str,
        account_name: &str,
        draft: &mut QueuedSend,
        now: DateTime<Utc>,
    ) -> Result<String, SendOutcome> {
        let signature = draft_signature(draft);
        let nonce = match self.pacer.retry(room_id, now, &signature) {
            Retry::Wait(reason) => return Err(SendOutcome::WaitBeforeRetry { reason }),
            Retry::Reuse(existing) => existing.to_string(),
            Retry::Fresh => draft
                .nonce
                .as_deref()
                .filter(|n| !n.is_empty())
                .map_or_else(new_nonce, str::to_owned),
        };
        if self.pacer.needs_first_confirmation() {
            return Err(SendOutcome::NeedsFirstConfirmation {
                prompt: first_send_prompt(account_name, room_label),
            });
        }
        draft.nonce = Some(nonce.into());
        Ok(signature)
    }

    /// Waits out any required pacing delay, then sends one draft through `session`.
    /// On failure, restores the draft to `room` via [`Room::restore_draft`] and clears
    /// any remaining queued messages in `room.send_queue`.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_queued(
        &mut self,
        session: &Session,
        room: &mut Room,
        account_name: &str,
        mut draft: QueuedSend,
        now_fn: impl Fn() -> DateTime<Utc>,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> SendOutcome {
        if session.ended() {
            let restored = room.restore_draft(draft);
            return match session.rejection() {
                Some(rejection) => SendOutcome::SessionRejected {
                    rejection,
                    message: rejection.reason(),
                    restored,
                },
                None => SendOutcome::Invalid {
                    message: "Session closed.",
                    restored,
                },
            };
        }

        let room_id = room.channel.id.clone();
        let room_label = room.label();
        let signature = match self.prepare_live_draft(
            &room_id,
            &room_label,
            account_name,
            &mut draft,
            now_fn(),
        ) {
            Ok(sig) => sig,
            Err(outcome) => {
                // Keep the draft in the composer when waiting for confirmation or retry cooldown.
                room.restore_draft(draft);
                return outcome;
            }
        };

        let delay = self.pacer.delay(&room_id, now_fn(), &draft.text);
        if !delay.is_zero() {
            let canceled = match cancel {
                Some(rx) => tokio::select! {
                    biased;
                    _ = rx.changed() => true,
                    () = tokio::time::sleep(delay) => false,
                },
                None => {
                    tokio::time::sleep(delay).await;
                    false
                }
            };
            if canceled || session.ended() {
                let restored = room.restore_draft(draft);
                return if let Some(rejection) = session.rejection() {
                    SendOutcome::SessionRejected {
                        rejection,
                        message: rejection.reason(),
                        restored,
                    }
                } else {
                    SendOutcome::Canceled { restored }
                };
            }
        }

        let net_uploads = match draft
            .uploads
            .iter()
            .map(convert_upload)
            .collect::<Result<Vec<_>, _>>()
        {
            Ok(uploads) => uploads,
            Err(err) => {
                let restored = room.restore_draft(draft);
                return SendOutcome::Invalid {
                    message: match err {
                        Error::Invalid(msg) => msg,
                        _ => "Invalid attachment.",
                    },
                    restored,
                };
            }
        };

        let nonce = draft
            .nonce
            .as_deref()
            .filter(|n| !n.is_empty())
            .map_or_else(new_nonce, str::to_owned);
        let net_draft = Draft {
            content: draft.text.clone(),
            reply_to: draft.reply.as_ref().map(|p| p.id.clone()),
            uploads: net_uploads,
            sticker: draft.sticker.as_ref().map(|s| s.id.clone()),
            silent: draft.silent,
            nonce: nonce.clone(),
        };

        let guild = room.channel.guild_id.as_deref();
        match session.send(&room_id, guild, &net_draft).await {
            Ok(value) => {
                let delivered_at = now_fn();
                self.pacer.record(&room_id, delivered_at, &draft.text);
                match parse_post(&value) {
                    Ok(post) => {
                        if room.at_latest {
                            room.add(post.clone());
                        }
                        SendOutcome::Sent(Box::new(post))
                    }
                    Err(_) => {
                        // The HTTP request succeeded; do not report as unsent or retry blindly.
                        let nonce_id: Id = nonce.into();
                        self.pacer.record_unconfirmed(
                            &room_id,
                            delivered_at,
                            signature,
                            nonce_id.clone(),
                        );
                        SendOutcome::Uncertain {
                            reason: "Unexpected response from Discord.".to_owned(),
                            nonce: nonce_id,
                            restored: false,
                        }
                    }
                }
            }
            Err(Error::SessionRejected(rejection)) => {
                // Immediately stop the session; never retry after a challenge/rejection.
                session.close();
                room.send_queue.clear();
                let restored = room.restore_draft(draft);
                SendOutcome::SessionRejected {
                    rejection,
                    message: rejection.reason(),
                    restored,
                }
            }
            Err(Error::Rejected { status, code }) => {
                let message = Error::Rejected { status, code }.to_string();
                room.send_queue.clear();
                let restored = room.restore_draft(draft);
                SendOutcome::Declined {
                    status,
                    code,
                    message,
                    restored,
                }
            }
            Err(Error::RateLimited { retry_after, local }) => {
                room.send_queue.clear();
                let restored = room.restore_draft(draft);
                SendOutcome::RateLimited {
                    retry_after,
                    local,
                    restored,
                }
            }
            Err(Error::Invalid(message)) => {
                room.send_queue.clear();
                let restored = room.restore_draft(draft);
                SendOutcome::Invalid { message, restored }
            }
            Err(err @ Error::Uncertain(_)) => {
                let nonce_id: Id = nonce.into();
                self.pacer
                    .record_unconfirmed(&room_id, now_fn(), signature, nonce_id.clone());
                room.send_queue.clear();
                let restored = room.restore_draft(draft);
                SendOutcome::Uncertain {
                    reason: err.to_string(),
                    nonce: nonce_id,
                    restored,
                }
            }
            Err(Error::Ended | Error::NotConnected) => {
                room.send_queue.clear();
                let restored = room.restore_draft(draft);
                SendOutcome::Invalid {
                    message: "Session closed.",
                    restored,
                }
            }
        }
    }

    /// Waits out any required pacing delay, then sends an activity invite or join request
    /// through `session`, reusing the same first-send confirmation and pacing rules.
    #[allow(clippy::too_many_arguments)]
    pub async fn send_activity(
        &mut self,
        session: &Session,
        room: &mut Room,
        account_name: &str,
        kind: InviteKind,
        app_id: Option<Id>,
        party_id: String,
        now_fn: impl Fn() -> DateTime<Utc>,
        cancel: Option<&mut watch::Receiver<bool>>,
    ) -> SendOutcome {
        if session.ended() {
            return match session.rejection() {
                Some(rejection) => SendOutcome::SessionRejected {
                    rejection,
                    message: rejection.reason(),
                    restored: false,
                },
                None => SendOutcome::Invalid {
                    message: "Session closed.",
                    restored: false,
                },
            };
        }

        let room_id = room.channel.id.clone();
        let room_label = room.label();
        let signature = format!(
            "activity\u{1f}{kind:?}\u{1f}{}\u{1f}{party_id}",
            app_id.as_deref().unwrap_or("")
        );
        let nonce = match self.pacer.retry(&room_id, now_fn(), &signature) {
            Retry::Wait(reason) => return SendOutcome::WaitBeforeRetry { reason },
            Retry::Reuse(existing) => existing.to_string(),
            Retry::Fresh => new_nonce(),
        };
        if self.pacer.needs_first_confirmation() {
            return SendOutcome::NeedsFirstConfirmation {
                prompt: first_send_prompt(account_name, &room_label),
            };
        }

        let delay = self.pacer.delay(&room_id, now_fn(), "");
        if !delay.is_zero() {
            let canceled = match cancel {
                Some(rx) => tokio::select! {
                    biased;
                    _ = rx.changed() => true,
                    () = tokio::time::sleep(delay) => false,
                },
                None => {
                    tokio::time::sleep(delay).await;
                    false
                }
            };
            if canceled || session.ended() {
                return if let Some(rejection) = session.rejection() {
                    SendOutcome::SessionRejected {
                        rejection,
                        message: rejection.reason(),
                        restored: false,
                    }
                } else {
                    SendOutcome::Canceled { restored: false }
                };
            }
        }

        let draft = ActivityInviteDraft {
            kind,
            app_id,
            party_id,
            nonce: nonce.clone(),
        };
        match session.send_activity(&room_id, &draft).await {
            Ok(value) => {
                let delivered_at = now_fn();
                self.pacer.record(&room_id, delivered_at, "");
                match parse_post(&value) {
                    Ok(post) => {
                        if room.at_latest {
                            room.add(post.clone());
                        }
                        SendOutcome::Sent(Box::new(post))
                    }
                    Err(_) => {
                        let nonce_id: Id = nonce.into();
                        self.pacer.record_unconfirmed(
                            &room_id,
                            delivered_at,
                            signature,
                            nonce_id.clone(),
                        );
                        SendOutcome::Uncertain {
                            reason: "Unexpected response from Discord.".to_owned(),
                            nonce: nonce_id,
                            restored: false,
                        }
                    }
                }
            }
            Err(Error::SessionRejected(rejection)) => {
                session.close();
                SendOutcome::SessionRejected {
                    rejection,
                    message: rejection.reason(),
                    restored: false,
                }
            }
            Err(Error::Rejected { status, code }) => SendOutcome::Declined {
                status,
                code,
                message: Error::Rejected { status, code }.to_string(),
                restored: false,
            },
            Err(Error::RateLimited { retry_after, local }) => SendOutcome::RateLimited {
                retry_after,
                local,
                restored: false,
            },
            Err(Error::Invalid(message)) => SendOutcome::Invalid {
                message,
                restored: false,
            },
            Err(err @ Error::Uncertain(_)) => {
                let nonce_id: Id = nonce.into();
                self.pacer
                    .record_unconfirmed(&room_id, now_fn(), signature, nonce_id.clone());
                SendOutcome::Uncertain {
                    reason: err.to_string(),
                    nonce: nonce_id,
                    restored: false,
                }
            }
            Err(Error::NotConnected) => SendOutcome::Invalid {
                message: "Live updates are not connected.",
                restored: false,
            },
            Err(Error::Ended) => SendOutcome::Invalid {
                message: "Session closed.",
                restored: false,
            },
        }
    }

    /// Edits a message, stopping the session on [`Error::SessionRejected`].
    pub async fn edit_message(
        &self,
        session: &Session,
        channel: &str,
        message_id: &str,
        new_text: &str,
    ) -> MutationOutcome<Post> {
        match session.edit(channel, message_id, new_text).await {
            Ok(value) => match parse_post(&value) {
                Ok(post) => MutationOutcome::Ok(post),
                Err(_) => MutationOutcome::Uncertain {
                    reason: "Unexpected response from Discord.".to_owned(),
                },
            },
            Err(err) => map_mutation_error(session, err),
        }
    }

    /// Deletes a message, stopping the session on [`Error::SessionRejected`].
    pub async fn delete_message(
        &self,
        session: &Session,
        channel: &str,
        message_id: &str,
    ) -> MutationOutcome<()> {
        match session.delete(channel, message_id).await {
            Ok(()) => MutationOutcome::Ok(()),
            Err(err) => map_mutation_error(session, err),
        }
    }

    /// Adds or removes the signed-in user's reaction, stopping the session on rejection.
    pub async fn set_reaction(
        &self,
        session: &Session,
        channel: &str,
        message_id: &str,
        reaction: &Reaction,
        add: bool,
    ) -> MutationOutcome<()> {
        let emoji = reaction.api_name();
        match session.react(channel, message_id, &emoji, add).await {
            Ok(()) => MutationOutcome::Ok(()),
            Err(err) => map_mutation_error(session, err),
        }
    }
}

fn map_mutation_error<T>(session: &Session, err: Error) -> MutationOutcome<T> {
    match err {
        Error::SessionRejected(rejection) => {
            session.close();
            MutationOutcome::SessionRejected {
                rejection,
                message: rejection.reason(),
            }
        }
        Error::Rejected { status, code } => MutationOutcome::Declined {
            status,
            code,
            message: Error::Rejected { status, code }.to_string(),
        },
        Error::RateLimited { retry_after, local } => {
            MutationOutcome::RateLimited { retry_after, local }
        }
        Error::Invalid(message) => MutationOutcome::Invalid { message },
        Error::Uncertain(_) => MutationOutcome::Uncertain {
            reason: err.to_string(),
        },
        Error::Ended | Error::NotConnected => MutationOutcome::Invalid {
            message: "Session closed.",
        },
    }
}
