//! Spotify on this computer: what plays, and playing along.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

use aaacord_types::Text;
use std::fmt;
use std::time::{SystemTime, UNIX_EPOCH};

/// Position drift threshold in milliseconds before emitting a seek update or seeking.
pub(crate) const SEEK_THRESHOLD_MS: i64 = 2_000;

/// What Spotify is currently playing on this computer.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Track {
    /// Spotify track id, empty if unknown.
    pub id: Text,
    pub title: Text,
    pub artist: Text,
    pub album: Text,
    /// Spotify image id, empty if unknown.
    pub art: Text,
    pub duration_ms: i64,
    pub position_ms: i64,
    /// Unix milliseconds when `position_ms` was read.
    pub at_ms: i64,
    pub playing: bool,
}

/// Errors from watching or controlling Spotify.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MusicError {
    NotRunning,
    InvalidId,
    Unavailable(String),
    Failed(String),
}

impl fmt::Display for MusicError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotRunning => f.write_str("Spotify is not running"),
            Self::InvalidId => f.write_str("invalid Spotify track id"),
            Self::Unavailable(msg) => write!(f, "media control unavailable: {msg}"),
            Self::Failed(msg) => write!(f, "media control failed: {msg}"),
        }
    }
}

impl std::error::Error for MusicError {}

/// Watches Spotify desktop playback on this computer. Stops when dropped.
pub struct MusicWatch {
    #[cfg(target_os = "linux")]
    _inner: linux::Watch,
    #[cfg(windows)]
    _inner: windows::Watch,
}

impl MusicWatch {
    /// Reports Spotify desktop only. `None` when it closes. Event driven, no polling.
    pub fn start(
        changed: impl Fn(Option<Track>) + Send + Sync + 'static,
    ) -> Result<MusicWatch, MusicError> {
        #[cfg(target_os = "linux")]
        {
            Ok(MusicWatch {
                _inner: linux::Watch::start(changed)?,
            })
        }
        #[cfg(windows)]
        {
            Ok(MusicWatch {
                _inner: windows::Watch::start(changed)?,
            })
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = changed;
            Err(MusicError::Unavailable("unsupported platform".into()))
        }
    }
}

/// Blocking controls for Spotify desktop on this computer.
pub struct MusicPlayer;

impl MusicPlayer {
    /// Plays a track from a position. `Err(MusicError::NotRunning)` if Spotify is not open.
    pub fn play(track_id: &str, position_ms: i64) -> Result<(), MusicError> {
        if !is_valid_track_id(track_id) {
            return Err(MusicError::InvalidId);
        }
        #[cfg(target_os = "linux")]
        {
            linux::play(track_id, position_ms)
        }
        #[cfg(windows)]
        {
            windows::play(track_id, position_ms)
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            let _ = position_ms;
            Err(MusicError::Unavailable("unsupported platform".into()))
        }
    }

    pub fn pause() -> Result<(), MusicError> {
        #[cfg(target_os = "linux")]
        {
            linux::pause()
        }
        #[cfg(windows)]
        {
            windows::pause()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            Err(MusicError::Unavailable("unsupported platform".into()))
        }
    }
}

/// Validates a Spotify track id (`[A-Za-z0-9]{22}`).
pub(crate) fn is_valid_track_id(s: &str) -> bool {
    s.len() == 22 && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Validates a Spotify image id (`[A-Za-z0-9]{1,128}`).
pub(crate) fn is_valid_image_id(s: &str) -> bool {
    (1..=128).contains(&s.len()) && s.bytes().all(|b| b.is_ascii_alphanumeric())
}

/// Extracts a validated Spotify track id from an MPRIS `mpris:trackid` value.
/// Ads, episodes, and malformed ids return empty.
pub(crate) fn parse_track_id(raw: &str) -> &str {
    let candidate = raw
        .strip_prefix("/com/spotify/track/")
        .or_else(|| raw.strip_prefix("spotify:track:"));
    match candidate {
        Some(id) if is_valid_track_id(id) => id,
        _ => "",
    }
}

/// Extracts a validated Spotify image id from an MPRIS `mpris:artUrl` value.
pub(crate) fn parse_art_id(raw: &str) -> &str {
    let candidate = raw
        .strip_prefix("https://i.scdn.co/image/")
        .or_else(|| raw.strip_prefix("http://i.scdn.co/image/"))
        .or_else(|| raw.strip_prefix("https://open.spotify.com/image/"));
    match candidate {
        Some(id) if is_valid_image_id(id) => id,
        _ => "",
    }
}

#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn is_spotify_bus_name(name: &str) -> bool {
    name == "org.mpris.MediaPlayer2.spotify" || name.starts_with("org.mpris.MediaPlayer2.spotify.")
}

