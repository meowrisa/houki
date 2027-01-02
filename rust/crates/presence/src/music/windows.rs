//! Windows GSMTC integration for Spotify desktop.

use super::{
    MusicError, Track, TrackFilter, drifted_past_threshold, is_spotify_aumid, unix_now_ms,
};
use std::sync::mpsc;
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};
use windows::Foundation::TypedEventHandler;
use windows::Media::Control::{
    GlobalSystemMediaTransportControlsSession, GlobalSystemMediaTransportControlsSessionManager,
    GlobalSystemMediaTransportControlsSessionPlaybackStatus, MediaPropertiesChangedEventArgs,
    PlaybackInfoChangedEventArgs, SessionsChangedEventArgs, TimelinePropertiesChangedEventArgs,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::Win32::UI::Shell::ShellExecuteW;
use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNOACTIVATE;
use windows::core::{PCWSTR, w};

const DEBOUNCE: Duration = Duration::from_millis(120);
const PLAY_WAIT: Duration = Duration::from_secs(5);
const WINDOWS_TO_UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

struct ComGuard;

impl ComGuard {
    fn init_mta() -> Result<Self, MusicError> {
        // SAFETY: CoInitializeEx initializes COM on the current thread with MTA.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }
            .ok()
            .map_err(|e| MusicError::Unavailable(e.to_string()))?;
        Ok(Self)
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        // SAFETY: matches the successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() };
    }
}

enum Wake {
    SessionsChanged,
    SessionUpdated,
    Stop,
}

struct SubscribedSession {
    session: GlobalSystemMediaTransportControlsSession,
    media_token: i64,
    playback_token: i64,
    timeline_token: i64,
}

impl SubscribedSession {
    fn attach(
        session: GlobalSystemMediaTransportControlsSession,
        tx: &mpsc::Sender<Wake>,
    ) -> windows::core::Result<Self> {
        let tx_m = tx.clone();
        let media_token = session.MediaPropertiesChanged(&TypedEventHandler::<
            GlobalSystemMediaTransportControlsSession,
            MediaPropertiesChangedEventArgs,
        >::new(move |_, _| {
            let _ = tx_m.send(Wake::SessionUpdated);
            Ok(())
        }))?;

        let tx_p = tx.clone();
        let playback_token = session.PlaybackInfoChanged(&TypedEventHandler::<
            GlobalSystemMediaTransportControlsSession,
            PlaybackInfoChangedEventArgs,
        >::new(move |_, _| {
            let _ = tx_p.send(Wake::SessionUpdated);
            Ok(())
        }))?;

        let tx_t = tx.clone();
        let timeline_token = session.TimelinePropertiesChanged(&TypedEventHandler::<
            GlobalSystemMediaTransportControlsSession,
            TimelinePropertiesChangedEventArgs,
        >::new(move |_, _| {
            let _ = tx_t.send(Wake::SessionUpdated);
            Ok(())
        }))?;

        Ok(Self {
            session,
            media_token,
            playback_token,
            timeline_token,
        })
    }

    fn revoke(self) {
        let _ = self.session.RemoveMediaPropertiesChanged(self.media_token);
        let _ = self.session.RemovePlaybackInfoChanged(self.playback_token);
        let _ = self
            .session
            .RemoveTimelinePropertiesChanged(self.timeline_token);
    }
}

pub(super) struct Watch {
    tx: mpsc::Sender<Wake>,
    handle: Option<JoinHandle<()>>,
}

impl Watch {
    pub(super) fn start(
        changed: impl Fn(Option<Track>) + Send + Sync + 'static,
    ) -> Result<Self, MusicError> {
        let (tx, rx) = mpsc::channel();
        let tx_bg = tx.clone();
        let (ready_tx, ready_rx) = mpsc::sync_channel::<Result<(), MusicError>>(1);

        let handle = thread::Builder::new()
            .name("houki-music-watch".into())
            .spawn(move || {
                run_watch(tx_bg, rx, ready_tx, changed);
            })
            .map_err(|e| MusicError::Unavailable(e.to_string()))?;

        match ready_rx.recv() {
            Ok(Ok(())) => Ok(Self {
                tx,
                handle: Some(handle),
            }),
            Ok(Err(e)) => {
                let _ = handle.join();
                Err(e)
            }
            Err(_) => {
                let _ = handle.join();
                Err(MusicError::Unavailable(
                    "watcher exited before ready".into(),
                ))
            }
        }
    }
}

impl Drop for Watch {
    fn drop(&mut self) {
        let _ = self.tx.send(Wake::Stop);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn find_spotify_session(
    manager: &GlobalSystemMediaTransportControlsSessionManager,
) -> Option<GlobalSystemMediaTransportControlsSession> {
    let sessions = manager.GetSessions().ok()?;
    let count = sessions.Size().ok()?;
    for i in 0..count {
        let Ok(session) = sessions.GetAt(i) else {
            continue;
        };
        let Ok(aumid) = session.SourceAppUserModelId() else {
            continue;
        };
        if is_spotify_aumid(&aumid.to_string_lossy()) {
            return Some(session);
        }
    }
    None
}

fn playback_status(
    session: &GlobalSystemMediaTransportControlsSession,
) -> Option<GlobalSystemMediaTransportControlsSessionPlaybackStatus> {
    session
        .GetPlaybackInfo()
        .ok()
        .and_then(|info| info.PlaybackStatus().ok())
}

fn read_session_track(session: &GlobalSystemMediaTransportControlsSession) -> Option<Track> {
    let media = session.TryGetMediaPropertiesAsync().ok()?.join().ok()?;
    let title = media.Title().ok()?.to_string_lossy();
    let artist = media
        .Artist()
        .ok()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    let album = media
        .AlbumTitle()
        .ok()
        .map(|s| s.to_string_lossy())
        .unwrap_or_default();
    if title.is_empty() && artist.is_empty() {
        return None;
    }

    let playing = playback_status(session)
        .is_some_and(|s| s == GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);

    // The position is the one at the last update, which Spotify does not repeat often.
    let now = unix_now_ms();
    let (duration_ms, position_ms) = session
        .GetTimelineProperties()
        .ok()
        .map(|tl| {
            let start = tl.StartTime().map(|d| d.Duration).unwrap_or(0);
            let end = tl.EndTime().map(|d| d.Duration).unwrap_or(0);
            let pos = tl.Position().map(|d| d.Duration).unwrap_or(0);
            let duration = ((end - start) / 10_000).max(0);
            let since = tl.LastUpdatedTime().map_or(0, |at| {
                now - (at.UniversalTime / 10_000 - WINDOWS_TO_UNIX_EPOCH_MS)
            });
            // Never set reads as the year 1601.
            let since = if playing && (0..=duration).contains(&since) {
                since
            } else {
                0
            };
            (
                duration,
                (((pos - start) / 10_000).max(0) + since).min(duration),
            )
        })
        .unwrap_or((0, 0));

    Some(Track {
        id: "".into(),
        title: title.into(),
        artist: artist.into(),
        album: album.into(),
        art: "".into(),
        duration_ms,
        position_ms,
        at_ms: now,
        playing,
    })
}

fn run_watch(
    tx: mpsc::Sender<Wake>,
    rx: mpsc::Receiver<Wake>,
    ready_tx: mpsc::SyncSender<Result<(), MusicError>>,
    changed: impl Fn(Option<Track>) + Send + Sync + 'static,
) {
    let _com = match ComGuard::init_mta() {
        Ok(g) => g,
        Err(e) => {
            let _ = ready_tx.send(Err(e));
            return;
        }
    };

    let manager = match GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.join())
    {
        Ok(m) => m,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Unavailable(e.to_string())));
            return;
        }
    };

    let tx_sc = tx.clone();
    let sessions_token = match manager.SessionsChanged(&TypedEventHandler::<
        GlobalSystemMediaTransportControlsSessionManager,
        SessionsChangedEventArgs,
    >::new(move |_, _| {
        let _ = tx_sc.send(Wake::SessionsChanged);
        Ok(())
    })) {
        Ok(t) => t,
        Err(e) => {
            let _ = ready_tx.send(Err(MusicError::Failed(e.to_string())));
            return;
        }
    };

    let _ = ready_tx.send(Ok(()));

    let mut filter = TrackFilter::default();
    let mut sub =
        find_spotify_session(&manager).and_then(|s| SubscribedSession::attach(s, &tx).ok());
    if let Some(s) = &sub
        && let Some(emit) = filter.update(read_session_track(&s.session))
    {
        changed(emit);
    }

    let mut deadline: Option<Instant> = None;

    loop {
        let msg = match deadline {
            None => match rx.recv() {
                Ok(m) => Some(m),
                Err(_) => break,
            },
            Some(dl) => {
                let wait = dl.saturating_duration_since(Instant::now());
                match rx.recv_timeout(wait) {
                    Ok(m) => Some(m),
                    Err(mpsc::RecvTimeoutError::Timeout) => None,
                    Err(mpsc::RecvTimeoutError::Disconnected) => break,
                }
            }
        };

        match msg {
            Some(Wake::Stop) => break,
            Some(Wake::SessionsChanged) => {
                if let Some(old) = sub.take() {
                    old.revoke();
                }
                sub = find_spotify_session(&manager)
                    .and_then(|s| SubscribedSession::attach(s, &tx).ok());
                if sub.is_none() {
                    deadline = None;
                    if let Some(emit) = filter.update(None) {
                        changed(emit);
                    }
                } else {
                    deadline = Some(Instant::now() + DEBOUNCE);
                }
            }
            Some(Wake::SessionUpdated) => {
                deadline = Some(Instant::now() + DEBOUNCE);
            }
            None => {
                deadline = None;
                if let Some(s) = &sub
                    && let Some(emit) = filter.update(read_session_track(&s.session))
                {
                    changed(emit);
                }
            }
        }
    }

    if let Some(old) = sub.take() {
        old.revoke();
    }
    let _ = manager.RemoveSessionsChanged(sessions_token);
}

