//! Go Live: our own share, the preview before it and the streams we watch.
//!
//! Each share or watch is a second voice connection run through the same supervision as
//! the call. It is opened only by a user command, never retried, and ends with its call
//! or with the call's voice connection, when that is replaced.

use super::capture::{Feed, Hold, Picker};
use super::contract::{CallCmd, CallTarget, MAX_WATCHED, Phase, StreamPhase, StreamState};
use super::deps::{AnyConnector, AnyDatagrams, StreamRequest};
use super::engine::{Outbound, Report, State, now};
use super::supervise;
use super::updates::Screen;
use aaacord_net::Error;
use aaacord_state::settings::ShareOptions;
use aaacord_types::Id;
use aaacord_types::media::{CaptureOptions, CaptureSource, MediaError, Picture};
use aaacord_voice::gateway::{Credentials, SessionError, SocketError};
use aaacord_voice::stream::{
    PictureSlot, PublishOptions, STREAM_JOIN_TIMEOUT, SoundInput, StreamChannels, StreamControl,
    StreamJoin, StreamProgress, StreamRole, StreamStatus,
};
use serde_json::Value;
use std::collections::HashSet;
use std::sync::PoisonError;
use std::time::Instant;
use tokio::sync::{mpsc, watch};
use tokio::task::JoinHandle;

const JOIN_FIRST: &str = "Join a voice channel to go live.";
const NOT_ALLOWED: &str = "You can’t share in this channel.";
const PERMISSION_LOST: &str = "Screen sharing permission removed.";
const ALREADY_SHARING: &str = "Stop sharing before choosing another source.";
const ENDED: &str = "Stream ended.";
const TIMED_OUT: &str = "Stream connection timed out.";
const LOST: &str = "Lost the stream connection.";
const OPEN_FAILED: &str = "Couldn’t open this stream.";
const UPDATE_FAILED: &str = "Couldn’t update the stream. Sharing stopped.";

/// What the stream tasks report.
pub(super) enum Event {
    Started {
        feed: u64,
        result: Result<(), MediaError>,
    },
    Ended {
        feed: u64,
        error: MediaError,
    },
    Sound {
        sound: u64,
        result: Result<(), MediaError>,
    },
    Status {
        stream: u64,
        status: StreamStatus,
    },
    Stopped {
        stream: u64,
        result: Result<(), SessionError>,
    },
    Sent {
        stream: u64,
        purpose: Purpose,
        result: Result<(), Error>,
    },
    /// The size of what a viewer decodes.
    Size {
        stream: u64,
        size: (u32, u32),
    },
    Sources {
        listing: u64,
        result: Result<Vec<CaptureSource>, MediaError>,
    },
    Thumbnail {
        listing: u64,
        source: CaptureSource,
        picture: Option<Picture>,
    },
}

/// Why a stream request was sent, which decides what its failure means.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Purpose {
    /// Create, watch and the first unpause.
    Open,
    Pause,
    Resume,
    /// Nothing is left to stop if this fails.
    Close,
}

/// The stream connection of a share or a watch.
struct Link {
    id: u64,
    join: StreamJoin,
    control: Option<mpsc::Sender<StreamControl>>,
    task: Option<JoinHandle<()>>,
    /// Armed from the request until the server has answered.
    deadline: Option<Instant>,
    status: StreamStatus,
    /// The call's server mute and deafen, as last passed on.
    restrictions: (bool, bool),
    /// `STREAM_CREATE` arrived.
    created: bool,
}

/// System sound going into a share.
struct Sound {
    id: u64,
    hold: Hold,
    running: bool,
}

struct Share {
    publish: PublishOptions,
    feed: Feed,
    pictures: PictureSlot,
    /// `None` until capture has started: nothing is announced for a source that fails.
    link: Option<Link>,
    wants_sound: bool,
    input: Option<SoundInput>,
    sound: Option<Sound>,
    /// Sound capture failed once. It is not tried again.
    silent: bool,
    paused: bool,
    resuming: bool,
    size: Option<(u32, u32)>,
}