#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) fn is_spotify_aumid(aumid: &str) -> bool {
    aumid.to_ascii_lowercase().contains("spotify")
}

/// Decoded MPRIS metadata fields before turning into a [`Track`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) struct RawMprisMetadata {
    pub track_id: String,
    pub title: String,
    pub artists: Vec<String>,
    pub album: String,
    pub art_url: String,
    pub length_us: i64,
}

/// Builds a [`Track`] from decoded MPRIS metadata, playback status, and position.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub(crate) fn track_from_mpris(
    meta: &RawMprisMetadata,
    playback_status: &str,
    position_us: i64,
    at_ms: i64,
) -> Option<Track> {
    let id = parse_track_id(&meta.track_id);
    if id.is_empty() && meta.title.is_empty() {
        return None;
    }
    let art = parse_art_id(&meta.art_url);
    let artist = meta
        .artists
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join("; ");
    Some(Track {
        id: id.into(),
        title: meta.title.as_str().into(),
        artist: artist.into(),
        album: meta.album.as_str().into(),
        art: art.into(),
        duration_ms: (meta.length_us / 1_000).max(0),
        position_ms: (position_us / 1_000).max(0),
        at_ms,
        playing: playback_status == "Playing",
    })
}

/// Returns whether `actual_ms` has drifted more than [`SEEK_THRESHOLD_MS`] from `expected_ms`.
pub(crate) fn drifted_past_threshold(actual_ms: i64, expected_ms: i64) -> bool {
    (actual_ms - expected_ms).abs() > SEEK_THRESHOLD_MS
}

/// Filters redundant updates and routine timeline ticks so only real changes emit callbacks.
#[derive(Debug, Default)]
pub(crate) struct TrackFilter {
    last: Option<Track>,
}

impl TrackFilter {
    /// Returns `Some(next)` when the caller should invoke the callback.
    pub(crate) fn update(&mut self, next: Option<Track>) -> Option<Option<Track>> {
        match (&self.last, &next) {
            (None, None) => None,
            (Some(_), None) => {
                self.last = None;
                Some(None)
            }
            (None, Some(t)) => {
                self.last = Some(t.clone());
                Some(next)
            }
            (Some(prev), Some(curr)) => {
                let meta_changed = prev.id != curr.id
                    || prev.title != curr.title
                    || prev.artist != curr.artist
                    || prev.album != curr.album
                    || prev.art != curr.art
                    || prev.duration_ms != curr.duration_ms
                    || prev.playing != curr.playing;

                if meta_changed {
                    self.last = Some(curr.clone());
                    return Some(next);
                }

                let expected_pos = if prev.playing {
                    prev.position_ms
                        .saturating_add(curr.at_ms.saturating_sub(prev.at_ms).max(0))
                } else {
                    prev.position_ms
                };

                if drifted_past_threshold(curr.position_ms, expected_pos) {
                    self.last = Some(curr.clone());
                    Some(next)
                } else {
                    None
                }
            }
        }
    }
}

