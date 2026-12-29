//! Email or phone sign-in with TOTP, SMS and backup codes.
//! A verification challenge stops the attempt; nothing solves or bypasses it.
//!
//! Passwords and tickets are wiped where this crate owns them. Copies made by the HTTP and
//! TLS stack while a request is in flight are outside its control.

use crate::cooldown::{CHALLENGE_COOLDOWN, Cooldowns, DEFAULT_RATE_LIMIT_COOLDOWN, retry_after};
use crate::identity::{EXPERIMENTS_URL, Identity};
use crate::secret::Secret;
use crate::transport::{Body, HttpRequest, HttpResponse, HttpTransport, Method, TransportError};
use aaacord_types::json::Json;
use serde_json::{Map, Value};
use std::sync::Arc;
use std::time::Duration;
use zeroize::Zeroizing;

const BASE: &str = "https://discord.com/api/v9";
const TIMEOUT: Duration = Duration::from_secs(20);
const MAX_RESPONSE: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct AuthMethods {
    pub totp: bool,
    pub sms: bool,
    pub backup: bool,
    pub webauthn: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MfaMethod {
    Totp,
    Sms,
    Backup,
}

impl MfaMethod {
    fn path(self) -> &'static str {
        match self {
            Self::Totp => "/auth/mfa/totp",
            Self::Sms => "/auth/mfa/sms",
            Self::Backup => "/auth/mfa/backup",
        }
    }
}

#[derive(Debug)]
pub enum AuthResult {
    SignedIn(Secret),
    Mfa {
        ticket: Secret,
        login_instance_id: String,
        methods: AuthMethods,
    },
}

#[derive(Clone, Debug, Default, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct AuthError {
    pub message: String,
    pub captcha: bool,
    pub suspended: bool,
    pub rate_limited: bool,
}

fn fail(message: impl Into<String>) -> AuthError {
    AuthError {
        message: message.into(),
        ..AuthError::default()
    }
}

fn challenge() -> AuthError {
    AuthError {
        captcha: true,
        ..fail(
            "Discord requires a browser verification challenge for password sign-in. Use QR code sign-in instead.",
        )
    }
}

fn rate_limited() -> AuthError {
    AuthError {
        rate_limited: true,
        ..fail("Discord rate limited sign-in. Wait a moment and try again.")
    }
}

fn is_challenge(json: &Value) -> bool {
    [
        "captcha_key",
        "captcha_sitekey",
        "captcha_rqdata",
        "captcha_session_id",
    ]
    .iter()
    .any(|k| json.get(*k).is_some())
        || json.int("code") == Some(40002)
}

fn failure(status: u16, json: &Value) -> AuthError {
    if json.is_object() {
        if json.get("suspended_user_token").is_some() {
            return AuthError {
                suspended: true,
                ..fail("Discord suspended this account. Review it in Discord.")
            };
        }
        if is_challenge(json) {
            return challenge();
        }
        match json
            .int("code")
            .map(|c| c.to_string())
            .as_deref()
            .unwrap_or_else(|| json.str_("code"))
        {
            "20013" => return fail("This account is disabled. Use Discord to restore it."),
            "20011" => {
                return fail("This account is marked for deletion. Use Discord to restore it.");
            }
            "70007" => {
                return fail(
                    "Discord requires phone verification. Complete it in the Discord app, then try again or use QR code.",
                );
            }
            _ => {}
        }
        if status == 429 {
            return rate_limited();
        }
        if json.field("errors").is_object() {
            return fail("Check your email or phone number and password.");
        }
    }
    match status {
        429 => rate_limited(),
        400 | 401 => fail("Check your email or phone number and password."),
        403 => fail("Discord did not allow this sign-in. Complete verification in Discord."),
        _ => fail("Discord sign-in failed. Try again or use QR code."),
    }
}

/// One sign-in form. Dropping a method's future cancels it.
pub struct EmailAuth {
    http: Arc<dyn HttpTransport>,
    identity: Arc<Identity>,
    cooldowns: Arc<Cooldowns>,
    refresh_build_number: bool,
}

impl EmailAuth {
    /// Sends nothing.
    pub fn new(
        http: Arc<dyn HttpTransport>,
        identity: Arc<Identity>,
        cooldowns: Arc<Cooldowns>,
    ) -> Self {
        Self {
            http,
            identity,
            cooldowns,
            refresh_build_number: true,
        }
    }

    /// Whether each attempt first waits up to 1.5 s for a build-number refresh (default on).
    pub fn set_refresh_build_number(&mut self, on: bool) {
        self.refresh_build_number = on;
    }

    pub async fn login(&self, login: &str, password: &Secret) -> Result<AuthResult, AuthError> {
        let login = login.trim();
        if !(1..=256).contains(&login.encode_utf16().count()) {
            return Err(fail("Enter your Discord email or phone number."));
        }
        if !(8..=72).contains(&password.expose().encode_utf16().count()) {
            return Err(fail("Enter your Discord password."));
        }
        let mut payload = Map::new();
        payload.insert("login".into(), login.into());
        payload.insert("password".into(), password.expose().into());
        payload.insert("undelete".into(), false.into());
        self.submit(
            "/auth/login",
            payload,
            &format!("login:{}", login.to_lowercase()),
        )
        .await
    }

