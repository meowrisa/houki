//! The crate-internal half of a [`VoiceSession`] that carries a stream, driven by
//! [`crate::stream::StreamSession`].

use super::{Output, SessionError, VoiceSession};
use crate::stream::{Encoded, Media, StreamStatus};
use std::time::Instant;

impl VoiceSession {
    pub(crate) fn with_media(mut self, media: Box<Media>) -> Self {
        self.media = Some(media);
        self
    }

    pub(crate) fn media_mut(&mut self) -> Option<&mut Media> {
        self.media.as_deref_mut()
    }

    fn silenced(&self) -> bool {
        self.server_muted || self.server_deafened
    }

    /// Voice opcodes 12, 15 and 5 for the current state.
    pub(super) fn announce(&mut self, out: &mut Vec<Output>) {
        let silenced = self.silenced();
        if let Some(media) = &mut self.media {
            media.announce(silenced, out);
        }
    }

    pub(crate) fn sync_media(&mut self, now: Instant) {
        let (ready, silenced) = (self.ready(), self.silenced());
        if let Some(media) = &mut self.media {
            media.sync(now, ready, silenced);
        }
    }

    pub(crate) fn media_deadline(&self) -> Option<Instant> {
        self.media.as_ref().and_then(|m| m.deadline())
    }

    pub(crate) fn media_tick(
        &mut self,
        now: Instant,
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        let (Some(media), Some(crypto), Some(group)) =
            (&mut self.media, &mut self.transport, self.dave.group_mut())
        else {
            return Ok(());
        };
        let resized = media.tick(now, crate::stream::Net { crypto, group })?;
        if resized && self.connected {
            self.announce(out);
        }
        Ok(())
    }

    pub(crate) fn media_datagram(
        &mut self,
        now: Instant,
        packet: &mut Vec<u8>,
    ) -> Result<bool, SessionError> {
        if !self.ready() {
            return Ok(false);
        }
        let silenced = self.silenced();
        let (Some(media), Some(crypto), Some(group)) =
            (&mut self.media, &mut self.transport, self.dave.group_mut())
        else {
            return Ok(false);
        };
        media.datagram(now, silenced, crate::stream::Net { crypto, group }, packet)
    }

    pub(crate) fn media_encoded(&mut self, done: Encoded) -> Result<(), SessionError> {
        let (Some(media), Some(crypto), Some(group)) =
            (&mut self.media, &mut self.transport, self.dave.group_mut())
        else {
            return Ok(());
        };
        match media.publisher() {
            Some(publisher) => publisher.encoded(done, crate::stream::Net { crypto, group }),
            None => Ok(()),
        }
    }

    pub(crate) fn pause_stream(&mut self, paused: bool, out: &mut Vec<Output>) {
        let Some(publisher) = self.media.as_deref_mut().and_then(Media::publisher) else {
            return;
        };
        publisher.pause(paused);
        if self.connected {
            self.announce(out);
        }
    }

    pub(crate) fn restrict_stream(&mut self, muted: bool, deafened: bool, out: &mut Vec<Output>) {
        let before = self.silenced();
        self.set_restrictions(muted, deafened);
        // Without this a stream announced while muted would stay silent for viewers.
        if before != self.silenced()
            && self.connected
            && let Some(media) = &self.media
        {
            media.speaking(self.silenced(), out);
        }
    }

    pub(crate) fn stream_status(&self, status: &mut StreamStatus) -> bool {
        let code = self.dave.group().and_then(|g| g.privacy_code());
        let code_changed = status.privacy_code.as_deref() != code;
        let mut next = StreamStatus {
            connected: self.connected,
            ready: self.ready(),
            resuming: self.resuming,
            latency_ms: self.latency,
            ..StreamStatus::default()
        };
        if let Some(media) = &self.media {
            media.status(&mut next, self.silenced());
        }
        next.privacy_code = status.privacy_code.take();
        let changed = *status != next;
        *status = next;
        if code_changed {
            status.privacy_code = code.map(str::to_owned);
        }
        changed || code_changed
    }
}