struct Watching {
    link: Link,
    pictures: PictureSlot,
    /// Hands decoded pictures to the UI.
    forward: JoinHandle<()>,
    volume: i32,
    /// A picture has been decoded.
    seen: bool,
    /// Stream sound has been heard.
    heard: bool,
    size: Option<(u32, u32)>,
}

impl Drop for Watching {
    fn drop(&mut self) {
        self.forward.abort();
    }
}

#[derive(Default)]
pub(super) struct Streams {
    next: u64,
    preview: Option<Feed>,
    share: Option<Share>,
    watches: Vec<Watching>,
    pub picker: Picker,
    /// Channels whose permissions forbid sharing.
    denied: HashSet<Id>,
    /// Streams we closed whose `STREAM_DELETE` has not arrived.
    deleting: HashSet<String>,
    /// Streams closed while the gateway was away.
    owed: Vec<(u64, String)>,
}

impl Streams {
    /// Numbers feeds, streams and sound captures, so late reports are dropped.
    pub fn number(&mut self) -> u64 {
        self.next += 1;
        self.next
    }

    /// Something of ours is running or has a join timer armed.
    pub fn active(&self) -> bool {
        self.preview.is_some() || self.share.is_some() || !self.watches.is_empty()
    }

    pub fn deadline(&self) -> Option<Instant> {
        self.links().filter_map(|link| link.deadline).min()
    }

    pub fn previewing(&self) -> Option<CaptureSource> {
        self.preview.as_ref().map(|feed| feed.source.clone())
    }

    /// Our share's connection and every watched one.
    fn links(&self) -> impl Iterator<Item = &Link> {
        let share = self.share.as_ref().and_then(|s| s.link.as_ref());
        share
            .into_iter()
            .chain(self.watches.iter().map(|w| &w.link))
    }

    fn links_mut(&mut self) -> impl Iterator<Item = &mut Link> {
        let share = self.share.as_mut().and_then(|s| s.link.as_mut());
        let watches = self.watches.iter_mut().map(|w| &mut w.link);
        share.into_iter().chain(watches)
    }

    fn link(&mut self, id: u64) -> Option<&mut Link> {
        self.links_mut().find(|link| link.id == id)
    }

    fn watch(&mut self, owner: &str) -> Option<&mut Watching> {
        self.watches
            .iter_mut()
            .find(|w| &**w.link.join.owner() == owner)
    }

    fn sharing(&self, id: u64) -> bool {
        let link = self.share.as_ref().and_then(|s| s.link.as_ref());
        link.is_some_and(|link| link.id == id)
    }
}

fn phase(status: &StreamStatus, paused: bool) -> Option<StreamPhase> {
    if status.resuming {
        Some(StreamPhase::Resuming)
    } else if paused {
        Some(StreamPhase::Paused)
    } else {
        None
    }
}

/// The quality and capture settings for the user's choices.
fn quality(options: &ShareOptions) -> (PublishOptions, CaptureOptions) {
    let publish = PublishOptions::live(
        u32::try_from(options.height).unwrap_or(0),
        u32::try_from(options.fps).unwrap_or(0),
    );
    let capture = CaptureOptions {
        max_height: publish.height(),
        fps: publish.fps(),
        cursor: options.cursor,
    };
    (publish, capture)
}

fn reason(error: &SessionError) -> String {
    match error {
        SessionError::Timeout | SessionError::Socket(SocketError::Timeout) => TIMED_OUT.into(),
        SessionError::Socket(_) => LOST.into(),
        other => other.to_string(),
    }
}

impl State {
    pub fn stream_command(&mut self, command: CallCmd) {
        match command {
            CallCmd::Preview { source, options } => self.preview(source, &options),
            CallCmd::StopPreview => self.end_preview(),
            CallCmd::GoLive {
                source,
                options,
                sound,
            } => self.go_live(source, &options, sound),
            CallCmd::PauseStream(paused) => self.pause_stream(paused),
            CallCmd::StopStream => self.end_share(None),
            CallCmd::Watch { owner } => self.watch_stream(owner),
            CallCmd::StopWatching { owner: None } => self.end_watches(),
            CallCmd::StopWatching { owner: Some(owner) } => {
                if let Some(id) = self.streams.watch(&owner).map(|w| w.link.id) {
                    self.end_watch(id, None);
                }
            }
            CallCmd::StreamVolume { owner, percent } => self.stream_volume(&owner, percent),
            _ => {}
        }
    }

