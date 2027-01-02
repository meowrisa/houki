//! The bridge's side of rich presence: what runs on this computer is shared with Discord,
//! and invitations and songs find their way back.
//!
//! Lookups and calls into other programs run in tasks that answer through [`LocalEvent`],
//! so the session loop never waits for them. What to send, and when, is left to
//! [`super::apply_presence`].

use super::{ActivitySend, BridgeCmd, BridgeEvent, snapshot_room};
use aaacord_directory::Status;
use aaacord_net::api::{SpotifyApi, SpotifyError, SpotifyTrack};
use aaacord_net::rest::Session;
use aaacord_net::secret::Secret;
use aaacord_presence::games::{GameList, GameWatch, RunningGame, SystemProcesses};
use aaacord_presence::music::{MusicError, MusicPlayer, MusicWatch, Track};
use aaacord_presence::rpc::{Endpoint, RpcEvent, RpcServer, RpcUser};
use aaacord_session::{
    AppDirectory, RichPresence, SendOutcome, SessionController, SessionUpdate, Source,
    TransportGuard, TransportMode, actions,
};
use aaacord_state::{Settings, Workspace};
use aaacord_types::activity::{InviteKind, OwnActivity, kind};
use aaacord_types::{Id, Text, UserStatus, is_snowflake};
use chrono::Utc;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime};
use tokio::sync::mpsc;

/// Between two looks at the running programs.
const SCAN_EVERY: Duration = Duration::from_secs(15);
/// How old the kept list of games may get.
const LIST_AGE: Duration = Duration::from_secs(7 * 24 * 60 * 60);
const LIST_FILE: &str = "games.json";
/// How long a game may take to start after an invitation was accepted.
const JOIN_WAIT: Duration = Duration::from_secs(10 * 60);
/// How long a request to join can be answered from inside the game.
const REQUEST_AGE: Duration = Duration::from_secs(10 * 60);
const MAX_REQUESTS: usize = 32;
/// How long a direct message may take to appear after it was opened.
const DIRECT_WAIT: Duration = Duration::from_secs(20);
/// How long Spotify may show another song after it was told what to play.
const SETTLE: Duration = Duration::from_secs(12);
/// How long the host may have no song while still online between two tracks.
const FOLLOW_GAP: Duration = Duration::from_secs(20);
/// Around the end of a song the next one may start here before the other side reports it.
const SONG_END_MS: i64 = 15_000;
/// How close to the end a local song counts as transitioning.
const TRACK_END_MS: i64 = 5_000;
/// How close to the start a stopped local song is after it ended and reset.
const TRACK_RESET_MS: i64 = 3_000;
/// How far two positions in a song may be apart.
const DRIFT_MS: i64 = 3_000;

/// Which parts of this computer may be used.
#[derive(Clone, Debug)]
pub struct LocalOptions {
    pub endpoint: Endpoint,
    /// Where the list of games is kept.
    pub cache: Option<PathBuf>,
    /// Whether to look at running programs and at Spotify.
    pub programs: bool,
}

/// This computer, and only for a live guard: tests bring their own options.
pub(super) fn default_options(guard: &TransportGuard) -> Option<LocalOptions> {
    matches!(guard.mode(), TransportMode::Live).then(|| LocalOptions {
        endpoint: Endpoint::Platform,
        cache: aaacord_state::settings::default_dir().map(|dir| dir.join(LIST_FILE)),
        programs: true,
    })
}

pub(super) enum LocalEvent {
    App(RpcEvent),
    Games(Option<Arc<GameList>>),
    Game(Option<RunningGame>),
    Watching(Result<MusicWatch, MusicError>),
    Music(Option<Track>),
    /// The host has had no song long enough to stop following.
    FollowGap(u64),
    /// Spotify's own answer about a song that this computer could only name.
    Song {
        track: Track,
        found: Option<SpotifyTrack>,
    },
    Payloads {
        round: u64,
        payloads: Vec<Option<Value>>,
    },
    Secret {
        app_id: Id,
        result: Result<Secret, String>,
    },
    Address(Result<String, String>),
    Played {
        round: u64,
        error: Option<String>,
    },
}

/// Someone else's music being followed.
struct Following {
    user: Id,
    party: Text,
    song: Text,
    title: Text,
    start: i64,
    end: Option<i64>,
    asked: Instant,
    round: u64,
    gap_round: Option<u64>,
}

struct Request {
    user: Id,
    app_id: Id,
    at: Instant,
}

struct PendingAsk {
    user: Id,
    room: Id,
    app_id: Id,
    party: String,
    at: Instant,
}

