//! QR sign-in (remote auth v2): the phone scans a locally generated code, approves, and
//! Discord returns a ticket whose token is encrypted to a one-use RSA key.
//! A challenge stops the flow.

use crate::cooldown::{CHALLENGE_COOLDOWN, Cooldowns, DEFAULT_RATE_LIMIT_COOLDOWN, retry_after};
use crate::identity::Identity;
use crate::secret::Secret;
use crate::transport::{Body, Frame, HttpRequest, HttpResponse, Method, SocketSender, Transports};
use aaacord_types::Id;
use aaacord_types::json::Json;
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use rsa::pkcs8::EncodePublicKey as _;
use rsa::{Oaep, RsaPrivateKey};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::sync::Arc;
use std::time::Duration;
use tokio::time::{Instant, sleep_until, timeout};
use tokio_util::sync::CancellationToken;
use zeroize::Zeroizing;

pub const GATEWAY_URL: &str = "wss://remote-auth-gateway.discord.gg/?v=2";
pub const TICKET_URL: &str = "https://discord.com/api/v9/users/@me/remote-auth/login";
pub const COOLDOWN_KEY: &str = "remote-auth";
pub const MAX_RENEWALS: u32 = 4;
const RENEWAL_DELAY: Duration = Duration::from_millis(500);
const MAX_FRAME: usize = 64 * 1024;
const MAX_RESPONSE: usize = 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RemoteAuthStage {
    Connecting,
    WaitingForScan,
    Scanned,
    Approved,
    Expired,
    Canceled,
    Failed,
}

/// Progress for the sign-in window.
#[derive(Clone, PartialEq, Eq)]
pub enum RemoteAuthUpdate {
    Connecting,
    /// Show a QR code of `url`; see [`crate::qr::encode`].
    WaitingForScan {
        fingerprint: String,
        url: String,
    },
    Scanned {
        user_id: Id,
        username: String,
        avatar: String,
    },
    Approved,
    /// The code expired and a new one is coming.
    Expired,
}

/// The URL and fingerprint let whoever holds them offer a sign-in, so they are not printed.
impl std::fmt::Debug for RemoteAuthUpdate {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Connecting => "Connecting",
            Self::WaitingForScan { .. } => "WaitingForScan",
            Self::Scanned { .. } => "Scanned",
            Self::Approved => "Approved",
            Self::Expired => "Expired",
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{message}")]
pub struct RemoteAuthError {
    pub stage: RemoteAuthStage,
    pub message: String,
    pub rate_limited: bool,
    pub challenge: bool,
    pub retry_after: Option<Duration>,
}

fn error(stage: RemoteAuthStage, message: &str) -> RemoteAuthError {
    RemoteAuthError {
        stage,
        message: message.to_owned(),
        rate_limited: false,
        challenge: false,
        retry_after: None,
    }
}

fn failed(message: &str) -> RemoteAuthError {
    error(RemoteAuthStage::Failed, message)
}

fn canceled() -> RemoteAuthError {
    error(RemoteAuthStage::Canceled, "Sign-in canceled.")
}

const UNEXPECTED: &str = "Unexpected response from Discord.";
const STOPPED: &str = "Connection stopped.";
const NOT_APPROVED: &str = "Discord did not approve the sign-in.";

fn challenged() -> RemoteAuthError {
    RemoteAuthError {
        challenge: true,
        ..failed(
            "Discord requires a verification challenge for this sign-in. Try again from the Discord mobile app.",
        )
    }
}

fn is_challenge(body: &Value) -> bool {
    [
        "captcha_key",
        "captcha_sitekey",
        "captcha_rqdata",
        "captcha_session_id",
    ]
    .iter()
    .any(|k| body.get(*k).is_some())
        || body.int("code") == Some(40002)
}

fn closed(code: u16) -> RemoteAuthError {
    match code {
        4003 => error(RemoteAuthStage::Expired, "QR code expired."),
        4000..=4002 => failed("QR sign-in could not start."),
        1000 => error(RemoteAuthStage::Canceled, "Sign-in ended."),
        _ => failed(STOPPED),
    }
}

fn packet(frame: Frame) -> Result<Value, RemoteAuthError> {
    match frame {
        Frame::Close(code) => Err(closed(code)),
        Frame::Text(text) if text.len() <= MAX_FRAME => {
            serde_json::from_str(&text).map_err(|_| failed(UNEXPECTED))
        }
        Frame::Text(_) | Frame::Binary(_) => Err(failed(UNEXPECTED)),
    }
}

async fn write(sender: &mut Box<dyn SocketSender>, value: Value) -> Result<(), RemoteAuthError> {
    timeout(
        Duration::from_secs(10),
        sender.send(Frame::Text(value.to_string())),
    )
    .await
    .map_err(|_| failed(STOPPED))?
    .map_err(|_| failed(STOPPED))
}

/// The one-use key of a single QR code.
struct Keys {
    private: RsaPrivateKey,
    public_der: Vec<u8>,
}

impl Keys {
    async fn generate() -> Result<Self, RemoteAuthError> {
        const UNAVAILABLE: &str = "QR sign-in could not start.";
        let keys = tokio::task::spawn_blocking(|| {
            let private = RsaPrivateKey::new(&mut rand::rngs::OsRng, 2048).ok()?;
            let public_der = private
                .to_public_key()
                .to_public_key_der()
                .ok()?
                .as_bytes()
                .to_vec();
            Some(Self {
                private,
                public_der,
            })
        });
        keys.await.ok().flatten().ok_or_else(|| failed(UNAVAILABLE))
    }