    /// Refuses what needs the network while offline, before anything is built.
    fn online(&self) -> bool {
        if self.deps.guard.is_offline() {
            // Counted by the guard.
            if let Err(refused) = self.deps.guard.resolve() {
                self.fail(&refused.to_string());
            }
            return false;
        }
        true
    }

    /// The call a stream can belong to.
    fn joined(&self) -> Option<(Credentials, Id)> {
        let channel = self.calls.target()?.channel()?.clone();
        if matches!(self.calls.phase()?, Phase::Joining | Phase::Connecting) {
            return None;
        }
        let credentials = self.media.as_ref()?.credentials.clone()?;
        Some((credentials, channel))
    }

    /// The call we may share into, or `None` after saying why not.
    fn may_share(&self) -> Option<(Credentials, Id)> {
        let Some((credentials, channel)) = self.joined() else {
            self.fail(JOIN_FIRST);
            return None;
        };
        if self.streams.denied.contains(&channel) {
            self.fail(NOT_ALLOWED);
            return None;
        }
        Some((credentials, channel))
    }

    fn preview(&mut self, source: CaptureSource, options: &ShareOptions) {
        if self.may_share().is_none() {
            return;
        }
        if self.streams.share.is_some() {
            return self.fail(ALREADY_SHARING);
        }
        let (_, capture) = quality(options);
        let same = |feed: &Feed| feed.source == source && feed.options == capture;
        if self.streams.preview.as_ref().is_some_and(same) {
            return;
        }
        self.end_preview();
        let feed = self.open_feed(source, capture);
        self.streams.preview = Some(feed);
    }

    pub fn end_preview(&mut self) {
        if let Some(feed) = self.streams.preview.take() {
            self.close_feed(feed);
        }
    }

    fn go_live(&mut self, source: CaptureSource, options: &ShareOptions, sound: bool) {
        if !self.online() {
            return;
        }
        if !self.live {
            return self.fail("Live updates are not connected.");
        }
        if self.may_share().is_none() {
            return;
        }
        if let Some(share) = &self.streams.share {
            if share.feed.source != source {
                self.fail(ALREADY_SHARING);
            }
            return;
        }
        let (publish, capture) = quality(options);
        let feed = match self.streams.preview.take() {
            // The preview carries on as the share.
            Some(feed) if feed.source == source && feed.options == capture => feed,
            other => {
                if let Some(other) = other {
                    self.close_feed(other);
                }
                self.open_feed(source, capture)
            }
        };
        let pictures = PictureSlot::new();
        feed.tap.attach(pictures.clone());
        let started = feed.started;
        self.streams.share = Some(Share {
            publish,
            feed,
            pictures,
            link: None,
            wants_sound: sound,
            input: None,
            sound: None,
            silent: false,
            paused: false,
            resuming: false,
            size: None,
        });
        if started {
            self.announce_share();
        }
    }

    /// Capture runs: ask for the stream.
    fn announce_share(&mut self) {
        let Some((credentials, _)) = self.joined() else {
            return self.end_share(Some(ENDED));
        };
        let Some(mut link) = self.open_link(&credentials, self.self_id.clone()) else {
            return self.end_share(Some(OPEN_FAILED));
        };
        let guild = (credentials.server_id != credentials.channel_id)
            .then(|| credentials.server_id.clone());
        let request = StreamRequest::Create {
            guild,
            channel: credentials.channel_id.clone(),
        };
        link.deadline = Some(now() + STREAM_JOIN_TIMEOUT);
        let id = link.id;
        if let Some(share) = &mut self.streams.share {
            share.link = Some(link);
            self.stream_request(id, Purpose::Open, request);
        }
    }

    fn open_link(&mut self, parent: &Credentials, owner: Id) -> Option<Link> {
        Some(Link {
            id: self.streams.number(),
            join: StreamJoin::new(parent, owner)?,
            control: None,
            task: None,
            deadline: None,
            status: StreamStatus::default(),
            restrictions: (false, false),
            created: false,
        })
    }