pub(crate) fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_track_and_image_ids() {
        assert!(is_valid_track_id("4cOdK2wGLETKBW3PvgPWqT"));
        assert!(!is_valid_track_id("short"));
        assert!(!is_valid_track_id("4cOdK2wGLETKBW3PvgPWqT1"));
        assert!(!is_valid_track_id("4cOdK2wGLETKBW3PvgPWq!"));
        assert!(!is_valid_track_id("4cOdK2wGLETKBW3PvgPW/T"));

        assert!(is_valid_image_id("ab67616d0000b273a1b2c3d4"));
        assert!(!is_valid_image_id(""));
        assert!(!is_valid_image_id(&"a".repeat(129)));
        assert!(!is_valid_image_id("abc/def"));
        assert!(!is_valid_image_id("abc?foo=bar"));
    }

    #[test]
    fn parses_track_and_art_ids_and_rejects_ads_and_episodes() {
        assert_eq!(
            parse_track_id("/com/spotify/track/4cOdK2wGLETKBW3PvgPWqT"),
            "4cOdK2wGLETKBW3PvgPWqT"
        );
        assert_eq!(
            parse_track_id("spotify:track:4cOdK2wGLETKBW3PvgPWqT"),
            "4cOdK2wGLETKBW3PvgPWqT"
        );
        assert_eq!(parse_track_id("/com/spotify/ad/4cOdK2wGLETKBW3PvgPWqT"), "");
        assert_eq!(
            parse_track_id("/com/spotify/episode/4cOdK2wGLETKBW3PvgPWqT"),
            ""
        );
        assert_eq!(parse_track_id("spotify:episode:4cOdK2wGLETKBW3PvgPWqT"), "");
        assert_eq!(parse_track_id("/com/spotify/track/bad;rm -rf /"), "");

        assert_eq!(
            parse_art_id("https://i.scdn.co/image/ab67616d0000b27312345678"),
            "ab67616d0000b27312345678"
        );
        assert_eq!(parse_art_id("https://evil.example/image/abc123"), "");
        assert_eq!(parse_art_id("https://i.scdn.co/image/abc?x=1"), "");
    }

    #[test]
    fn parses_mpris_metadata_to_track() {
        let meta = RawMprisMetadata {
            track_id: "/com/spotify/track/4cOdK2wGLETKBW3PvgPWqT".into(),
            title: "Never Gonna Give You Up".into(),
            artists: vec!["Rick Astley".into(), " ".into()],
            album: "Whenever You Need Somebody".into(),
            art_url: "https://i.scdn.co/image/ab67616d0000b273abcd".into(),
            length_us: 213_573_000,
        };
        let track = track_from_mpris(&meta, "Playing", 12_345_000, 1_700_000_000_000).unwrap();
        assert_eq!(track.id.as_ref(), "4cOdK2wGLETKBW3PvgPWqT");
        assert_eq!(track.title.as_ref(), "Never Gonna Give You Up");
        assert_eq!(track.artist.as_ref(), "Rick Astley");
        assert_eq!(track.album.as_ref(), "Whenever You Need Somebody");
        assert_eq!(track.art.as_ref(), "ab67616d0000b273abcd");
        assert_eq!(track.duration_ms, 213_573);
        assert_eq!(track.position_ms, 12_345);
        assert!(track.playing);

        let empty = RawMprisMetadata::default();
        assert!(track_from_mpris(&empty, "Stopped", 0, 0).is_none());
    }

    #[test]
    fn track_filter_suppresses_ticks_and_emits_seeks_and_changes() {
        let mut filter = TrackFilter::default();
        let base = Track {
            id: "4cOdK2wGLETKBW3PvgPWqT".into(),
            title: "Song".into(),
            artist: "Artist".into(),
            album: "Album".into(),
            art: "img123".into(),
            duration_ms: 200_000,
            position_ms: 10_000,
            at_ms: 100_000,
            playing: true,
        };

        assert!(filter.update(None).is_none());
        assert!(filter.update(Some(base.clone())).is_some());

        // Routine 1 s tick: expected 11_000, actual 11_200 -> suppressed.
        let mut tick = base.clone();
        tick.at_ms = 101_000;
        tick.position_ms = 11_200;
        assert!(filter.update(Some(tick)).is_none());

        // Seek forward by 5 s -> emitted.
        let mut seek = base.clone();
        seek.at_ms = 102_000;
        seek.position_ms = 17_500;
        assert!(filter.update(Some(seek.clone())).is_some());

        // Pause -> emitted.
        let mut paused = seek.clone();
        paused.playing = false;
        assert!(filter.update(Some(paused.clone())).is_some());

        // While paused, no time drift expected; small jitter suppressed, >2 s jump emitted.
        let mut paused_jitter = paused.clone();
        paused_jitter.at_ms = 110_000;
        paused_jitter.position_ms = 17_600;
        assert!(filter.update(Some(paused_jitter)).is_none());

        let mut paused_seek = paused;
        paused_seek.at_ms = 110_000;
        paused_seek.position_ms = 30_000;
        assert!(filter.update(Some(paused_seek)).is_some());

        // Close -> None emitted once.
        assert_eq!(filter.update(None), Some(None));
        assert!(filter.update(None).is_none());
    }

    #[test]
    fn bus_name_and_aumid_matching() {
        assert!(is_spotify_bus_name("org.mpris.MediaPlayer2.spotify"));
        assert!(is_spotify_bus_name(
            "org.mpris.MediaPlayer2.spotify.instance1234"
        ));
        assert!(!is_spotify_bus_name("org.mpris.MediaPlayer2.spotifyd"));
        assert!(!is_spotify_bus_name("org.mpris.MediaPlayer2.vlc"));

        assert!(is_spotify_aumid("Spotify.exe"));
        assert!(is_spotify_aumid(
            "SpotifyAB.SpotifyMusic_zpdnekdrzrea0!Spotify"
        ));
        assert!(!is_spotify_aumid("chrome.exe"));
    }

    #[test]
    fn play_rejects_invalid_id_before_touching_bus() {
        assert_eq!(
            MusicPlayer::play("not-valid!", 0),
            Err(MusicError::InvalidId)
        );
    }
}
