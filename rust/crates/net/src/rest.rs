//! The signed-in session: one token, one set of cooldowns, one way to make a request.
//! Handles pacing, cooldowns, and authenticated REST calls.

use crate::error::{Error, Rejection, Uncertain};
use crate::gateway::GatewayState;
use crate::identity::Identity;
use crate::rate_limit::{self, RateLimits};
use crate::secret::Secret;
use crate::transport::{Body, HttpRequest, HttpResponse, Method, TransportError, Transports};
use aaacord_types::Id;
use aaacord_types::json::Json;
use serde_json::Value;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError, RwLock};
use std::time::Duration;
use tokio_util::sync::CancellationToken;

pub const API_BASE: &str = "https://discord.com/api/v9/";
const MAX_RESPONSE: usize = 16 * 1024 * 1024;
const TIMEOUT: Duration = Duration::from_secs(20);
/// Uploads are exempt from the 20 s deadline but still bounded.
const UPLOAD_TIMEOUT: Duration = Duration::from_secs(120);

pub(crate) fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// One signed-in account. All methods take `&self`; share it in an `Arc`.
///
/// Dropping a request future cancels it locally but does not say whether Discord received it;
/// treat that the same as [`Error::Uncertain`].
pub struct Session {
    token: Secret,
    pub(crate) transports: Transports,
    pub(crate) identity: Arc<Identity>,
    pub(crate) stop: CancellationToken,
    rate: Mutex<RateLimits>,
    rejection: Mutex<Option<Rejection>>,
    self_id: RwLock<Option<Id>>,
    pub(crate) gateway: GatewayState,
}

impl std::fmt::Debug for Session {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Session")
            .field("ended", &self.ended())
            .field("rejection", &self.rejection())
            .finish_non_exhaustive()
    }
}

impl Session {
    /// Validates the token. Sends nothing: call [`Session::prime`] for the two
    /// unauthenticated identity probes the C# client starts here.
    pub fn new(
        token: Secret,
        transports: Transports,
        identity: Arc<Identity>,
    ) -> Result<Self, Error> {
        let token = Secret::new(token.expose().trim());
        if token.is_empty() || !token.expose().bytes().all(|b| (33..=126).contains(&b)) {
            return Err(Error::Invalid("Enter a valid sign-in."));
        }
        Ok(Self {
            token,
            transports,
            identity,
            stop: CancellationToken::new(),
            rate: Mutex::default(),
            rejection: Mutex::new(None),
            self_id: RwLock::new(None),
            gateway: GatewayState::default(),
        })
    }

    /// Refreshes the web build number and fingerprint. Best effort, carries no credential.
    pub async fn prime(&self) {
        let http = self.transports.http.clone();
        let build = self.identity.refresh_build_number(http.clone());
        let fingerprint = self.identity.ensure_fingerprint(&*http);
        tokio::select! {
            () = self.stop.cancelled() => {}
            () = async { tokio::join!(build, fingerprint); } => {}
        }
    }

    /// The token, for the voice crate and the account store.
    pub fn token(&self) -> &Secret {
        &self.token
    }

    pub fn identity(&self) -> &Arc<Identity> {
        &self.identity
    }

    pub fn transports(&self) -> &Transports {
        &self.transports
    }

    /// Ends the session: cancels requests in flight and stops the gateway.
    pub fn close(&self) {
        self.stop.cancel();
    }

    pub fn ended(&self) -> bool {
        self.stop.is_cancelled()
    }

    /// Why Discord ended the session, if it did.
    pub fn rejection(&self) -> Option<Rejection> {
        *lock(&self.rejection)
    }

    pub(crate) fn reject(&self, reason: Rejection) {
        lock(&self.rejection).get_or_insert(reason);
        self.close();
    }

    pub fn self_id(&self) -> Option<Id> {
        self.self_id
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }

    /// The expected account. A gateway READY for anyone else is refused. [`Session::me`]
    /// sets this.
    pub fn set_self_id(&self, id: Id) {
        *self.self_id.write().unwrap_or_else(PoisonError::into_inner) = Some(id);
    }