    fn watch_stream(&mut self, owner: Id) {
        if !self.online() {
            return;
        }
        if !self.live {
            return self.fail("Live updates are not connected.");
        }
        let Some((credentials, _)) = self.joined() else {
            return self.fail("Join this voice channel to watch.");
        };
        if owner == self.self_id || self.streams.watch(&owner).is_some() {
            return;
        }
        if !self.streaming(&owner) {
            return self.fail(ENDED);
        }
        if self.streams.watches.len() >= MAX_WATCHED {
            return self.fail(&format!(
                "You can watch {MAX_WATCHED} streams at once. Stop one first."
            ));
        }
        let Some(mut link) = self.open_link(&credentials, owner.clone()) else {
            return self.fail(OPEN_FAILED);
        };
        link.deadline = Some(now() + STREAM_JOIN_TIMEOUT);
        let (id, key) = (link.id, link.join.key().to_owned());
        let pictures = PictureSlot::new();
        let forward = self.forward(id, owner, pictures.clone());
        self.streams.watches.push(Watching {
            link,
            pictures,
            forward,
            volume: 100,
            seen: false,
            heard: false,
            size: None,
        });
        self.stream_request(id, Purpose::Open, StreamRequest::Watch { key });
    }

    fn forward(&self, stream: u64, owner: Id, slot: PictureSlot) -> JoinHandle<()> {
        let pictures = self.updates.pictures();
        let screen = Screen::Watched(owner);
        let epoch = self.updates.renew(screen.clone());
        let report = self.report.clone();
        tokio::spawn(async move {
            let mut size = None;
            loop {
                slot.changed().await;
                let Some(picture) = slot.take() else {
                    continue;
                };
                let next = Some((picture.width, picture.height));
                pictures.offer(&screen, epoch, picture);
                if next != size {
                    size = next;
                    if let Some(size) = size {
                        let _ = report.send(Report::Stream(Event::Size { stream, size }));
                    }
                }
            }
        })
    }

    /// Whether this participant of our channel is sharing.
    fn streaming(&self, user: &Id) -> bool {
        let Some(target) = self.calls.target() else {
            return false;
        };
        let guild: Id = match target {
            CallTarget::Guild { guild, .. } => guild.clone(),
            _ => "".into(),
        };
        self.members
            .get(&(guild, user.clone()))
            .is_some_and(|m| m.streaming && Some(&m.channel) == target.channel())
    }

    fn stream_request(&mut self, stream: u64, purpose: Purpose, request: StreamRequest) {
        let _ = self.requests.send(Outbound::Stream {
            stream,
            purpose,
            request,
        });
    }

    fn pause_stream(&mut self, paused: bool) {
        let Some(share) = &mut self.streams.share else {
            return;
        };
        let Some(link) = share.link.as_ref().filter(|l| l.status.connected) else {
            return;
        };
        let (id, key) = (link.id, link.join.key().to_owned());
        if paused {
            share.resuming = false;
            if share.paused {
                return;
            }
            share.paused = true;
            share.feed.tap.pause(true);
            self.stream_control(id, StreamControl::Pause(true));
            self.stream_request(id, Purpose::Pause, StreamRequest::SetPaused { key, paused });
        } else if share.paused && !share.resuming {
            share.resuming = true;
            self.stream_request(
                id,
                Purpose::Resume,
                StreamRequest::SetPaused { key, paused },
            );
        }
    }

    fn stream_volume(&mut self, owner: &str, percent: i32) {
        let percent = percent.clamp(0, 200);
        let Some(watch) = self.streams.watch(owner) else {
            return;
        };
        watch.volume = percent;
        let id = watch.link.id;
        self.stream_control(id, StreamControl::Volume(percent));
    }

    /// Passes an instruction to a running stream. It is never dropped silently.
    fn stream_control(&mut self, stream: u64, control: StreamControl) {
        let Some(sender) = self.streams.link(stream).and_then(|l| l.control.as_ref()) else {
            return;
        };
        if let Err(mpsc::error::TrySendError::Full(_)) = sender.try_send(control) {
            self.end_stream(stream, LOST);
        }
    }

    fn end_stream(&mut self, stream: u64, why: &str) {
        if self.streams.sharing(stream) {
            self.end_share(Some(why));
        } else {
            self.end_watch(stream, Some(why));
        }
    }