pub(super) struct Local {
    options: Option<LocalOptions>,
    events: mpsc::UnboundedSender<BridgeEvent>,
    tx: mpsc::UnboundedSender<LocalEvent>,
    /// The account that is signed in and ready.
    account: Option<Id>,
    server: Option<RpcServer>,
    /// No free place to listen. Said once per account.
    server_failed: bool,
    list: Option<Arc<GameList>>,
    list_loading: bool,
    games: Option<GameWatch>,
    music: Option<MusicWatch>,
    music_starting: bool,
    /// What plays here, whether or not it is shared.
    track: Option<Track>,
    rich: RichPresence,
    directory: AppDirectory,
    round: u64,
    payloads: Vec<Value>,
    /// What `payloads` stands for, with names filled in.
    named: Vec<OwnActivity>,
    told: Vec<OwnActivity>,
    join: Option<(Id, Secret, Instant)>,
    requests: Vec<Request>,
    ask: Option<PendingAsk>,
    following: Option<Following>,
    play_round: u64,
    follow_round: u64,
}

fn now_ms() -> i64 {
    Utc::now().timestamp_millis()
}

fn game_activity(game: RunningGame) -> OwnActivity {
    OwnActivity {
        app_id: Some(game.app_id),
        name: game.name,
        kind: kind::PLAYING,
        start: Some(game.start_ms),
        ..OwnActivity::default()
    }
}

/// The Spotify activity of a track, if it can be shared.
fn song_activity(track: &Track, found: Option<&SpotifyTrack>, party: &str) -> Option<OwnActivity> {
    let id: Text = match found {
        Some(found) => found.track_id.as_str().into(),
        None => track.id.clone(),
    };
    if id.is_empty() || !track.playing {
        return None;
    }
    let art = match found {
        Some(found) => found.art_id.as_str(),
        None => &track.art,
    };
    let artist: Text = match found {
        Some(found) => found.artists.as_str().into(),
        None => track.artist.clone(),
    };
    let start = track.at_ms - track.position_ms;
    Some(OwnActivity {
        name: "Spotify".into(),
        kind: kind::LISTENING,
        details: track.title.clone(),
        state: artist,
        start: Some(start),
        end: (track.duration_ms > 0).then_some(start + track.duration_ms),
        large_image: if art.is_empty() {
            "".into()
        } else {
            format!("spotify:{art}").into()
        },
        large_text: track.album.clone(),
        party_id: party.into(),
        sync_id: id,
        album_id: found.map_or_else(|| "".into(), |found| found.album_id.as_str().into()),
        ..OwnActivity::default()
    })
}

/// The kept list if it is new enough, otherwise Discord's, otherwise the old one.
async fn load_list(session: Arc<Session>, cache: Option<PathBuf>) -> Option<Arc<GameList>> {
    async fn read(path: Option<PathBuf>, any_age: bool) -> Option<GameList> {
        let path = path?;
        tokio::task::spawn_blocking(move || {
            let age = std::fs::metadata(&path)
                .and_then(|file| file.modified())
                .ok()
                .and_then(|at| SystemTime::now().duration_since(at).ok())
                .unwrap_or_default();
            if !any_age && age > LIST_AGE {
                return None;
            }
            GameList::parse(&std::fs::read(&path).ok()?).filter(|list| !list.is_empty())
        })
        .await
        .ok()?
    }
    if let Some(list) = read(cache.clone(), false).await {
        return Some(Arc::new(list));
    }
    if let Ok(bytes) = session.detectable_games().await {
        let path = cache.clone();
        let list = tokio::task::spawn_blocking(move || {
            let list = GameList::parse(&bytes).filter(|list| !list.is_empty())?;
            if let Some(path) = path {
                keep_list(&path, &bytes);
            }
            Some(list)
        })
        .await
        .ok()
        .flatten();
        if let Some(list) = list {
            return Some(Arc::new(list));
        }
    }
    read(cache, true).await.map(Arc::new)
}

/// Written beside the old one first, so an interrupted write leaves that intact.
fn keep_list(path: &Path, bytes: &[u8]) {
    let part = path.with_extension("part");
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    if std::fs::write(&part, bytes).is_err() || std::fs::rename(&part, path).is_err() {
        let _ = std::fs::remove_file(&part);
    }
}

/// The access Discord holds for the Spotify account linked there.
async fn spotify_access(session: &Session) -> Option<Secret> {
    let connection = session.spotify_connection().await.ok()??;
    session.spotify_token(&connection).await.ok()
}

/// Asks Spotify which song a title is. Its answer can be a moment behind the program.
async fn identify(session: Arc<Session>, title: Text) -> Option<SpotifyTrack> {
    let token = spotify_access(&session).await?;
    let api = SpotifyApi::new(session.transports().http.clone());
    for wait in [0, 2, 4] {
        tokio::time::sleep(Duration::from_secs(wait)).await;
        match api.now_playing(&token).await {
            Ok(Some(found)) if found.title == *title => return Some(found),
            Ok(_) => {}
            Err(_) => return None,
        }
    }
    None
}

/// Plays a song in Spotify on this computer, or wherever the linked account is active.
async fn play(session: Arc<Session>, song: Text, start: i64, programs: bool) -> Option<String> {
    play_with(session, song, start, programs, |id, position| {
        MusicPlayer::play(&id, position)
    })
    .await
}

