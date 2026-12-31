//! Rich presence wire payloads, application metadata, assets, secrets, invites, and
//! the unauthenticated detectable games catalog.

use super::{BAD_ID, array, id};
use crate::error::{Error, Uncertain};
use crate::identity::{BROWSER_USER_AGENT, JSON_ACCEPT};
use crate::rate_limit;
use crate::rest::{API_BASE, Session};
use crate::secret::Secret;
use crate::transport::{Body, Headers, HttpRequest, Method, TransportError};
use aaacord_types::activity::{InviteKind, OwnActivity, flag, kind};
use aaacord_types::json::Json;
use aaacord_types::{Id, Text};
use serde_json::{Map, Value, json};
use std::time::Duration;

const DETECTABLE_MAX_RESPONSE: usize = 32 * 1024 * 1024;
const DETECTABLE_TIMEOUT: Duration = Duration::from_secs(30);

/// Application name and resolved image keys used to serialize an [`OwnActivity`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ResolvedActivity {
    pub name: String,
    pub large_image: Option<String>,
    pub small_image: Option<String>,
    pub party_id: Option<String>,
}

/// Partial application info from `GET /applications/{id}/rpc`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RpcApplication {
    pub id: Id,
    pub name: Text,
    pub icon: Text,
}

/// Parameters for sending a rich presence invite or join request message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActivityInviteDraft {
    pub kind: InviteKind,
    pub app_id: Option<Id>,
    pub party_id: String,
    pub nonce: String,
}

fn session_id(value: &str) -> Result<&str, Error> {
    if (1..=64).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
    {
        Ok(value)
    } else {
        Err(Error::Invalid(BAD_ID))
    }
}

fn is_http_url(value: &str) -> bool {
    url::Url::parse(value).is_ok_and(|u| matches!(u.scheme(), "http" | "https"))
}

fn non_empty_str(value: Option<&str>) -> Option<&str> {
    value.filter(|s| !s.is_empty())
}

/// Builds a gateway op 3 / Identify wire activity object from an [`OwnActivity`] and
/// resolved display name / image keys.
pub fn activity_payload(own: &OwnActivity, resolved: &ResolvedActivity) -> Value {
    let mut obj = Map::new();

    if own.is_spotify() {
        let name = if resolved.name.is_empty() {
            "Spotify"
        } else {
            &resolved.name
        };
        obj.insert("name".into(), name.into());
        obj.insert("type".into(), kind::LISTENING.into());
        if !own.details.is_empty() {
            obj.insert("details".into(), own.details.as_ref().into());
        }
        if !own.state.is_empty() {
            obj.insert("state".into(), own.state.as_ref().into());
        }
        if own.start.is_some() || own.end.is_some() {
            let mut stamps = Map::new();
            if let Some(start) = own.start {
                stamps.insert("start".into(), start.into());
            }
            if let Some(end) = own.end {
                stamps.insert("end".into(), end.into());
            }
            obj.insert("timestamps".into(), Value::Object(stamps));
        }
        let mut assets = Map::new();
        let large_image = non_empty_str(resolved.large_image.as_deref()).or_else(|| {
            own.large_image
                .starts_with("spotify:")
                .then_some(&*own.large_image)
        });
        if let Some(img) = large_image {
            assets.insert("large_image".into(), img.into());
        }
        if !own.large_text.is_empty() {
            assets.insert("large_text".into(), own.large_text.as_ref().into());
        }
        if !assets.is_empty() {
            obj.insert("assets".into(), Value::Object(assets));
        }
        let party_id = non_empty_str(resolved.party_id.as_deref())
            .or_else(|| non_empty_str(Some(&*own.party_id)));
        if let Some(pid) = party_id {
            obj.insert("party".into(), json!({"id": pid}));
        }
        if !own.sync_id.is_empty() {
            obj.insert("sync_id".into(), own.sync_id.as_ref().into());
        }
        if let Some(display) = own.status_display {
            obj.insert("status_display_type".into(), display.into());
        }
        obj.insert("flags".into(), (flag::SYNC | flag::PLAY).into());
        let mut meta = Map::new();
        if !own.album_id.is_empty() {
            meta.insert("album_id".into(), own.album_id.as_ref().into());
        }
        meta.insert("type".into(), "track".into());
        obj.insert("metadata".into(), Value::Object(meta));
        return Value::Object(obj);
    }

    let name = if !resolved.name.is_empty() {
        resolved.name.as_str()
    } else {
        &own.name
    };
    obj.insert("name".into(), name.into());
    obj.insert("type".into(), own.kind.into());
    if let Some(app_id) = own.app_id.as_deref().filter(|s| !s.is_empty()) {
        obj.insert("application_id".into(), app_id.into());
    }
    if !own.details.is_empty() {
        obj.insert("details".into(), own.details.as_ref().into());
    }
    if !own.details_url.is_empty() {
        obj.insert("details_url".into(), own.details_url.as_ref().into());
    }
    if !own.state.is_empty() {
        obj.insert("state".into(), own.state.as_ref().into());
    }
    if !own.state_url.is_empty() {
        obj.insert("state_url".into(), own.state_url.as_ref().into());
    }
    if own.start.is_some() || own.end.is_some() {
        let mut stamps = Map::new();
        if let Some(start) = own.start {
            stamps.insert("start".into(), start.into());
        }
        if let Some(end) = own.end {
            stamps.insert("end".into(), end.into());
        }
        obj.insert("timestamps".into(), Value::Object(stamps));
    }
    let mut assets = Map::new();
    if let Some(img) = non_empty_str(resolved.large_image.as_deref()) {
        assets.insert("large_image".into(), img.into());
    }
    if !own.large_text.is_empty() {
        assets.insert("large_text".into(), own.large_text.as_ref().into());
    }
    if let Some(img) = non_empty_str(resolved.small_image.as_deref()) {
        assets.insert("small_image".into(), img.into());
    }
    if !own.small_text.is_empty() {
        assets.insert("small_text".into(), own.small_text.as_ref().into());
    }
    if !assets.is_empty() {
        obj.insert("assets".into(), Value::Object(assets));
    }
    let mut party = Map::new();
    let party_id =
        non_empty_str(resolved.party_id.as_deref()).or_else(|| non_empty_str(Some(&*own.party_id)));
    if let Some(pid) = party_id {
        party.insert("id".into(), pid.into());
    }
    if let Some((cur, max)) = own.party_size
        && cur > 0
        && max > 0
    {
        party.insert("size".into(), json!([cur, max]));
    }
    if !party.is_empty() {
        obj.insert("party".into(), Value::Object(party));
    }
    if !own.join_secret.is_empty() {
        obj.insert("secrets".into(), json!({"join": own.join_secret.as_ref()}));
    }
    let buttons: Vec<(&str, &str)> = own
        .buttons
        .iter()
        .filter(|b| !b.label.is_empty() && !b.url.is_empty())
        .take(2)
        .map(|b| (&*b.label, &*b.url))
        .collect();
    if !buttons.is_empty() {
        let labels: Vec<&str> = buttons.iter().map(|(l, _)| *l).collect();
        let urls: Vec<&str> = buttons.iter().map(|(_, u)| *u).collect();
        obj.insert("buttons".into(), json!(labels));
        obj.insert("metadata".into(), json!({"button_urls": urls}));
    }
    if let Some(display) = own.status_display {
        obj.insert("status_display_type".into(), display.into());
    }
    let mut flags = 0u64;
    if own.instance {
        flags |= flag::INSTANCE;
    }
    if own.joinable() {
        flags |= flag::JOIN;
    }
    if flags != 0 {
        obj.insert("flags".into(), flags.into());
    }
    Value::Object(obj)
}

