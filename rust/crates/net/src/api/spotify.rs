//! Linked Spotify connection lookup on Discord and direct Spotify Web API calls.

use super::{BAD_ID, array, escape};
use crate::error::{Error, Uncertain};
use crate::rate_limit;
use crate::rest::Session;
use crate::secret::Secret;
use crate::transport::{Body, Headers, HttpRequest, HttpTransport, Method, TransportError};
use aaacord_types::json::Json;
use serde_json::json;
use std::sync::Arc;
use std::time::Duration;

pub const SPOTIFY_API_BASE: &str = "https://api.spotify.com/v1/";
const SPOTIFY_IMAGE_PREFIX: &str = "https://i.scdn.co/image/";
const SPOTIFY_MAX_RESPONSE: usize = 2 * 1024 * 1024;
const SPOTIFY_TIMEOUT: Duration = Duration::from_secs(15);
const DEFAULT_RETRY_AFTER: Duration = Duration::from_secs(10);

/// Currently playing Spotify track.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpotifyTrack {
    pub track_id: String,
    pub title: String,
    pub artists: String,
    pub album: String,
    pub album_id: String,
    pub art_id: String,
    pub duration_ms: u64,
    pub progress_ms: u64,
    pub is_playing: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SpotifyError {
    #[error("Spotify session expired.")]
    Unauthorized,
    #[error("Spotify Premium is required to listen along.")]
    PremiumRequired,
    #[error("No active Spotify device found.")]
    NoActiveDevice,
    #[error("Too many Spotify requests.")]
    RateLimited { retry_after: Duration },
    #[error("{0}")]
    Invalid(&'static str),
    #[error("Spotify request failed ({0}).")]
    Http(u16),
    #[error("Couldn’t reach Spotify.")]
    Network,
    #[error("Spotify timed out.")]
    Timeout,
    #[error("Unexpected response from Spotify.")]
    BadResponse,
}

fn valid_connection_id(value: &str) -> Result<&str, Error> {
    let ok = (1..=128).contains(&value.len())
        && !value.contains("..")
        && !value
            .chars()
            .any(|c| c.is_control() || matches!(c, '/' | '\\' | '?' | '#'));
    if ok {
        Ok(value)
    } else {
        Err(Error::Invalid(BAD_ID))
    }
}

fn valid_track_id(value: &str) -> Result<&str, SpotifyError> {
    if (1..=64).contains(&value.len()) && value.bytes().all(|b| b.is_ascii_alphanumeric()) {
        Ok(value)
    } else {
        Err(SpotifyError::Invalid("Invalid Spotify track."))
    }
}

fn extract_art_id(url: &str) -> Option<String> {
    let id = url.strip_prefix(SPOTIFY_IMAGE_PREFIX)?;
    ((1..=128).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then(|| id.to_owned())
}

impl Session {
    /// Returns the id of the first non-revoked linked Spotify connection, if any.
    pub async fn spotify_connection(&self) -> Result<Option<String>, Error> {
        let items = array(self.get("users/@me/connections").await?)?;
        Ok(items.into_iter().find_map(|item| {
            let is_spotify = item.str_("type") == "spotify";
            let revoked = item.flag("revoked");
            let conn_id = item.str_("id");
            (is_spotify && !revoked && !conn_id.is_empty()).then(|| conn_id.to_owned())
        }))
    }

    /// Requests a fresh Spotify OAuth access token for a linked connection.
    pub async fn spotify_token(&self, connection_id: &str) -> Result<Secret, Error> {
        let connection_id = valid_connection_id(connection_id)?;
        let path = format!(
            "users/@me/connections/spotify/{}/access-token",
            escape(connection_id)
        );
        let data = self.get(&path).await?;
        let token = data.str_("access_token");
        if token.is_empty() {
            return Err(Error::Uncertain(Uncertain::BadResponse));
        }
        Ok(Secret::new(token))
    }
}

/// Direct Spotify Web API client sharing an [`HttpTransport`]. Never sends Discord headers
/// or Discord tokens, and never rejects a Discord session.
#[derive(Clone)]
pub struct SpotifyApi {
    http: Arc<dyn HttpTransport>,
}

impl SpotifyApi {
    pub fn new(http: Arc<dyn HttpTransport>) -> Self {
        Self { http }
    }

    async fn send(
        &self,
        method: Method,
        path: &str,
        token: &Secret,
        body: Body,
    ) -> Result<crate::transport::HttpResponse, SpotifyError> {
        let raw = token.expose().trim();
        if raw.is_empty() || !raw.bytes().all(|b| (33..=126).contains(&b)) {
            return Err(SpotifyError::Invalid("Invalid Spotify token."));
        }
        let mut headers = Headers::new();
        headers.add("Authorization", format!("Bearer {raw}"));
        headers.add("Accept", "application/json");
        let request = HttpRequest {
            method,
            url: format!("{SPOTIFY_API_BASE}{path}"),
            headers,
            body,
        };
        let sent = tokio::time::timeout(
            SPOTIFY_TIMEOUT,
            self.http.send(request, SPOTIFY_MAX_RESPONSE),
        )
        .await;
        let response = match sent {
            Err(_) | Ok(Err(TransportError::Timeout)) => return Err(SpotifyError::Timeout),
            Ok(Err(TransportError::TooLarge)) => return Err(SpotifyError::BadResponse),
            Ok(Err(_)) => return Err(SpotifyError::Network),
            Ok(Ok(response)) => response,
        };
        if response.body.len() > SPOTIFY_MAX_RESPONSE {
            return Err(SpotifyError::BadResponse);
        }
        if !response.is_success() {
            return Err(match response.status {
                401 => SpotifyError::Unauthorized,
                403 => SpotifyError::PremiumRequired,
                404 => SpotifyError::NoActiveDevice,
                429 => SpotifyError::RateLimited {
                    retry_after: rate_limit::retry_after_header(&response.headers)
                        .unwrap_or(DEFAULT_RETRY_AFTER),
                },
                status => SpotifyError::Http(status),
            });
        }
        Ok(response)
    }

    /// Reads the user's currently playing track, or `None` when idle or not a track.
    pub async fn now_playing(&self, token: &Secret) -> Result<Option<SpotifyTrack>, SpotifyError> {
        let response = self
            .send(
                Method::Get,
                "me/player/currently-playing",
                token,
                Body::Empty,
            )
            .await?;
        if response.status == 204 || response.body.is_empty() {
            return Ok(None);
        }
        let data = response.json().ok_or(SpotifyError::BadResponse)?;
        if data.str_("currently_playing_type") != "track" {
            return Ok(None);
        }
        let item = data.field("item");
        if !item.is_object() {
            return Ok(None);
        }
        let track_id = item.str_("id");
        let title = item.str_("name");
        if track_id.is_empty() || title.is_empty() {
            return Ok(None);
        }
        let artists = item
            .list("artists")
            .iter()
            .filter_map(|a| a.get("name")?.as_str())
            .filter(|name| !name.is_empty())
            .collect::<Vec<_>>()
            .join("; ");
        let album_obj = item.field("album");
        let album = album_obj.str_("name").to_owned();
        let album_id = album_obj.str_("id").to_owned();
        let art_id = album_obj
            .list("images")
            .iter()
            .find_map(|img| extract_art_id(img.str_("url")))
            .unwrap_or_default();
        let duration_ms = item.field("duration_ms").as_u64().unwrap_or(0);
        let progress_ms = data.field("progress_ms").as_u64().unwrap_or(0);
        let is_playing = data.flag("is_playing");
        Ok(Some(SpotifyTrack {
            track_id: track_id.to_owned(),
            title: title.to_owned(),
            artists,
            album,
            album_id,
            art_id,
            duration_ms,
            progress_ms,
            is_playing,
        }))
    }

    /// Starts playback of `track_id` at `position_ms` on the user's active Spotify device.
    pub async fn play(
        &self,
        token: &Secret,
        track_id: &str,
        position_ms: u64,
    ) -> Result<(), SpotifyError> {
        let track_id = valid_track_id(track_id)?;
        let body = json!({
            "uris": [format!("spotify:track:{track_id}")],
            "position_ms": position_ms,
        });
        self.send(Method::Put, "me/player/play", token, Body::json(&body))
            .await
            .map(drop)
    }
}