    /// Stops our share: capture and sound first, then the connection.
    pub fn end_share(&mut self, why: Option<&str>) {
        let Some(mut share) = self.streams.share.take() else {
            return;
        };
        self.stop_sound(share.sound.take());
        self.close_feed(share.feed);
        if let Some(link) = share.link.take() {
            self.close_link(link);
        }
        if let Some(why) = why {
            self.fail(why);
        }
    }

    fn end_watches(&mut self) {
        while let Some(id) = self.streams.watches.first().map(|w| w.link.id) {
            self.end_watch(id, None);
        }
    }

    fn end_watch(&mut self, stream: u64, why: Option<&str>) {
        let watches = &mut self.streams.watches;
        let Some(at) = watches.iter().position(|w| w.link.id == stream) else {
            return;
        };
        let mut watch = watches.remove(at);
        watch.forward.abort();
        self.updates
            .retire(&Screen::Watched(watch.link.join.owner().clone()));
        watch.pictures.clear();
        watch.link.deadline = None;
        let control = watch.link.control.take();
        let task = watch.link.task.take();
        self.say_closed(watch.link.id, &mut watch.link.join);
        drop(control);
        if let Some(task) = task {
            self.track(task);
        }
        if let Some(why) = why {
            self.fail(why);
        }
    }

    fn close_link(&mut self, mut link: Link) {
        // Closing the control channel ends the connection.
        link.control = None;
        self.say_closed(link.id, &mut link.join);
        if let Some(task) = link.task.take() {
            self.track(task);
        }
    }

    /// Sends opcode 19 if one is still owed, or keeps it until the gateway is back.
    fn say_closed(&mut self, stream: u64, join: &mut StreamJoin) {
        if join.close().is_none() {
            return;
        }
        let key = join.key().to_owned();
        if !self.live {
            self.streams.owed.push((stream, key));
            return;
        }
        self.streams.deleting.insert(key.clone());
        self.stream_request(stream, Purpose::Close, StreamRequest::Delete { key });
    }

    /// The gateway is back. A resumed session is told what closed meanwhile; a new one
    /// has no streams of ours.
    pub fn resume_streams(&mut self, new_session: bool) {
        let owed = std::mem::take(&mut self.streams.owed);
        if new_session {
            return;
        }
        for (stream, key) in owed {
            self.streams.deleting.insert(key.clone());
            self.stream_request(stream, Purpose::Close, StreamRequest::Delete { key });
        }
    }

    /// The call's voice connection is being replaced: its streams end with it.
    pub fn replace_streams(&mut self) {
        let running = self.streams.share.is_some() || !self.streams.watches.is_empty();
        self.end_streams();
        if running {
            self.fail(ENDED);
        }
    }

    /// The call ended: no stream or preview outlives it, and nothing is sent for them.
    pub fn end_streams(&mut self) {
        for link in self.streams.links_mut() {
            link.join.parent_left();
        }
        self.end_share(None);
        self.end_watches();
        self.end_preview();
        self.streams.deleting.clear();
        self.streams.owed.clear();
    }

    /// The permissions of a channel changed.
    pub fn stream_access(&mut self, channel: &Id, allowed: bool) {
        if allowed {
            self.streams.denied.remove(channel);
            return;
        }
        self.streams.denied.insert(channel.clone());
        if self.calls.target().and_then(CallTarget::channel) != Some(channel) {
            return;
        }
        let sharing = self.streams.share.is_some() || self.streams.preview.is_some();
        self.end_share(None);
        self.end_preview();
        if sharing {
            self.fail(PERMISSION_LOST);
        }
    }

    /// Another account: its permissions and picker requests mean nothing now.
    pub fn forget_streams(&mut self) {
        self.streams.denied.clear();
        self.forget_thumbnails();
    }