    /// Sends one request. `path` is relative to the v9 API base. Never retried.
    pub(crate) async fn request(
        &self,
        method: Method,
        path: &str,
        body: Body,
    ) -> Result<Value, Error> {
        if self.ended() {
            return Err(Error::Ended);
        }
        let route_part = path.split('?').next().unwrap_or("");
        if path.is_empty()
            || path.starts_with('/')
            || path.contains("://")
            || path.contains('\\')
            || path.contains('#')
            || route_part.split('/').any(|s| {
                matches!(
                    s.to_ascii_lowercase().as_str(),
                    "." | ".." | "%2e" | "%2e%2e" | ".%2e" | "%2e."
                )
            })
        {
            return Err(Error::Invalid("Unexpected Discord endpoint."));
        }
        let route = rate_limit::route_key(method.as_str(), path);
        if let Some(retry_after) = lock(&self.rate).remaining(&route) {
            return Err(Error::RateLimited {
                retry_after,
                local: true,
            });
        }
        let mut headers = self.identity.rest_headers(method != Method::Get);
        headers.add("Authorization", self.token.expose());
        let deadline = if matches!(body, Body::Multipart(_)) {
            UPLOAD_TIMEOUT
        } else {
            TIMEOUT
        };
        let request = HttpRequest {
            method,
            url: format!("{API_BASE}{path}"),
            headers,
            body,
        };
        let sent = tokio::select! {
            biased;
            () = self.stop.cancelled() => return Err(Error::Uncertain(Uncertain::Closed)),
            sent = tokio::time::timeout(deadline, self.transports.http.send(request, MAX_RESPONSE)) => sent,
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
        if response.body.len() > MAX_RESPONSE {
            return Err(Error::Uncertain(Uncertain::BadResponse));
        }
        if !response.is_success() {
            return Err(self.failure(&route, &response));
        }
        if response.headers.get("X-RateLimit-Remaining") == Some("0")
            && let Some(wait) = rate_limit::reset_after(&response.headers)
        {
            lock(&self.rate).block(&route, wait, response.headers.get("X-RateLimit-Bucket"));
        }
        if response.status == 204 || response.body.is_empty() {
            return Ok(Value::Null);
        }
        response
            .json()
            .ok_or(Error::Uncertain(Uncertain::BadResponse))
    }

    fn failure(&self, route: &str, response: &HttpResponse) -> Error {
        let status = response.status;
        let mut code = None;
        if status == 401 {
            self.reject(Rejection::SessionExpired);
            return Error::SessionRejected(Rejection::SessionExpired);
        }
        if matches!(status, 400 | 403)
            && let Some(error) = response.json()
        {
            code = error.int("code");
            let rejection = if code == Some(20013) || error.get("suspended_user_token").is_some() {
                Some(Rejection::Restricted)
            } else if [
                "captcha_key",
                "captcha_sitekey",
                "captcha_rqdata",
                "captcha_session_id",
            ]
            .iter()
            .any(|k| error.get(*k).is_some())
                || matches!(code, Some(40002 | 50178))
            {
                Some(Rejection::Verification)
            } else {
                None
            };
            if let Some(rejection) = rejection {
                self.reject(rejection);
                return Error::SessionRejected(rejection);
            }
        }
        match status {
            429 => {
                let (wait, global) = rate_limit::parse_429(response);
                let mut rate = lock(&self.rate);
                if global {
                    rate.block_global(wait);
                } else {
                    rate.block(route, wait, response.headers.get("X-RateLimit-Bucket"));
                }
                Error::RateLimited {
                    retry_after: wait,
                    local: false,
                }
            }
            408 => Error::Uncertain(Uncertain::Status(status)),
            400..=499 => Error::Rejected { status, code },
            _ => Error::Uncertain(Uncertain::Status(status)),
        }
    }

    #[cfg(test)]
    pub(crate) fn rate_limits(&self) -> MutexGuard<'_, RateLimits> {
        lock(&self.rate)
    }
}

/// Stops the gateway task and anything still waiting on this session.
impl Drop for Session {
    fn drop(&mut self) {
        self.stop.cancel();
    }
}

#[cfg(test)]
mod tests;