impl Session {
    /// Fetches RPC metadata (`id`, `name`, `icon`) for an application.
    pub async fn rpc_application(&self, app: &str) -> Result<RpcApplication, Error> {
        let app = id(app)?;
        let path = format!("applications/{app}/rpc");
        let data = self.get(&path).await?;
        let resolved_id = data.id("id").unwrap_or_else(|| app.into());
        Ok(RpcApplication {
            id: resolved_id,
            name: data.text("name"),
            icon: data.text("icon"),
        })
    }

    /// Lists `(name, id)` pairs for an application's rich presence image assets.
    pub async fn application_assets(&self, app: &str) -> Result<Vec<(String, String)>, Error> {
        let path = format!("oauth2/applications/{}/assets", id(app)?);
        let items = array(self.get(&path).await?)?;
        Ok(items
            .into_iter()
            .filter_map(|item| {
                let name = item.str_("name");
                let asset_id = item.str_("id");
                (!name.is_empty() && !asset_id.is_empty())
                    .then(|| (name.to_owned(), asset_id.to_owned()))
            })
            .collect())
    }

    /// Proxies up to 2 external image URLs for an application. Returns `(url, path)` pairs
    /// whose `path` begins with `external/`.
    pub async fn proxy_assets(
        &self,
        app: &str,
        urls: &[&str],
    ) -> Result<Vec<(String, String)>, Error> {
        let app = id(app)?;
        if urls.is_empty() {
            return Ok(Vec::new());
        }
        if urls.len() > 2 {
            return Err(Error::Invalid("Too many asset URLs."));
        }
        for url in urls {
            if url.len() > 256 || !is_http_url(url) {
                return Err(Error::Invalid("Invalid asset URL."));
            }
        }
        let path = format!("applications/{app}/external-assets");
        let items = array(self.post(&path, &json!({"urls": urls})).await?)?;
        Ok(items
            .into_iter()
            .filter_map(|item| {
                let url = item.str_("url");
                let ext = item.str_("external_asset_path");
                let safe = ext.starts_with("external/")
                    && !ext.chars().any(|c| c.is_control() || c.is_whitespace());
                (!url.is_empty() && safe).then(|| (url.to_owned(), ext.to_owned()))
            })
            .collect())
    }