    /// `STREAM_CREATE`, `STREAM_SERVER_UPDATE`, `STREAM_UPDATE` and `STREAM_DELETE`.
    /// They carry voice tokens.
    pub fn stream_dispatch(&mut self, kind: &str, data: &Value) {
        let key = data.get("stream_key").and_then(Value::as_str).unwrap_or("");
        let link = self.streams.links().find(|l| l.join.key() == key);
        let (id, created) = (link.map(|l| l.id), link.is_some_and(|l| l.created));
        if kind == "STREAM_DELETE"
            && self.streams.deleting.remove(key)
            && (id.is_none() || !created && plain_delete(data))
        {
            // The answer to our own close, arriving after the stream was opened again.
            return;
        }
        if kind == "STREAM_CREATE" && id.is_some() {
            self.streams.deleting.remove(key);
        }
        let Some(link) = id.and_then(|id| self.streams.link(id)) else {
            return;
        };
        link.created |= kind == "STREAM_CREATE";
        let paused = link.join.paused();
        let id = link.id;
        match link.join.receive(kind, data) {
            StreamProgress::Ignored => {}
            StreamProgress::Updated => {
                let next = link.join.paused();
                if next != paused && !link.join.publishing() {
                    self.stream_control(id, StreamControl::SourcePaused(next));
                }
            }
            StreamProgress::Connect(credentials) => self.connect_stream(id, *credentials),
            StreamProgress::Ended(why) => self.end_stream(id, why),
        }
    }

    fn connect_stream(&mut self, stream: u64, credentials: Credentials) {
        let dave = match (self.deps.dave)() {
            Ok(dave) => dave,
            Err(error) => return self.end_stream(stream, &error.to_string()),
        };
        let connector = AnyConnector((self.deps.connector)());
        let datagrams = AnyDatagrams((self.deps.datagrams)());
        let codecs = self.deps.codecs.clone();
        let gate = self.calls.gate();
        let restrictions = gate.map_or((false, false), |g| (g.server_muted, g.server_deafened));
        let resume = self.settings.auto_reconnect;
        let publishing = self.streams.sharing(stream);
        let role = if publishing {
            let Some(share) = &mut self.streams.share else {
                return;
            };
            if share.wants_sound {
                share.input = SoundInput::new().ok();
                share.silent = share.input.is_none();
            }
            StreamRole::Publish {
                options: share.publish,
                pictures: share.pictures.clone(),
                sound: share.input.clone(),
            }
        } else {
            let watches = &self.streams.watches;
            let watch = watches.iter().find(|w| w.link.id == stream);
            let (Some(watch), Some(media)) = (watch, &self.media) else {
                return;
            };
            StreamRole::Watch {
                owner: watch.link.join.owner().clone(),
                pictures: watch.pictures.clone(),
                mixer: media.audio.mixer().clone(),
                volume: watch.volume,
            }
        };
        let report = self.report.clone();
        let (control, commands) = mpsc::channel(64);
        // The channel is empty, so these cannot fail.
        let _ = control.try_send(StreamControl::CanResume(resume));
        let _ = control.try_send(StreamControl::Restrictions {
            muted: restrictions.0,
            deafened: restrictions.1,
        });
        let (status, _) = watch::channel(StreamStatus::default());
        let channels = StreamChannels {
            control: commands,
            status,
        };
        let task = tokio::spawn(async move {
            let changed = |status| {
                let _ = report.send(Report::Stream(Event::Status { stream, status }));
            };
            let result = supervise::stream(
                credentials,
                dave,
                connector,
                datagrams,
                role,
                codecs,
                channels,
                changed,
            )
            .await;
            let _ = report.send(Report::Stream(Event::Stopped { stream, result }));
        });
        let Some(link) = self.streams.link(stream) else {
            return task.abort();
        };
        if !publishing && link.join.paused() {
            let _ = control.try_send(StreamControl::SourcePaused(true));
        }
        link.control = Some(control);
        link.task = Some(task);
        link.restrictions = restrictions;
        link.deadline = None;
        if publishing {
            let key = link.join.key().to_owned();
            let request = StreamRequest::SetPaused { key, paused: false };
            self.stream_request(stream, Purpose::Open, request);
        }
    }