pub(super) fn play(track_id: &str, position_ms: i64) -> Result<(), MusicError> {
    let _com = ComGuard::init_mta()?;
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.join())
        .map_err(|e| MusicError::Unavailable(e.to_string()))?;

    let Some(session) = find_spotify_session(&manager) else {
        return Err(MusicError::NotRunning);
    };

    let before = read_session_track(&session).map(|t| (t.title, t.artist));
    let (tx, rx) = mpsc::channel::<()>();
    let media_token = session
        .MediaPropertiesChanged(&TypedEventHandler::<
            GlobalSystemMediaTransportControlsSession,
            MediaPropertiesChangedEventArgs,
        >::new({
            let tx = tx.clone();
            move |_, _| {
                let _ = tx.send(());
                Ok(())
            }
        }))
        .map_err(|e| MusicError::Failed(e.to_string()))?;
    let playback_token = match session.PlaybackInfoChanged(&TypedEventHandler::<
        GlobalSystemMediaTransportControlsSession,
        PlaybackInfoChangedEventArgs,
    >::new(move |_, _| {
        let _ = tx.send(());
        Ok(())
    })) {
        Ok(token) => token,
        Err(e) => {
            let _ = session.RemoveMediaPropertiesChanged(media_token);
            return Err(MusicError::Failed(e.to_string()));
        }
    };

    let started = Instant::now();
    let uri: Vec<u16> = format!("spotify:track:{track_id}\0")
        .encode_utf16()
        .collect();
    // SAFETY: `uri` is null-terminated UTF-16 and `w!("open")` is a static null-terminated literal.
    let res = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(uri.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNOACTIVATE,
        )
    };
    if (res.0 as usize) <= 32 {
        let _ = session.RemoveMediaPropertiesChanged(media_token);
        let _ = session.RemovePlaybackInfoChanged(playback_token);
        return Err(MusicError::Failed("ShellExecuteW failed".into()));
    }

    let deadline = Instant::now() + PLAY_WAIT;
    let mut tried_paused = false;
    let mut tried_switched = false;
    while Instant::now() < deadline {
        let now_meta = read_session_track(&session).map(|t| (t.title, t.artist));
        let switched = now_meta.is_some() && now_meta != before;
        let status = playback_status(&session);
        let mut playing =
            status == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
        let paused = matches!(
            status,
            Some(
                GlobalSystemMediaTransportControlsSessionPlaybackStatus::Paused
                    | GlobalSystemMediaTransportControlsSessionPlaybackStatus::Stopped
            )
        );
        if (switched || paused) && !playing {
            let should_try = if switched {
                !tried_switched
            } else {
                !tried_paused
            };
            if should_try {
                let _ = session.TryPlayAsync().and_then(|op| op.join());
                if switched {
                    tried_switched = true;
                } else {
                    tried_paused = true;
                }
                playing = playback_status(&session)
                    == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
            }
        }
        if switched && playing {
            break;
        }
        let wait = deadline.saturating_duration_since(Instant::now());
        if wait.is_zero() {
            break;
        }
        match rx.recv_timeout(wait) {
            Ok(()) => {}
            Err(mpsc::RecvTimeoutError::Timeout | mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    let _ = session.RemoveMediaPropertiesChanged(media_token);
    let _ = session.RemovePlaybackInfoChanged(playback_token);

    let now_meta = read_session_track(&session).map(|t| (t.title, t.artist));
    let switched = now_meta.is_some() && now_meta != before;
    let playing = playback_status(&session)
        == Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing);
    if !switched && !playing {
        return Err(MusicError::Failed("Spotify did not start the track".into()));
    }

    let target_ms = position_ms
        .max(0)
        .saturating_add(started.elapsed().as_millis() as i64);
    let current_ms = read_session_track(&session)
        .map(|t| t.position_ms)
        .unwrap_or(0);

    if drifted_past_threshold(current_ms, target_ms) {
        let _ = session
            .TryChangePlaybackPositionAsync(target_ms.saturating_mul(10_000))
            .and_then(|op| op.join());
        if playback_status(&session)
            != Some(GlobalSystemMediaTransportControlsSessionPlaybackStatus::Playing)
        {
            let _ = session.TryPlayAsync().and_then(|op| op.join());
        }
    }

    Ok(())
}

pub(super) fn pause() -> Result<(), MusicError> {
    let _com = ComGuard::init_mta()?;
    let manager = GlobalSystemMediaTransportControlsSessionManager::RequestAsync()
        .and_then(|op| op.join())
        .map_err(|e| MusicError::Unavailable(e.to_string()))?;

    let Some(session) = find_spotify_session(&manager) else {
        return Err(MusicError::NotRunning);
    };
    session
        .TryPauseAsync()
        .and_then(|op| op.join())
        .map_err(|e| MusicError::Failed(e.to_string()))?;
    Ok(())
}