    /// Fetches button URLs from an activity's metadata (only `http`/`https`, at most 2).
    pub async fn activity_metadata_buttons(
        &self,
        user: &str,
        session: &str,
        app: &str,
    ) -> Result<Vec<String>, Error> {
        let path = format!(
            "users/{}/sessions/{}/activities/{}/metadata",
            id(user)?,
            session_id(session)?,
            id(app)?
        );
        let data = self.get(&path).await?;
        if data.is_null() {
            return Ok(Vec::new());
        }
        Ok(data
            .list("button_urls")
            .iter()
            .filter_map(Value::as_str)
            .filter(|u| is_http_url(u))
            .take(2)
            .map(str::to_owned)
            .collect())
    }

    /// Fetches the join secret for another user's activity. Never logged.
    pub async fn activity_secret(
        &self,
        user: &str,
        session: &str,
        app: &str,
        invite: Option<(&str, &str)>,
    ) -> Result<Secret, Error> {
        let mut path = format!(
            "users/{}/sessions/{}/activities/{}/1",
            id(user)?,
            session_id(session)?,
            id(app)?
        );
        if let Some((channel, message)) = invite {
            path.push_str(&format!(
                "?channel_id={}&message_id={}",
                id(channel)?,
                id(message)?
            ));
        }
        let data = self.get(&path).await?;
        let secret = data.str_("secret");
        if secret.is_empty() {
            return Err(Error::Uncertain(Uncertain::BadResponse));
        }
        Ok(Secret::new(secret))
    }

    /// Sends a rich presence invite or join request message. Refuses locally if there is no
    /// live gateway session id.
    pub async fn send_activity(
        &self,
        channel: &str,
        draft: &ActivityInviteDraft,
    ) -> Result<Value, Error> {
        let channel = id(channel)?;
        if draft.nonce.is_empty() || draft.nonce.len() > 25 {
            return Err(Error::Invalid("Invalid message nonce."));
        }
        if draft.party_id.is_empty() || draft.party_id.len() > 128 {
            return Err(Error::Invalid("Invalid activity party."));
        }
        let app_id = draft.app_id.as_deref().map(id).transpose()?;
        let own_session = self.gateway_session_id();
        if !self.live() || own_session.is_empty() {
            return Err(Error::NotConnected);
        }
        let action_type = match draft.kind {
            InviteKind::Join => 1,
            InviteKind::Listen => 3,
            InviteKind::Request => 5,
        };
        let mut body = json!({
            "content": "",
            "nonce": draft.nonce,
            "tts": false,
            "flags": 0,
            "activity": {
                "type": action_type,
                "session_id": &*own_session,
                "party_id": draft.party_id,
            },
        });
        if let Some(app_id) = app_id {
            body["application_id"] = app_id.into();
        }
        let path = format!("channels/{channel}/messages");
        self.post(&path, &body).await
    }

    /// Fetches the raw JSON bytes of `GET games/detectable` without authentication.
    pub async fn detectable_games(&self) -> Result<Vec<u8>, Error> {
        if self.ended() {
            return Err(Error::Ended);
        }
        let mut headers = Headers::new();
        headers.add("User-Agent", BROWSER_USER_AGENT);
        headers.add("Accept", JSON_ACCEPT);
        headers.add("Accept-Language", self.identity.accept_language());
        let request = HttpRequest {
            method: Method::Get,
            url: format!("{API_BASE}games/detectable"),
            headers,
            body: Body::Empty,
        };
        let sent = tokio::select! {
            biased;
            () = self.stop.cancelled() => return Err(Error::Uncertain(Uncertain::Closed)),
            sent = tokio::time::timeout(
                DETECTABLE_TIMEOUT,
                self.transports.http.send(request, DETECTABLE_MAX_RESPONSE),
            ) => sent,
        };
        let response = match sent {
            Err(_) | Ok(Err(TransportError::Timeout)) => {
                return Err(Error::Uncertain(Uncertain::Timeout));
            }
            Ok(Err(TransportError::TooLarge)) => {
                return Err(Error::Uncertain(Uncertain::BadResponse));
            }
            Ok(Err(_)) => return Err(Error::Uncertain(Uncertain::Network)),
            Ok(Ok(response)) => response,
        };
        if response.body.len() > DETECTABLE_MAX_RESPONSE {
            return Err(Error::Uncertain(Uncertain::BadResponse));
        }
        if !response.is_success() {
            return Err(match response.status {
                429 => {
                    let (retry_after, _) = rate_limit::parse_429(&response);
                    Error::RateLimited {
                        retry_after,
                        local: false,
                    }
                }
                408 => Error::Uncertain(Uncertain::Status(408)),
                400..=499 => Error::Rejected {
                    status: response.status,
                    code: None,
                },
                status => Error::Uncertain(Uncertain::Status(status)),
            });
        }
        Ok(response.body)
    }
}
