//! One stream connection without I/O: the voice gateway protocol with a video source.
//! Feed it socket messages, datagrams, codec results and the clock; send what it
//! returns, then drain [`StreamSession::next_datagram`] and the codec jobs.

use super::{
    DecodeJob, Decoded, EncodeJob, Encoded, Media, StreamControl, StreamRole, StreamStatus,
};
use crate::codec::Mixer;
use crate::dave::Dave;
use crate::gateway::{Credentials, Output, SessionError, Talkers, VoiceSession};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub struct StreamSession {
    voice: VoiceSession,
}

impl StreamSession {
    pub fn new(credentials: Credentials, dave: Dave, role: StreamRole, now: Instant) -> Self {
        // Only a viewer touches a mixer, and it brings the call's.
        let mixer = match &role {
            StreamRole::Watch { mixer, .. } => mixer.clone(),
            StreamRole::Publish { .. } => Arc::new(Mutex::new(Mixer::new())),
        };
        let mut seed = [0u8; 4];
        // Sequence starts are not secrets; a failure just starts at zero.
        let _ = getrandom::fill(&mut seed);
        let seed = [
            u16::from_be_bytes([seed[0], seed[1]]),
            u16::from_be_bytes([seed[2], seed[3]]),
        ];
        let voice = VoiceSession::new(credentials, dave, mixer, Talkers::default(), now)
            .with_media(Box::new(Media::new(role, seed, now)));
        Self { voice }
    }

    /// Applies what changed to the media half.
    pub fn poll(&mut self, now: Instant) {
        self.voice.sync_media(now);
    }

    pub fn socket_opened(&mut self, now: Instant, out: &mut Vec<Output>) {
        self.voice.socket_opened(now, out);
        self.poll(now);
    }

    pub fn socket_lost(
        &mut self,
        now: Instant,
        error: SessionError,
    ) -> Result<Duration, SessionError> {
        let wait = self.voice.socket_lost(now, error);
        self.poll(now);
        wait
    }

    pub fn text(
        &mut self,
        now: Instant,
        message: &str,
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        self.voice.text(now, message, out)?;
        self.poll(now);
        Ok(())
    }

    pub fn binary(
        &mut self,
        now: Instant,
        message: &[u8],
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        self.voice.binary(message, out)?;
        self.poll(now);
        Ok(())
    }

    pub fn datagram(
        &mut self,
        now: Instant,
        data: &[u8],
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        self.voice.datagram(now, data, out)?;
        self.poll(now);
        Ok(())
    }

    pub fn next_tick(&self) -> Option<Instant> {
        [self.voice.next_tick(), self.voice.media_deadline()]
            .into_iter()
            .flatten()
            .min()
    }

    pub fn tick(&mut self, now: Instant, out: &mut Vec<Output>) -> Result<(), SessionError> {
        self.voice.tick(now, out)?;
        self.poll(now);
        self.voice.media_tick(now, out)
    }

    /// [`StreamControl::End`] is returned as its error.
    pub fn control(
        &mut self,
        now: Instant,
        control: StreamControl,
        out: &mut Vec<Output>,
    ) -> Result<(), SessionError> {
        match control {
            StreamControl::Pause(paused) => self.voice.pause_stream(paused, out),
            StreamControl::SourcePaused(paused) => {
                if let Some(viewer) = self.voice.media_mut().and_then(Media::viewer) {
                    viewer.source_paused(paused);
                }
            }
            StreamControl::Volume(percent) => {
                if let Some(viewer) = self.voice.media_mut().and_then(Media::viewer) {
                    viewer.volume(percent);
                }
            }
            StreamControl::Restrictions { muted, deafened } => {
                self.voice.restrict_stream(muted, deafened, out);
            }
            StreamControl::CanResume(allowed) => self.voice.set_can_resume(allowed),
            StreamControl::End(reason) => return Err(SessionError::Ended(reason)),
        }
        self.poll(now);
        Ok(())
    }

    /// Writes the next media, repair or report datagram into `packet`.
    pub fn next_datagram(
        &mut self,
        now: Instant,
        packet: &mut Vec<u8>,
    ) -> Result<bool, SessionError> {
        self.voice.media_datagram(now, packet)
    }

    /// A picture to give an [`super::EncodeWorker`]. One is outstanding at a time.
    pub fn encode_job(&mut self) -> Option<EncodeJob> {
        self.voice
            .media_mut()
            .and_then(Media::publisher)
            .and_then(|p| p.job())
    }

    pub fn encoded(&mut self, now: Instant, done: Encoded) -> Result<(), SessionError> {
        self.voice.media_encoded(done)?;
        self.poll(now);
        Ok(())
    }

    /// The source generation a viewer's [`super::DecodeWorker`] checks jobs against.
    pub fn decode_version(&mut self) -> Option<Arc<AtomicU64>> {
        self.voice
            .media_mut()
            .and_then(Media::viewer)
            .map(|v| v.version())
    }

    pub fn decode_job(&mut self) -> Option<DecodeJob> {
        self.voice
            .media_mut()
            .and_then(Media::viewer)
            .and_then(|v| v.job())
    }

    /// The decoder could not take this job.
    pub fn decode_dropped(&mut self, job: DecodeJob) {
        if let Some(viewer) = self.voice.media_mut().and_then(Media::viewer) {
            viewer.dropped(job);
        }
    }

    pub fn decoded(&mut self, now: Instant, done: Decoded) -> Result<(), SessionError> {
        if let Some(media) = self.voice.media_mut() {
            let now_ms = media.now_ms(now);
            if let Some(viewer) = media.viewer() {
                viewer.decoded(now_ms, done)?;
            }
        }
        Ok(())
    }

    pub fn status(&self) -> StreamStatus {
        let mut status = StreamStatus::default();
        self.update_status(&mut status);
        status
    }

    /// Brings `status` up to date without allocating unless the privacy code changed.
    pub fn update_status(&self, status: &mut StreamStatus) -> bool {
        self.voice.stream_status(status)
    }
}