    pub fn stream_event(&mut self, event: Event) {
        match event {
            Event::Started { feed, result } => self.capture_started(feed, result),
            Event::Ended { feed, error } => self.capture_lost(feed, &error),
            Event::Sound { sound, result } => self.sound_report(sound, result),
            Event::Status { stream, status } => self.stream_status(stream, status),
            Event::Stopped { stream, result } => {
                let why = result.err().map_or_else(|| ENDED.into(), |e| reason(&e));
                self.end_stream(stream, &why);
            }
            Event::Sent {
                stream,
                purpose,
                result,
            } => self.stream_sent(stream, purpose, result),
            Event::Size { stream, size } => {
                let mut watches = self.streams.watches.iter_mut();
                if let Some(watch) = watches.find(|w| w.link.id == stream) {
                    watch.size = Some(size);
                }
            }
            Event::Sources { listing, result } => self.sources(listing, result),
            Event::Thumbnail {
                listing,
                source,
                picture,
            } => self.thumbnail_ready(listing, source, picture),
        }
    }

    fn capture_started(&mut self, feed: u64, result: Result<(), MediaError>) {
        if let Err(error) = result {
            return self.capture_lost(feed, &error);
        }
        if let Some(preview) = &mut self.streams.preview
            && preview.id == feed
        {
            preview.started = true;
        } else if let Some(share) = &mut self.streams.share
            && share.feed.id == feed
            && !share.feed.started
        {
            share.feed.started = true;
            self.announce_share();
        }
    }

    /// The source closed or could not be captured.
    fn capture_lost(&mut self, feed: u64, error: &MediaError) {
        if self.streams.preview.as_ref().is_some_and(|f| f.id == feed) {
            self.end_preview();
            self.fail(&error.0);
        } else if self
            .streams
            .share
            .as_ref()
            .is_some_and(|s| s.feed.id == feed)
        {
            self.end_share(Some(&error.0));
        }
    }

    fn stream_status(&mut self, stream: u64, status: StreamStatus) {
        if let Some(share) = &mut self.streams.share
            && let Some(link) = &mut share.link
            && link.id == stream
        {
            if status.showing {
                share.size = status.size;
            }
            link.status = status;
            self.follow_sound();
        } else if let Some(watch) = {
            let mut watches = self.streams.watches.iter_mut();
            watches.find(|w| w.link.id == stream)
        } {
            watch.seen |= status.showing;
            watch.link.status = status;
        }
    }

    /// System sound is captured only while the stream may send it.
    fn follow_sound(&mut self) {
        let Some(share) = &mut self.streams.share else {
            return;
        };
        let wanted = !share.silent && share.link.as_ref().is_some_and(|l| l.status.sound);
        if !wanted {
            let sound = share.sound.take();
            self.stop_sound(sound);
            return;
        }
        if share.sound.is_some() {
            return;
        }
        let Some(input) = share.input.clone() else {
            return;
        };
        let id = self.streams.number();
        let report = self.report.clone();
        let sink = input.sink();
        let hold = self.start_capture(
            move |capture| {
                capture.sound(
                    sink,
                    Box::new(move |error| {
                        let _ = report.send(Report::Stream(Event::Sound {
                            sound: id,
                            result: Err(error),
                        }));
                    }),
                )
            },
            move |result| Event::Sound { sound: id, result },
        );
        if let Some(share) = &mut self.streams.share {
            share.sound = Some(Sound {
                id,
                hold,
                running: false,
            });
        }
    }

    fn sound_report(&mut self, id: u64, result: Result<(), MediaError>) {
        let Some(share) = &mut self.streams.share else {
            return;
        };
        let Some(sound) = share.sound.as_mut().filter(|s| s.id == id) else {
            return;
        };
        if result.is_ok() {
            sound.running = true;
            return;
        }
        // The pictures carry on without it.
        share.silent = true;
        let sound = share.sound.take();
        self.stop_sound(sound);
    }

    fn stop_sound(&mut self, sound: Option<Sound>) {
        if let Some(sound) = sound {
            self.stop_capture(&sound.hold);
        }
    }