/// [`play`] with the local player supplied, so tests do not touch Spotify desktop.
async fn play_with(
    session: Arc<Session>,
    song: Text,
    start: i64,
    programs: bool,
    local: impl FnOnce(String, i64) -> Result<(), MusicError> + Send + 'static,
) -> Option<String> {
    let position = (now_ms() - start).max(0);
    let mut api_error = None;
    if let Some(token) = spotify_access(&session).await {
        match SpotifyApi::new(session.transports().http.clone())
            .play(&token, &song, position.unsigned_abs())
            .await
        {
            Ok(()) => return None,
            Err(error) => api_error = Some(error),
        }
    }
    if programs {
        let id = song.clone();
        let done = tokio::task::spawn_blocking(move || local(id.to_string(), position)).await;
        match done {
            Ok(Ok(())) => return None,
            Ok(Err(MusicError::InvalidId)) => return Some("This song can’t be played.".into()),
            _ => {}
        }
    }
    if let Some(error) = api_error {
        return Some(match error {
            SpotifyError::NoActiveDevice => "Open Spotify to listen along.".into(),
            error => error.to_string(),
        });
    }
    Some("Open Spotify to listen along.".into())
}

impl Local {
    pub fn new(
        options: Option<LocalOptions>,
        events: mpsc::UnboundedSender<BridgeEvent>,
    ) -> (Self, mpsc::UnboundedReceiver<LocalEvent>) {
        let (tx, rx) = mpsc::unbounded_channel();
        let local = Self {
            options,
            events,
            tx,
            account: None,
            server: None,
            server_failed: false,
            list: None,
            list_loading: false,
            games: None,
            music: None,
            music_starting: false,
            track: None,
            rich: RichPresence::default(),
            directory: AppDirectory::default(),
            round: 0,
            payloads: Vec::new(),
            named: Vec::new(),
            told: Vec::new(),
            join: None,
            requests: Vec::new(),
            ask: None,
            following: None,
            play_round: 0,
            follow_round: 0,
        };
        (local, rx)
    }

    /// What to send as this account's activities.
    pub fn payloads(&self) -> &[Value] {
        &self.payloads
    }

    fn notice(&self, text: impl Into<String>, is_error: bool) {
        let _ = self.events.send(BridgeEvent::Notice {
            text: text.into(),
            is_error,
        });
    }

    /// Shows in the window what others can see.
    pub fn tell(&mut self, status: UserStatus) {
        let next = if status == UserStatus::Invisible {
            Vec::new()
        } else {
            self.named.clone()
        };
        if next != self.told {
            self.told.clone_from(&next);
            let _ = self.events.send(BridgeEvent::OwnActivities(next));
        }
    }

