//! Moves bytes between injected sockets, the codec thread and a [`StreamSession`] on
//! a Tokio task. Timers exist only while this runs.

use super::{
    DecodeWorker, Decoded, EncodeWorker, Encoded, PictureSlot, SoundInput, StreamControl,
    StreamRole, StreamSession, StreamStatus,
};
use crate::dave::Dave;
use crate::gateway::{Credentials, SessionError, SocketError};
use crate::transport::{
    Connector, DatagramSocket, Link, SignalMessage, flush, open, send_datagram,
};
use aaacord_types::media::VideoCodecs;
use futures_util::StreamExt;
use std::future::{Future, poll_fn};
use std::io;
use std::sync::Arc;
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::time::Duration;
use tokio::sync::{mpsc, oneshot, watch};
use tokio::time::{Instant, sleep_until, timeout};

/// How long shutdown waits for a codec thread stuck inside a codec.
const CODEC_STOP: Duration = Duration::from_secs(3);

/// Where a running stream reports to and takes instructions from.
pub struct StreamChannels {
    pub control: mpsc::Receiver<StreamControl>,
    pub status: watch::Sender<StreamStatus>,
}

/// A codec thread. Dropping it stops the thread after its current job.
struct Worker<J, R> {
    jobs: SyncSender<J>,
    results: mpsc::Receiver<R>,
    done: oneshot::Receiver<()>,
}

impl<J: Send + 'static, R: Send + 'static> Worker<J, R> {
    /// `make` runs on the new thread, so what it builds never leaves it.
    fn spawn<W: FnMut(J) -> R>(
        capacity: usize,
        make: impl FnOnce() -> W + Send + 'static,
    ) -> Result<Self, SessionError> {
        let (jobs, inbox) = sync_channel::<J>(capacity);
        let (outbox, results) = mpsc::channel(capacity + 1);
        let (finished, done) = oneshot::channel();
        std::thread::Builder::new()
            .name("stream-codec".into())
            .spawn(move || {
                // Dropped last, after the codec.
                let _finished: oneshot::Sender<()> = finished;
                let mut work = make();
                while let Ok(job) = inbox.recv() {
                    if outbox.blocking_send(work(job)).is_err() {
                        break;
                    }
                }
            })
            .map_err(|_| codec_stopped())?;
        Ok(Self {
            jobs,
            results,
            done,
        })
    }

    async fn stop(self) {
        let Self {
            jobs,
            results,
            done,
        } = self;
        drop(jobs);
        drop(results);
        let _ = timeout(CODEC_STOP, done).await;
    }
}

enum Codec {
    Encoder(Worker<super::EncodeJob, Encoded>),
    Decoder(Worker<super::DecodeJob, Decoded>),
}

fn codec_stopped() -> SessionError {
    SessionError::Ended("The video codec stopped.".into())
}

enum Event {
    Opened(Result<Box<dyn crate::transport::SignalSocket>, SocketError>),
    Retry,
    Signal(Option<Result<SignalMessage, SocketError>>),
    Datagram(io::Result<usize>),
    Control(Option<StreamControl>),
    Encoded(Option<Encoded>),
    Decoded(Option<Decoded>),
    Input,
    Tick,
}

async fn optional<F: Future>(future: Option<F>) -> F::Output {
    match future {
        Some(future) => future.await,
        None => std::future::pending().await,
    }
}

/// Runs one stream connection until the control channel closes (`Ok`) or the stream
/// ends. `codecs` are only used on a thread this starts.
pub async fn run<C: Connector, U: DatagramSocket>(
    credentials: Credentials,
    dave: Dave,
    connector: C,
    udp: U,
    role: StreamRole,
    codecs: Arc<dyn VideoCodecs>,
    mut channels: StreamChannels,
) -> Result<(), SessionError> {
    let (pictures, sound) = match &role {
        StreamRole::Publish {
            pictures, sound, ..
        } => (Some(pictures.clone()), sound.clone()),
        StreamRole::Watch { .. } => (None, None),
    };
    let mut session =
        StreamSession::new(credentials.clone(), dave, role, Instant::now().into_std());
    let mut codec = match session.decode_version() {
        Some(version) => Codec::Decoder(Worker::spawn(super::view::DECODE_QUEUE, move || {
            let mut worker = DecodeWorker::new(codecs, version);
            move |job| worker.run(job)
        })?),
        None => Codec::Encoder(Worker::spawn(1, move || {
            let mut worker = EncodeWorker::new(codecs);
            move |job| worker.run(job)
        })?),
    };
    let result = drive(
        &mut session,
        &mut codec,
        credentials,
        connector,
        udp,
        (pictures, sound),
        &mut channels,
    )
    .await;
    drop(session);
    match codec {
        Codec::Encoder(worker) => worker.stop().await,
        Codec::Decoder(worker) => worker.stop().await,
    }
    channels.status.send_replace(StreamStatus::default());
    result
}