    fn decrypt(&self, value: &str) -> Result<Zeroizing<Vec<u8>>, RemoteAuthError> {
        const UNVERIFIED: &str = "Could not verify Discord's response.";
        let data = STANDARD.decode(value).map_err(|_| failed(UNVERIFIED))?;
        self.private
            .decrypt(Oaep::new::<Sha256>(), &data)
            .map(Zeroizing::new)
            .map_err(|_| failed(UNVERIFIED))
    }

    fn text(&self, value: &str) -> Result<Zeroizing<String>, RemoteAuthError> {
        let bytes = self.decrypt(value)?;
        std::str::from_utf8(&bytes)
            .map(|s| Zeroizing::new(s.to_owned()))
            .map_err(|_| failed(UNEXPECTED))
    }
}

/// The QR sign-in flow, including renewal of expired codes.
pub struct RemoteAuth {
    transports: Transports,
    identity: Arc<Identity>,
    cooldowns: Arc<Cooldowns>,
    renewal_delay: Duration,
}

impl RemoteAuth {
    /// Sends nothing. Constructing it must not show or start a code on its own.
    pub fn new(transports: Transports, identity: Arc<Identity>, cooldowns: Arc<Cooldowns>) -> Self {
        Self {
            transports,
            identity,
            cooldowns,
            renewal_delay: RENEWAL_DELAY,
        }
    }

    pub fn renewal_delay(&self) -> Duration {
        self.renewal_delay
    }

    pub fn set_renewal_delay(&mut self, delay: Duration) {
        self.renewal_delay = delay;
    }

    fn ensure_allowed(&self) -> Result<(), RemoteAuthError> {
        match self.cooldowns.get(COOLDOWN_KEY) {
            None => Ok(()),
            Some(wait) => Err(RemoteAuthError {
                rate_limited: wait.rate_limited,
                challenge: wait.captcha,
                ..failed(&wait.describe())
            }),
        }
    }