    fn stream_sent(&mut self, stream: u64, purpose: Purpose, result: Result<(), Error>) {
        match result {
            Err(Error::SessionRejected(why)) => self.rejected(why),
            Err(_) => match purpose {
                Purpose::Open => self.end_stream(stream, OPEN_FAILED),
                Purpose::Pause | Purpose::Resume => self.end_stream(stream, UPDATE_FAILED),
                Purpose::Close => {}
            },
            Ok(()) => {
                if purpose == Purpose::Resume
                    && let Some(share) = &mut self.streams.share
                    && share.resuming
                    && share.link.as_ref().is_some_and(|l| l.id == stream)
                {
                    share.resuming = false;
                    share.paused = false;
                    share.feed.tap.pause(false);
                    self.stream_control(stream, StreamControl::Pause(false));
                }
            }
        }
    }

    pub fn streams_timer(&mut self, time: Instant) {
        let late: Vec<u64> = self
            .streams
            .links()
            .filter(|l| l.deadline.is_some_and(|at| time >= at))
            .map(|l| l.id)
            .collect();
        for stream in late {
            self.end_stream(stream, TIMED_OUT);
        }
    }

    /// Follows the call: who still shares, and the server's mute and deafen.
    pub fn sync_streams(&mut self) {
        let watches = self.streams.watches.iter();
        let ended: Vec<u64> = watches
            .filter(|w| !self.streaming(w.link.join.owner()))
            .map(|w| w.link.id)
            .collect();
        for stream in ended {
            self.end_watch(stream, Some(ENDED));
        }
        let Some(gate) = self.calls.gate() else {
            return;
        };
        let next = (gate.server_muted, gate.server_deafened);
        let stale: Vec<u64> = self
            .streams
            .links()
            .filter(|l| l.control.is_some() && l.restrictions != next)
            .map(|l| l.id)
            .collect();
        for stream in stale {
            if let Some(link) = self.streams.link(stream) {
                link.restrictions = next;
            }
            self.stream_control(
                stream,
                StreamControl::Restrictions {
                    muted: next.0,
                    deafened: next.1,
                },
            );
        }
    }

    /// Notices stream sound arriving in the call's mixer. Sampled with the meters.
    pub fn hear_stream(&mut self) {
        let Some(media) = &self.media else {
            return;
        };
        for watch in self.streams.watches.iter_mut().filter(|w| !w.heard) {
            let track = format!("stream:{}", watch.link.join.owner());
            let mixer = media.audio.mixer();
            let mixer = mixer.lock().unwrap_or_else(PoisonError::into_inner);
            watch.heard = mixer.level_for(&track) > 0;
        }
    }

    /// What we share and what we watch.
    pub fn stream_states(&self) -> (Option<StreamState>, Vec<StreamState>) {
        let sharing = self.streams.share.as_ref().map(|share| {
            let link = share.link.as_ref();
            let status = link.map(|l| &l.status);
            let connected = status.is_some_and(|s| s.connected);
            StreamState {
                owner: self.self_id.clone(),
                phase: status
                    .and_then(|s| phase(s, share.paused && connected))
                    .unwrap_or(if connected {
                        StreamPhase::Live
                    } else {
                        StreamPhase::Starting
                    }),
                source: Some(share.feed.source.clone()),
                sound: share.sound.as_ref().is_some_and(|s| s.running),
                viewers: link.map_or_else(Vec::new, |l| l.join.viewers().to_vec()),
                size: share.size,
            }
        });
        let deafened = self
            .calls
            .gate()
            .is_some_and(|g| g.deafened || g.server_deafened);
        let watching = self.streams.watches.iter().map(|watch| {
            let paused = watch.link.join.paused();
            StreamState {
                owner: watch.link.join.owner().clone(),
                phase: phase(&watch.link.status, paused).unwrap_or(if watch.seen {
                    StreamPhase::Live
                } else {
                    StreamPhase::Starting
                }),
                source: None,
                sound: watch.heard && !paused && !deafened && watch.volume > 0,
                viewers: watch.link.join.viewers().to_vec(),
                size: watch.size,
            }
        });
        (sharing, watching.collect())
    }
}

/// A `STREAM_DELETE` that does not say why, as the one answering our close does not.
fn plain_delete(data: &Value) -> bool {
    let reason = data.get("reason").and_then(Value::as_str).unwrap_or("");
    data.get("unavailable").and_then(Value::as_bool) != Some(true)
        && !matches!(
            reason,
            "stream_full" | "unauthorized" | "safety_guild_rate_limited" | "invalid_channel"
        )
}