    pub async fn verify_mfa(
        &self,
        method: MfaMethod,
        ticket: &Secret,
        login_instance_id: &str,
        code: &str,
    ) -> Result<AuthResult, AuthError> {
        if ticket.is_empty() {
            return Err(fail("Sign in again to continue verification."));
        }
        let code = code.trim();
        if !(1..=128).contains(&code.len()) {
            return Err(fail("Enter your verification code."));
        }
        let mut payload = Map::new();
        payload.insert("ticket".into(), ticket.expose().into());
        payload.insert("code".into(), code.into());
        if !login_instance_id.is_empty() {
            payload.insert("login_instance_id".into(), login_instance_id.into());
        }
        let key = Zeroizing::new(format!("mfa:{}", ticket.expose()));
        self.submit(method.path(), payload, &key).await
    }

    /// Asks Discord to text a code. Returns the masked phone number.
    pub async fn send_sms(&self, ticket: &Secret) -> Result<String, AuthError> {
        if ticket.is_empty() {
            return Err(fail("Sign in again to continue verification."));
        }
        let mut payload = Map::new();
        payload.insert("ticket".into(), ticket.expose().into());
        let key = Zeroizing::new(format!("mfa:{}", ticket.expose()));
        let json = self.exchange("/auth/mfa/sms/send", payload, &key).await?;
        Ok(json.str_("phone").to_owned())
    }

    /// Cooldown check, identity probes, one POST, failure bookkeeping.
    async fn exchange(
        &self,
        path: &str,
        payload: Map<String, Value>,
        key: &str,
    ) -> Result<Value, AuthError> {
        if let Some(wait) = self.cooldowns.get(key) {
            return Err(AuthError {
                message: wait.describe(),
                captcha: wait.captcha,
                rate_limited: wait.rate_limited,
                suspended: false,
            });
        }
        if self.refresh_build_number {
            self.identity
                .ensure_build_number(self.http.clone(), Duration::from_millis(1500))
                .await;
        }
        let fingerprint = self.fingerprint().await;
        let mut payload = Value::Object(payload);
        let body = Body::json(&payload);
        wipe(&mut payload);
        let request = HttpRequest {
            method: Method::Post,
            url: format!("{BASE}{path}"),
            headers: self.identity.auth_headers(Some(&fingerprint)),
            body,
        };
        let response = self.send(request).await?;
        let json = response.json().unwrap_or_default();
        let error = if !response.is_success() {
            Some(failure(response.status, &json))
        } else {
            is_challenge(&json).then(challenge)
        };
        match error {
            None => {
                self.cooldowns.clear(key);
                Ok(json)
            }
            Some(error) => {
                self.remember(key, &error, &response);
                Err(error)
            }
        }
    }

    async fn submit(
        &self,
        path: &str,
        payload: Map<String, Value>,
        key: &str,
    ) -> Result<AuthResult, AuthError> {
        let mut json = self.exchange(path, payload, key).await?;
        if !json.is_object() {
            return Err(fail("Discord returned an unexpected sign-in response."));
        }
        if let Some(token) = take_secret(&mut json, "token") {
            return Ok(AuthResult::SignedIn(token));
        }
        if json.flag("mfa") || !json.str_("ticket").is_empty() {
            let methods = AuthMethods {
                totp: json.flag("totp"),
                sms: json.flag("sms"),
                backup: json.flag("backup"),
                webauthn: !json.str_("webauthn").is_empty(),
            };
            let login_instance_id = json.str_("login_instance_id").to_owned();
            let ticket = take_secret(&mut json, "ticket").unwrap_or_default();
            return Ok(AuthResult::Mfa {
                ticket,
                login_instance_id,
                methods,
            });
        }
        Err(fail(
            "Discord did not return a session. Check your credentials or complete verification in Discord.",
        ))
    }

    fn remember(&self, key: &str, error: &AuthError, response: &HttpResponse) {
        if !error.rate_limited && !error.captcha {
            self.cooldowns.reset_strikes(key);
            return;
        }
        let wait = if error.captcha {
            CHALLENGE_COOLDOWN
        } else {
            retry_after(response).unwrap_or(DEFAULT_RATE_LIMIT_COOLDOWN)
        };
        self.cooldowns
            .record(key, &error.message, error.captcha, error.rate_limited, wait);
    }

    async fn send(&self, request: HttpRequest) -> Result<HttpResponse, AuthError> {
        match tokio::time::timeout(TIMEOUT, self.http.send(request, MAX_RESPONSE)).await {
            Err(_) | Ok(Err(TransportError::Timeout)) => Err(fail("Connection timed out.")),
            Ok(Err(_)) => Err(fail("Couldn’t connect to Discord.")),
            Ok(Ok(response)) => Ok(response),
        }
    }

    /// The stored fingerprint, else one probe. Failure leaves it empty and retries next time.
    async fn fingerprint(&self) -> String {
        let cached = self.identity.fingerprint();
        if !cached.is_empty() {
            return cached;
        }
        let request = HttpRequest {
            method: Method::Get,
            url: EXPERIMENTS_URL.into(),
            headers: self.identity.auth_headers(Some("")),
            body: Body::Empty,
        };
        let value = match self.send(request).await {
            Ok(response) if response.is_success() => response
                .json()
                .map(|j| j.str_("fingerprint").to_owned())
                .unwrap_or_default(),
            _ => String::new(),
        };
        self.identity.set_fingerprint(&value);
        value
    }
}

/// Moves a string out of a response into a [`Secret`].
fn take_secret(json: &mut Value, key: &str) -> Option<Secret> {
    match json.get_mut(key)?.take() {
        Value::String(value) if !value.is_empty() => Some(Secret::new(value)),
        _ => None,
    }
}

fn wipe(value: &mut Value) {
    use zeroize::Zeroize as _;
    if let Value::Object(map) = value {
        for entry in map.values_mut() {
            if let Value::String(text) = entry {
                text.zeroize();
            }
        }
    }
}

#[cfg(test)]
mod tests;