    /// Runs until signed in, canceled or failed, showing up to four replacement codes.
    pub async fn run(
        &self,
        update: &(dyn Fn(RemoteAuthUpdate) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<Secret, RemoteAuthError> {
        let mut attempt = 0;
        loop {
            self.ensure_allowed()?;
            match self.attempt(update, cancel).await {
                Err(e)
                    if e.stage == RemoteAuthStage::Expired
                        && !e.challenge
                        && !e.rate_limited
                        && attempt < MAX_RENEWALS
                        && !cancel.is_cancelled() =>
                {
                    attempt += 1;
                    self.ensure_allowed()?;
                    update(RemoteAuthUpdate::Expired);
                    tokio::select! {
                        () = cancel.cancelled() => return Err(canceled()),
                        () = tokio::time::sleep(self.renewal_delay) => {}
                    }
                }
                done => return done,
            }
        }
    }

    /// One QR code, with cooldown bookkeeping.
    async fn attempt(
        &self,
        update: &(dyn Fn(RemoteAuthUpdate) + Send + Sync),
        cancel: &CancellationToken,
    ) -> Result<Secret, RemoteAuthError> {
        let result = tokio::select! {
            biased;
            () = cancel.cancelled() => Err(canceled()),
            result = self.session(update) => result,
        };
        match &result {
            Ok(_) => self.cooldowns.clear(COOLDOWN_KEY),
            Err(e) if e.rate_limited || e.challenge => {
                let wait = if e.challenge {
                    CHALLENGE_COOLDOWN
                } else {
                    e.retry_after.unwrap_or(DEFAULT_RATE_LIMIT_COOLDOWN)
                };
                self.cooldowns
                    .record(COOLDOWN_KEY, &e.message, e.challenge, e.rate_limited, wait);
            }
            Err(_) => self.cooldowns.reset_strikes(COOLDOWN_KEY),
        }
        result
    }

    async fn session(
        &self,
        update: &(dyn Fn(RemoteAuthUpdate) + Send + Sync),
    ) -> Result<Secret, RemoteAuthError> {
        update(RemoteAuthUpdate::Connecting);
        let keys = Keys::generate().await?;
        let connect =
            self.transports
                .sockets
                .connect(GATEWAY_URL, self.identity.socket_headers(), MAX_FRAME);
        let mut socket = timeout(Duration::from_secs(15), connect)
            .await
            .map_err(|_| failed(STOPPED))?
            .map_err(|_| failed(STOPPED))?;
        let hello = timeout(Duration::from_secs(20), socket.receiver.receive())
            .await
            .map_err(|_| failed(STOPPED))?;
        let hello = packet(hello.map_err(|_| failed(STOPPED))?)?;
        let interval = hello.int("heartbeat_interval").unwrap_or(0);
        let lifetime = hello.int("timeout_ms").unwrap_or(0);
        if hello.str_("op") != "hello"
            || !(1000..=300_000).contains(&interval)
            || !(1000..=600_000).contains(&lifetime)
        {
            return Err(failed("QR sign-in could not start."));
        }
        let interval = Duration::from_millis(interval.unsigned_abs());
        let deadline = Instant::now() + Duration::from_millis(lifetime.unsigned_abs() + 2000);
        let expired = || error(RemoteAuthStage::Expired, "QR code expired.");

        let fingerprint = URL_SAFE_NO_PAD.encode(Sha256::digest(&keys.public_der));
        let init = json!({"op": "init", "encoded_public_key": STANDARD.encode(&keys.public_der)});
        write(&mut socket.sender, init).await?;

        let mut ready = false;
        let mut awaiting_ack = false;
        let mut beat = Instant::now() + interval;
        loop {
            let frame = tokio::select! {
                biased;
                () = sleep_until(deadline) => return Err(expired()),
                () = sleep_until(beat) => {
                    if awaiting_ack {
                        return Err(failed(STOPPED));
                    }
                    awaiting_ack = true;
                    write(&mut socket.sender, json!({"op": "heartbeat"})).await?;
                    beat += interval;
                    continue;
                }
                frame = socket.receiver.receive() => frame.map_err(|_| failed(STOPPED))?,
            };
            let message = packet(frame)?;
            match message.str_("op") {
                "nonce_proof" => {
                    let nonce = keys.decrypt(message.str_("encrypted_nonce"))?;
                    write(
                        &mut socket.sender,
                        json!({"op": "nonce_proof", "nonce": URL_SAFE_NO_PAD.encode(&*nonce)}),
                    )
                    .await?;
                }
                "pending_remote_init" => {
                    if message.str_("fingerprint") != fingerprint {
                        return Err(failed("Discord returned an unexpected QR code."));
                    }
                    ready = true;
                    update(RemoteAuthUpdate::WaitingForScan {
                        url: format!("https://discord.com/ra/{fingerprint}"),
                        fingerprint: fingerprint.clone(),
                    });
                }
                "pending_ticket" => {
                    if !ready {
                        return Err(failed(UNEXPECTED));
                    }
                    let payload = keys.text(message.str_("encrypted_user_payload"))?;
                    let parts: Vec<&str> = payload.splitn(4, ':').collect();
                    let [user, _, avatar, name] = parts[..] else {
                        return Err(failed(UNEXPECTED));
                    };
                    if !aaacord_types::is_snowflake(user) || name.is_empty() {
                        return Err(failed(UNEXPECTED));
                    }
                    update(RemoteAuthUpdate::Scanned {
                        user_id: user.into(),
                        username: name.into(),
                        avatar: avatar.into(),
                    });
                }
                "pending_login" => {
                    let ticket = message.str_("ticket");
                    if !ready || ticket.is_empty() {
                        return Err(failed(UNEXPECTED));
                    }
                    update(RemoteAuthUpdate::Approved);
                    let encrypted = tokio::select! {
                        () = sleep_until(deadline) => return Err(expired()),
                        encrypted = self.exchange(ticket) => encrypted?,
                    };
                    let token = keys.text(&encrypted)?;
                    if token.is_empty() || !token.bytes().all(|b| (33..=126).contains(&b)) {
                        return Err(failed(NOT_APPROVED));
                    }
                    return Ok(Secret::new(token.as_str()));
                }
                "cancel" => {
                    return Err(error(
                        RemoteAuthStage::Canceled,
                        "Sign-in canceled on the phone.",
                    ));
                }
                "heartbeat_ack" => awaiting_ack = false,
                _ => {}
            }
        }
    }

    async fn send(&self, request: HttpRequest) -> Option<HttpResponse> {
        timeout(
            Duration::from_secs(20),
            self.transports.http.send(request, MAX_RESPONSE),
        )
        .await
        .ok()?
        .ok()
    }

    /// Trades the approval ticket for the encrypted token. The fingerprint is probed for
    /// this exchange only.
    async fn exchange(&self, ticket: &str) -> Result<String, RemoteAuthError> {
        let fingerprint = self
            .identity
            .probe_fingerprint(&*self.transports.http)
            .await;
        let request = HttpRequest {
            method: Method::Post,
            url: TICKET_URL.into(),
            headers: self.identity.auth_headers(Some(&fingerprint)),
            body: Body::json(&json!({"ticket": ticket})),
        };
        let response = self
            .send(request)
            .await
            .ok_or_else(|| failed(NOT_APPROVED))?;
        let body = response.json().unwrap_or_default();
        if !response.is_success() {
            if response.status == 429 {
                return Err(RemoteAuthError {
                    rate_limited: true,
                    retry_after: retry_after(&response),
                    ..failed("Rate limited. Wait before trying again.")
                });
            }
            return Err(if is_challenge(&body) {
                challenged()
            } else {
                failed(NOT_APPROVED)
            });
        }
        if is_challenge(&body) {
            return Err(challenged());
        }
        match body.str_("encrypted_token") {
            "" => Err(failed(NOT_APPROVED)),
            encrypted => Ok(encrypted.to_owned()),
        }
    }
}

#[cfg(test)]
mod tests;