    /// Starts and stops what the settings and the account ask for. Returns true if the
    /// presence has to be sent again.
    pub async fn sync(&mut self, controller: &SessionController, settings: &Settings) -> bool {
        if controller.session().is_none() {
            self.account = None;
        }
        let Some(options) = self.options.clone() else {
            return false;
        };
        let Some(account) = self.account.clone() else {
            self.stop();
            return false;
        };

        let apps = settings.share_rich_presence.0;
        if !apps {
            self.server = None;
            self.join = None;
        } else if self.server.is_none() && !self.server_failed {
            let user = controller
                .reducer
                .directory
                .users
                .get(&account)
                .map(|user| RpcUser {
                    id: account.clone(),
                    username: user.handle.clone(),
                    global_name: user.name.clone(),
                    avatar: user.avatar.clone(),
                })
                .unwrap_or_else(|| RpcUser {
                    id: account.clone(),
                    ..RpcUser::default()
                });
            let (tx, mut rx) = mpsc::unbounded_channel();
            let forward = self.tx.clone();
            tokio::spawn(async move {
                while let Some(event) = rx.recv().await {
                    if forward.send(LocalEvent::App(event)).is_err() {
                        break;
                    }
                }
            });
            match RpcServer::start(options.endpoint, user, tx).await {
                Ok(server) => self.server = Some(server),
                Err(_) => {
                    self.server_failed = true;
                    self.notice("Games can’t connect to Houki right now.", true);
                }
            }
        }

        let games = settings.share_detected_games.0 && options.programs;
        if !games {
            self.games = None;
        } else if self.games.is_none() {
            if let Some(list) = self.list.clone() {
                let tx = self.tx.clone();
                self.games = Some(GameWatch::start(
                    list,
                    SystemProcesses,
                    SCAN_EVERY,
                    move |game| {
                        let _ = tx.send(LocalEvent::Game(game));
                    },
                ));
            } else if !self.list_loading
                && let Some(session) = controller.session().cloned()
            {
                self.list_loading = true;
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let _ = tx.send(LocalEvent::Games(load_list(session, options.cache).await));
                });
            }
        }

        let songs = settings.share_spotify.0;
        let listen = (songs || self.following.is_some()) && options.programs;
        if !listen {
            self.drop_music();
            self.track = None;
        } else if self.music.is_none() && !self.music_starting {
            self.music_starting = true;
            let (tx, done) = (self.tx.clone(), self.tx.clone());
            tokio::task::spawn_blocking(move || {
                let watch = MusicWatch::start(move |track| {
                    let _ = tx.send(LocalEvent::Music(track));
                });
                let _ = done.send(LocalEvent::Watching(watch));
            });
        }

        let changed = self.rich.clear_kind(|source| match source {
            Source::App(_) => apps,
            Source::Game => games,
            Source::Music => songs,
        });
        changed && self.resolve(controller)
    }

    /// Elsewhere, because it waits for Spotify to answer what it was last asked.
    fn drop_music(&mut self) {
        if let Some(watch) = self.music.take() {
            std::thread::spawn(move || drop(watch));
        }
    }

    fn stop(&mut self) {
        self.server = None;
        self.server_failed = false;
        self.games = None;
        self.drop_music();
        self.track = None;
        self.rich.clear();
        self.round += 1;
        self.payloads.clear();
        self.named.clear();
        self.join = None;
        self.requests.clear();
        self.ask = None;
        if self.following.take().is_some() {
            let _ = self.events.send(BridgeEvent::Listening(None));
        }
        self.tell(UserStatus::Online);
    }

    /// Looks up names and pictures for what is shared now. Returns true if there is nothing
    /// to look up.
    fn resolve(&mut self, controller: &SessionController) -> bool {
        self.round += 1;
        let shared = self.rich.shared();
        let (Some(session), Some(account)) = (controller.session().cloned(), self.account.clone())
        else {
            return false;
        };
        if shared.is_empty() {
            self.payloads.clear();
            self.named.clear();
            return true;
        }
        let (round, tx, directory) = (self.round, self.tx.clone(), self.directory.clone());
        tokio::spawn(async move {
            let mut payloads = Vec::with_capacity(shared.len());
            for own in &shared {
                payloads.push(directory.payload(&session, own, &account).await);
            }
            let _ = tx.send(LocalEvent::Payloads { round, payloads });
        });
        false
    }

    fn set(
        &mut self,
        controller: &SessionController,
        source: Source,
        activity: Option<OwnActivity>,
    ) -> bool {
        self.rich.set(source, activity) && self.resolve(controller)
    }

    /// The party of this account's music, or of the one it follows.
    fn party(&self) -> String {
        match (&self.following, &self.account) {
            (Some(following), _) => following.party.to_string(),
            (None, Some(account)) => format!("spotify:{account}"),
            (None, None) => String::new(),
        }
    }

    /// Returns true if the presence has to be sent again.
    pub async fn event(
        &mut self,
        event: LocalEvent,
        controller: &mut SessionController,
        workspace: &mut Workspace,
        settings: &Settings,
    ) -> bool {
        match event {
            LocalEvent::App(event) => {
                if self.server.is_none() {
                    return false;
                }
                self.app_event(event, controller, workspace).await
            }
            LocalEvent::Games(list) => {
                self.list_loading = false;
                if list.is_none() {
                    // Asked again with the next sign-in or change of settings.
                    if settings.share_detected_games.0 {
                        self.notice("Couldn’t load the list of games.", true);
                    }
                    return false;
                }
                self.list = list;
                self.sync(controller, settings).await
            }
            LocalEvent::Game(game) => {
                self.games.is_some() && self.set(controller, Source::Game, game.map(game_activity))
            }
            LocalEvent::Watching(watch) => {
                self.music_starting = false;
                self.music = watch.ok();
                if self.music.is_none() {
                    return false;
                }
                // The settings may have changed meanwhile.
                self.sync(controller, settings).await
            }
            LocalEvent::Music(track) => {
                if self.music.is_none() && !self.music_starting {
                    return false;
                }
                self.check_following(track.as_ref());
                self.track = track;
                self.share_song(controller, settings)
            }
            LocalEvent::FollowGap(round) => {
                let matches = self.following.as_ref().is_some_and(|following| {
                    following.round == round && following.gap_round == Some(round)
                });
                if !matches {
                    return false;
                }
                let Some(host) = self
                    .following
                    .as_ref()
                    .map(|following| following.user.clone())
                else {
                    return false;
                };
                if Self::song_of(controller, &host).is_some() {
                    return self.follow(controller, settings).await;
                }
                self.unfollow(controller, settings, true).await
            }
            LocalEvent::Song { track, found } => {
                let current = self
                    .track
                    .as_ref()
                    .is_some_and(|now| now.title == track.title && now.artist == track.artist);
                if !current || !settings.share_spotify.0 {
                    return false;
                }
                let now = self.track.clone().unwrap_or(track);
                let activity = found
                    .as_ref()
                    .and_then(|found| song_activity(&now, Some(found), &self.party()));
                self.set(controller, Source::Music, activity)
            }
            LocalEvent::Payloads { round, payloads } => {
                if round != self.round {
                    return false;
                }
                let mut shared = self.rich.shared();
                shared.truncate(payloads.len());
                self.payloads.clear();
                self.named.clear();
                for (mut own, payload) in shared.into_iter().zip(payloads) {
                    // Without a name there is nothing Discord would show.
                    let Some(payload) = payload else { continue };
                    if let Some(name) = payload.get("name").and_then(Value::as_str) {
                        own.name = name.into();
                    }
                    // The pictures Discord knows, not what the game calls them.
                    let picture = |key: &str| {
                        let assets = payload.get("assets");
                        let id = assets.and_then(|a| a.get(key)).and_then(Value::as_str);
                        Text::from(id.unwrap_or_default())
                    };
                    own.large_image = picture("large_image");
                    own.small_image = picture("small_image");
                    self.named.push(own);
                    self.payloads.push(payload);
                }
                true
            }
            LocalEvent::Secret { app_id, result } => {
                match result {
                    Ok(secret) => self.enter(app_id, secret),
                    Err(error) => self.notice(error, true),
                }
                false
            }
            LocalEvent::Address(result) => {
                match result {
                    Ok(address) => {
                        let _ = self.events.send(BridgeEvent::OpenUrl(address));
                    }
                    Err(error) => self.notice(error, true),
                }
                false
            }
            LocalEvent::Played { round, error } => {
                if let Some(error) = error
                    && round == self.play_round
                    && self.following.is_some()
                {
                    self.notice(error, true);
                    return self.unfollow(controller, settings, false).await;
                }
                false
            }
        }
    }

    fn share_song(&mut self, controller: &SessionController, settings: &Settings) -> bool {
        if !settings.share_spotify.0 {
            return false;
        }
        let Some(track) = self.track.clone().filter(|track| track.playing) else {
            return self.set(controller, Source::Music, None);
        };
        // Windows names the song but not its id. Elsewhere a song without one is an ad.
        if track.id.is_empty() && cfg!(windows) {
            let known = self
                .rich
                .find(None)
                .filter(|own| own.details == track.title && own.large_text == track.album)
                .cloned();
            if let Some(mut own) = known {
                let start = track.at_ms - track.position_ms;
                own.start = Some(start);
                own.end = (track.duration_ms > 0).then_some(start + track.duration_ms);
                own.party_id = self.party().into();
                return self.set(controller, Source::Music, Some(own));
            }
            let changed = self.set(controller, Source::Music, None);
            if let Some(session) = controller.session().cloned() {
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let found = identify(session, track.title.clone()).await;
                    let _ = tx.send(LocalEvent::Song { track, found });
                });
            }
            return changed;
        }
        let activity = song_activity(&track, None, &self.party());
        self.set(controller, Source::Music, activity)
    }

    async fn app_event(
        &mut self,
        event: RpcEvent,
        controller: &mut SessionController,
        workspace: &mut Workspace,
    ) -> bool {
        match event {
            RpcEvent::Activity {
                client, activity, ..
            } => {
                return self.set(
                    controller,
                    Source::App(client),
                    activity.map(|activity| *activity),
                );
            }
            RpcEvent::Subscribed { app_id } => {
                if let Some((wanted, secret, at)) = self.join.take() {
                    if at.elapsed() > JOIN_WAIT {
                        return false;
                    }
                    if wanted == app_id
                        && self
                            .server
                            .as_ref()
                            .is_some_and(|server| server.join(&app_id, secret.expose()))
                    {
                        return false;
                    }
                    self.join = Some((wanted, secret, at));
                }
            }
            // Only for someone who asked: no program may write to others by itself.
            RpcEvent::InviteUser { app_id, user_id } => {
                if self.take_request(&app_id, &user_id)
                    && let Some(room) = crate::members::direct_message(workspace, &user_id)
                {
                    self.invite(room, Some(app_id), controller, workspace).await;
                }
            }
            RpcEvent::DeclineUser { app_id, user_id } => {
                self.take_request(&app_id, &user_id);
            }
        }
        false
    }

    fn take_request(&mut self, app_id: &str, user: &str) -> bool {
        self.requests
            .retain(|request| request.at.elapsed() < REQUEST_AGE);
        let before = self.requests.len();
        self.requests
            .retain(|request| &*request.app_id != app_id || &*request.user != user);
        self.requests.len() < before
    }

    /// Lets the game in on an accepted invitation, now or once it runs.
    fn enter(&mut self, app_id: Id, secret: Secret) {
        let Some(server) = &self.server else {
            return;
        };
        if server.join(&app_id, secret.expose()) {
            return;
        }
        self.join = Some((app_id.clone(), secret, Instant::now()));
        self.notice("Start the game to join.", false);
        let _ = self.events.send(BridgeEvent::LaunchGame(app_id));
    }

    /// Takes the commands that are about activities and gives the others back. True if the
    /// presence has to be sent again.
    pub async fn command(
        &mut self,
        cmd: BridgeCmd,
        controller: &mut SessionController,
        workspace: &mut Workspace,
        settings: &Settings,
    ) -> (Option<BridgeCmd>, bool) {
        match cmd {
            BridgeCmd::InviteToActivity { room_id, app_id } => {
                self.invite(room_id, app_id, controller, workspace).await;
            }
            BridgeCmd::AskToJoin { user_id, app_id } => {
                self.ask_to_join(user_id, app_id, controller, workspace)
                    .await;
            }
            BridgeCmd::JoinActivity {
                user_id,
                app_id,
                room_id,
                message_id,
            } => {
                if self.server.is_none() {
                    self.notice(
                        "To join games, turn on activity sharing in Preferences → Privacy.",
                        true,
                    );
                    return (None, false);
                }
                let session_id = controller
                    .reducer
                    .directory
                    .presence
                    .get(&user_id)
                    .and_then(|presence| {
                        presence
                            .activities
                            .iter()
                            .find(|a| a.application_id == app_id && !a.party_id.is_empty())
                    })
                    .map(|activity| activity.session_id.clone());
                let (Some(session_id), Some(session)) = (session_id, controller.session().cloned())
                else {
                    self.notice("This invite has ended.", true);
                    return (None, false);
                };
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    let result = session
                        .activity_secret(
                            &user_id,
                            &session_id,
                            &app_id,
                            Some((&*room_id, &*message_id)),
                        )
                        .await
                        .map_err(|_| "Couldn’t join. The invite may have ended.".to_owned());
                    let _ = tx.send(LocalEvent::Secret { app_id, result });
                });
            }
            BridgeCmd::ListenAlong { user_id } => {
                return (None, self.listen_along(user_id, controller, settings).await);
            }
            BridgeCmd::StopListening => {
                return (None, self.unfollow(controller, settings, true).await);
            }
            BridgeCmd::OpenActivityButton {
                user_id,
                app_id,
                index,
            } => {
                let session_id = controller
                    .reducer
                    .directory
                    .presence
                    .get(&user_id)
                    .and_then(|presence| {
                        presence
                            .activities
                            .iter()
                            .find(|a| a.application_id == app_id && a.buttons.len() > index)
                    })
                    .map(|activity| activity.session_id.clone());
                if let (Some(session_id), Some(session)) =
                    (session_id, controller.session().cloned())
                {
                    let tx = self.tx.clone();
                    tokio::spawn(async move {
                        let result = session
                            .activity_metadata_buttons(&user_id, &session_id, &app_id)
                            .await
                            .ok()
                            .and_then(|addresses| addresses.into_iter().nth(index))
                            .ok_or_else(|| "Couldn’t open this link.".to_owned());
                        let _ = tx.send(LocalEvent::Address(result));
                    });
                }
            }
            other => return (Some(other), false),
        }
        (None, false)
    }

    async fn invite(
        &mut self,
        room: Id,
        app_id: Option<Id>,
        controller: &mut SessionController,
        workspace: &mut Workspace,
    ) {
        let own = self
            .told
            .iter()
            .find(|own| match &app_id {
                Some(id) => own.app_id.as_ref() == Some(id) && own.joinable(),
                None => own.is_spotify(),
            })
            .cloned();
        let Some(own) = own else {
            self.notice("No activity available for invites.", true);
            return;
        };
        let kind = if own.is_spotify() {
            InviteKind::Listen
        } else {
            InviteKind::Join
        };
        let party = own.party_id.to_string();
        let send = ActivitySend::Invite {
            room_id: room.clone(),
            app_id,
        };
        let outcome = controller
            .invite_to_activity(workspace, &room, kind, own.app_id, party, Utc::now, None)
            .await;
        self.report(send, room, outcome, workspace, controller);
    }

    fn report(
        &self,
        send: ActivitySend,
        room: Id,
        outcome: SendOutcome,
        workspace: &Workspace,
        controller: &SessionController,
    ) {
        if let SendOutcome::NeedsFirstConfirmation { prompt } = outcome {
            let _ = self
                .events
                .send(BridgeEvent::ConfirmActivity { prompt, send });
            return;
        }
        if matches!(outcome, SendOutcome::Sent(_)) {
            let text = match send {
                ActivitySend::Invite { .. } => "Invite sent.",
                ActivitySend::Ask { .. } => "Asked to join.",
            };
            self.notice(text, false);
        }
        if let SendOutcome::SessionRejected {
            rejection, message, ..
        } = outcome
        {
            let _ = self.events.send(BridgeEvent::Rejected {
                rejection,
                reason: message,
            });
        }
        let _ = self.events.send(BridgeEvent::SendResult {
            restored_draft: workspace.room(&room).map(|r| Box::new(snapshot_room(r))),
            room_id: room,
            outcome,
            draft: None,
        });
        super::emit_state(&self.events, controller.state());
    }

    async fn ask_to_join(
        &mut self,
        user: Id,
        app_id: Id,
        controller: &mut SessionController,
        workspace: &mut Workspace,
    ) {
        let party = controller
            .reducer
            .directory
            .presence
            .get(&user)
            .and_then(|presence| {
                presence
                    .activities
                    .iter()
                    .find(|a| a.application_id == app_id && a.joinable())
            })
            .map(|activity| activity.party_id.to_string());
        let (Some(party), Some(session)) = (party, controller.session().cloned()) else {
            self.notice("You can’t join this game anymore.", true);
            return;
        };
        if let Some(room) = crate::members::direct_message(workspace, &user) {
            let send = ActivitySend::Ask {
                user_id: user,
                app_id: app_id.clone(),
            };
            let outcome = controller
                .ask_to_join(workspace, &room, app_id, party, Utc::now, None)
                .await;
            self.report(send, room, outcome, workspace, controller);
            return;
        }
        let opened = actions::create_dm(&session, &user).await.ok();
        let room = opened
            .as_ref()
            .and_then(|channel| channel.get("id"))
            .and_then(Value::as_str);
        match room {
            // Sent once the conversation is there.
            Some(room) => {
                self.ask = Some(PendingAsk {
                    user,
                    room: room.into(),
                    app_id,
                    party,
                    at: Instant::now(),
                });
                self.send_ask(controller, workspace).await;
            }
            None => self.notice("Couldn’t open a DM to ask to join.", true),
        }
    }

    async fn send_ask(&mut self, controller: &mut SessionController, workspace: &mut Workspace) {
        let Some(ask) = self.ask.take() else { return };
        if ask.at.elapsed() > DIRECT_WAIT {
            return;
        }
        if workspace.room(&ask.room).is_none() {
            self.ask = Some(ask);
            return;
        }
        let send = ActivitySend::Ask {
            user_id: ask.user,
            app_id: ask.app_id.clone(),
        };
        let outcome = controller
            .ask_to_join(workspace, &ask.room, ask.app_id, ask.party, Utc::now, None)
            .await;
        self.report(send, ask.room, outcome, workspace, controller);
    }

    /// Reads what a batch of session updates means here. Returns true if the presence has
    /// to be sent again.
    pub async fn updates(
        &mut self,
        updates: &[SessionUpdate],
        controller: &mut SessionController,
        workspace: &mut Workspace,
        settings: &Settings,
    ) -> bool {
        let mut send = false;
        for update in updates {
            match update {
                SessionUpdate::Ready { self_id } => {
                    if self.account.as_ref() != Some(self_id) {
                        self.stop();
                        self.account = Some(self_id.clone());
                    }
                    self.sync(controller, settings).await;
                    // Whatever changed while there was no connection.
                    send = true;
                }
                SessionUpdate::Resumed => send = true,
                SessionUpdate::PresenceUpdated(user)
                    if self.following.as_ref().is_some_and(|f| f.user == *user) =>
                {
                    send |= self.follow(controller, settings).await;
                }
                SessionUpdate::MemberListUpdated { .. } if self.following.is_some() => {
                    send |= self.follow(controller, settings).await;
                }
                SessionUpdate::DirectRoomsUpdated => self.send_ask(controller, workspace).await,
                SessionUpdate::Alert { post, .. } => self.asked(post),
                _ => {}
            }
        }
        send
    }

    /// Hands a request to join to the game, so it can be answered there too.
    fn asked(&mut self, post: &aaacord_types::Post) {
        let (Some(server), Some(invite)) = (&self.server, &post.invite) else {
            return;
        };
        let Some(app_id) = invite
            .app_id
            .clone()
            .filter(|_| invite.kind == InviteKind::Request)
        else {
            return;
        };
        let ours = self
            .told
            .iter()
            .any(|own| own.app_id.as_ref() == Some(&app_id) && own.party_id == invite.party_id);
        if !ours || self.account.as_ref() == Some(&post.user_id) {
            return;
        }
        let user = RpcUser {
            id: post.user_id.clone(),
            username: post.handle.clone(),
            global_name: post.author.clone(),
            avatar: post.avatar.clone().unwrap_or_default(),
        };
        if server.join_request(&app_id, &user) {
            if self.requests.len() >= MAX_REQUESTS {
                self.requests.remove(0);
            }
            self.requests.push(Request {
                user: post.user_id.clone(),
                app_id,
                at: Instant::now(),
            });
        }
    }

    /// The song someone shares, as something to follow.
    fn song_of(controller: &SessionController, user: &Id) -> Option<Following> {
        let presence = controller.reducer.directory.presence.get(user)?;
        let song = presence.activities.iter().find(|a| a.can_listen_along())?;
        Some(Following {
            user: user.clone(),
            party: song.party_id.clone(),
            song: song.sync_id.clone(),
            title: song.details.clone(),
            start: song.start.unwrap_or_else(now_ms),
            end: song.end,
            asked: Instant::now(),
            round: 0,
            gap_round: None,
        })
    }

    async fn listen_along(
        &mut self,
        user: Id,
        controller: &SessionController,
        settings: &Settings,
    ) -> bool {
        if self.account.as_ref() == Some(&user) {
            return false;
        }
        let Some(next) = Self::song_of(controller, &user) else {
            self.notice("They stopped listening.", true);
            return false;
        };
        self.start_song(&next, controller);
        self.following = Some(next);
        let _ = self.events.send(BridgeEvent::Listening(Some(user)));
        let mut send = self.sync(controller, settings).await;
        send |= self.share_song(controller, settings);
        send
    }

    fn start_song(&mut self, next: &Following, controller: &SessionController) {
        let Some(session) = controller.session().cloned() else {
            return;
        };
        self.play_round += 1;
        let (round, tx) = (self.play_round, self.tx.clone());
        let (song, start) = (next.song.clone(), next.start);
        let programs = self.options.as_ref().is_some_and(|o| o.programs);
        tokio::spawn(async move {
            let error = play(session, song, start, programs).await;
            let _ = tx.send(LocalEvent::Played { round, error });
        });
    }

    /// Plays on when the other side changed the song or skipped inside it.
    async fn follow(&mut self, controller: &SessionController, settings: &Settings) -> bool {
        let Some(now) = &self.following else {
            return false;
        };
        let host = now.user.clone();
        let Some(mut next) = Self::song_of(controller, &host) else {
            let offline = controller
                .reducer
                .directory
                .presence
                .get(&host)
                .is_some_and(|presence| {
                    matches!(presence.status, Status::Offline | Status::Invisible)
                });
            if offline {
                return self.unfollow(controller, settings, true).await;
            }
            if self
                .following
                .as_ref()
                .is_some_and(|following| following.gap_round.is_none())
            {
                self.follow_round = self.follow_round.wrapping_add(1);
                let round = self.follow_round;
                if let Some(following) = self.following.as_mut() {
                    following.round = round;
                    following.gap_round = Some(round);
                }
                let tx = self.tx.clone();
                tokio::spawn(async move {
                    tokio::time::sleep(FOLLOW_GAP).await;
                    let _ = tx.send(LocalEvent::FollowGap(round));
                });
            }
            return false;
        };
        let now = self.following.as_ref().expect("still following");
        let same = next.song == now.song && (next.start - now.start).abs() <= DRIFT_MS;
        let party = next.party != now.party;
        let round = if now.gap_round.is_some() {
            now.round.wrapping_add(1)
        } else {
            now.round
        };
        if same {
            next.asked = now.asked;
        }
        next.round = round;
        next.gap_round = None;
        if !same {
            self.start_song(&next, controller);
        }
        self.following = Some(next);
        party && self.share_song(controller, settings)
    }

    /// Whoever picks another song or pauses here no longer listens along.
    fn check_following(&mut self, track: Option<&Track>) {
        let Some(following) = &self.following else {
            return;
        };
        let ending = following
            .end
            .is_some_and(|end| now_ms() >= end.saturating_sub(SONG_END_MS));
        let transitioning = track.is_some_and(|track| {
            (track.duration_ms > 0
                && track.position_ms.saturating_add(TRACK_END_MS) >= track.duration_ms)
                || (!track.playing && track.duration_ms > 0 && track.position_ms <= TRACK_RESET_MS)
        });
        if following.asked.elapsed() < SETTLE || ending || transitioning {
            return;
        }
        let same = track.is_some_and(|track| {
            track.playing
                && if track.id.is_empty() {
                    track
                        .title
                        .trim()
                        .eq_ignore_ascii_case(following.title.trim())
                } else {
                    track.id == following.song
                }
        });
        if !same {
            self.following = None;
            let _ = self.events.send(BridgeEvent::Listening(None));
        }
    }

    async fn unfollow(
        &mut self,
        controller: &SessionController,
        settings: &Settings,
        pause: bool,
    ) -> bool {
        if self.following.take().is_none() {
            return false;
        }
        self.play_round += 1;
        let _ = self.events.send(BridgeEvent::Listening(None));
        if pause && self.options.as_ref().is_some_and(|o| o.programs) {
            tokio::task::spawn_blocking(|| {
                let _ = MusicPlayer::pause();
            });
        }
        let mut send = self.share_song(controller, settings);
        send |= self.sync(controller, settings).await;
        send
    }
}

/// The address that starts a game which registered itself with Discord.
pub(crate) fn launch_address(app_id: &str) -> Option<String> {
    is_snowflake(app_id).then(|| format!("discord-{app_id}://"))
}

#[cfg(all(test, target_os = "linux"))]
mod tests;