async fn drive<C: Connector, U: DatagramSocket>(
    session: &mut StreamSession,
    codec: &mut Codec,
    credentials: Credentials,
    mut connector: C,
    mut udp: U,
    inputs: (Option<PictureSlot>, Option<SoundInput>),
    channels: &mut StreamChannels,
) -> Result<(), SessionError> {
    let (pictures, sound) = inputs;
    let url = credentials.endpoint.clone();
    let now = || Instant::now().into_std();
    let mut link = open(&mut connector, &url);
    let mut out = Vec::new();
    let mut packet = Vec::with_capacity(1600);
    let mut incoming = vec![0u8; crate::packets::MAX_DATAGRAM + 1];
    let mut udp_up = false;
    let mut udp_paused: Option<Instant> = None;
    let mut status = StreamStatus::default();
    loop {
        let mut failure = flush(&mut out, &mut link, &mut udp, &mut udp_up)
            .await
            .err();
        while failure.is_none() {
            match session.next_datagram(now(), &mut packet) {
                Ok(true) if udp_up => send_datagram(&mut udp, &packet).await,
                Ok(true) => {}
                Ok(false) => break,
                Err(error) => failure = Some(error),
            }
        }
        match codec {
            Codec::Encoder(worker) => {
                if let Some(job) = session.encode_job() {
                    // One job is outstanding at a time, so there is always room.
                    worker.jobs.try_send(job).map_err(|_| codec_stopped())?;
                }
            }
            Codec::Decoder(worker) => {
                while let Some(job) = session.decode_job() {
                    match worker.jobs.try_send(job) {
                        Ok(()) => {}
                        Err(TrySendError::Full(job)) => session.decode_dropped(job),
                        Err(TrySendError::Disconnected(_)) => return Err(codec_stopped()),
                    }
                }
            }
        }
        if session.update_status(&mut status) {
            channels.status.send_replace(status.clone());
        }
        if failure.is_none() {
            let tick = session.next_tick().map(Instant::from_std);
            let tick = match (tick, udp_paused) {
                (Some(a), Some(b)) => Some(a.min(b)),
                (a, b) => a.or(b),
            };
            let (encoder, decoder) = match codec {
                Codec::Encoder(worker) => (Some(&mut worker.results), None),
                Codec::Decoder(worker) => (None, Some(&mut worker.results)),
            };
            let event = tokio::select! {
                signal = async {
                    match &mut link {
                        Link::Opening(opening) => Event::Opened(opening.as_mut().await),
                        Link::Up(socket) => Event::Signal(socket.next().await),
                        Link::Waiting(at) => {
                            sleep_until(*at).await;
                            Event::Retry
                        }
                    }
                } => signal,
                command = channels.control.recv() => Event::Control(command),
                read = poll_fn(|cx| udp.poll_recv(cx, &mut incoming)),
                    if udp_up && udp_paused.is_none() => Event::Datagram(read),
                done = optional(encoder.map(|r| r.recv())) => Event::Encoded(done),
                done = optional(decoder.map(|r| r.recv())) => Event::Decoded(done),
                () = optional(pictures.as_ref().map(PictureSlot::changed)) => Event::Input,
                () = optional(sound.as_ref().map(SoundInput::changed)) => Event::Input,
                () = optional(tick.map(sleep_until)) => Event::Tick,
            };
            let result = match event {
                Event::Opened(Ok(socket)) => {
                    link = Link::Up(socket);
                    session.socket_opened(now(), &mut out);
                    Ok(())
                }
                Event::Opened(Err(error)) => Err(error.into()),
                Event::Retry => {
                    link = open(&mut connector, &url);
                    Ok(())
                }
                Event::Signal(Some(Ok(SignalMessage::Text(text)))) => {
                    session.text(now(), &text, &mut out)
                }
                Event::Signal(Some(Ok(SignalMessage::Binary(data)))) => {
                    session.binary(now(), &data, &mut out)
                }
                Event::Signal(Some(Err(error))) => Err(error.into()),
                Event::Signal(None) => Err(SocketError::Closed(0).into()),
                Event::Datagram(Ok(length)) => {
                    session.datagram(now(), &incoming[..length], &mut out)
                }
                Event::Datagram(Err(_)) => {
                    udp_paused = Some(Instant::now() + Duration::from_millis(50));
                    Ok(())
                }
                Event::Control(None) => return Ok(()),
                Event::Control(Some(StreamControl::End(reason))) => {
                    return Err(SessionError::Ended(reason));
                }
                Event::Control(Some(control)) => session.control(now(), control, &mut out),
                Event::Encoded(Some(done)) => session.encoded(now(), done),
                Event::Decoded(Some(done)) => session.decoded(now(), done),
                Event::Encoded(None) | Event::Decoded(None) => return Err(codec_stopped()),
                Event::Input => {
                    session.poll(now());
                    Ok(())
                }
                Event::Tick => {
                    if udp_paused.is_some_and(|at| Instant::now() >= at) {
                        udp_paused = None;
                    }
                    session.tick(now(), &mut out)
                }
            };
            if let Err(error) = result {
                failure = Some(error);
            }
        }
        if let Some(error) = failure {
            out.clear();
            let wait = session.socket_lost(now(), error)?;
            link = Link::Waiting(Instant::now() + wait);
        }
    }
}
