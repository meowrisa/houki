//! Email/MFA authentication and explicit-start-only QR (remote auth) orchestration.
//!
//! Safety rules:
//! - Both flows go through [`TransportGuard`]; `Offline` mode refuses every attempt and
//!   never touches `Transports::real()`.
//! - Captcha / verification challenges immediately stop the attempt (no retry or bypass).
//! - [`RemoteAuthController`] **never** starts on construction; QR sign-in starts only
//!   when [`RemoteAuthController::start`] is explicitly called.

use crate::transport::{TransportGuard, TransportGuardError};
use aaacord_net::CancellationToken;
use aaacord_net::cooldown::Cooldowns;
use aaacord_net::email_auth::{AuthError, AuthResult, EmailAuth, MfaMethod};
use aaacord_net::identity::Identity;
use aaacord_net::remote_auth::{RemoteAuth, RemoteAuthError, RemoteAuthStage, RemoteAuthUpdate};
use aaacord_net::secret::Secret;
use aaacord_net::transport::BoxFuture;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;
use tokio::sync::watch;
use tokio::task::JoinHandle;

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EmailFlowError {
    #[error("{0}")]
    Offline(TransportGuardError),
    #[error("{0}")]
    Auth(AuthError),
}

/// Email/phone login + MFA/SMS controller gated by [`TransportGuard`].
pub struct EmailAuthController {
    guard: Arc<TransportGuard>,
    identity: Arc<Identity>,
    cooldowns: Arc<Cooldowns>,
    refresh_build_number: bool,
}

impl EmailAuthController {
    /// Constructing sends nothing.
    pub fn new(
        guard: Arc<TransportGuard>,
        identity: Arc<Identity>,
        cooldowns: Arc<Cooldowns>,
    ) -> Self {
        Self {
            guard,
            identity,
            cooldowns,
            refresh_build_number: true,
        }
    }

    pub fn set_refresh_build_number(&mut self, on: bool) {
        self.refresh_build_number = on;
    }

    fn client(&self) -> Result<EmailAuth, EmailFlowError> {
        let transports = self.guard.resolve().map_err(EmailFlowError::Offline)?;
        let mut auth = EmailAuth::new(
            transports.http,
            self.identity.clone(),
            self.cooldowns.clone(),
        );
        auth.set_refresh_build_number(self.refresh_build_number);
        Ok(auth)
    }

    pub async fn login(
        &self,
        login: &str,
        password: &Secret,
    ) -> Result<AuthResult, EmailFlowError> {
        let auth = self.client()?;
        auth.login(login, password)
            .await
            .map_err(EmailFlowError::Auth)
    }

    pub async fn verify_mfa(
        &self,
        method: MfaMethod,
        ticket: &Secret,
        login_instance_id: &str,
        code: &str,
    ) -> Result<AuthResult, EmailFlowError> {
        let auth = self.client()?;
        auth.verify_mfa(method, ticket, login_instance_id, code)
            .await
            .map_err(EmailFlowError::Auth)
    }

    pub async fn send_sms(&self, ticket: &Secret) -> Result<String, EmailFlowError> {
        let auth = self.client()?;
        auth.send_sms(ticket).await.map_err(EmailFlowError::Auth)
    }
}

/// Pluggable QR sign-in runner so offline tests can inject a fake flow without
/// `Transports::real()`. Production code uses [`NetQrRunner`].
pub trait QrRunner: Send + Sync + 'static {
    fn run<'a>(
        &'a self,
        update: &'a (dyn Fn(RemoteAuthUpdate) + Send + Sync),
        cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<Secret, RemoteAuthError>>;
}

/// Aborts the cancel-bridge task when the `NetQrRunner::run` future finishes or is dropped.
struct AbortOnDrop(Option<JoinHandle<()>>);

impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        if let Some(handle) = self.0.take() {
            handle.abort();
        }
    }
}

/// [`QrRunner`] backed by [`aaacord_net::remote_auth::RemoteAuth::run`], strictly gated
/// by [`TransportGuard`] so offline/demo mode never touches `Transports::real()`.
pub struct NetQrRunner {
    guard: Arc<TransportGuard>,
    identity: Arc<Identity>,
    cooldowns: Arc<Cooldowns>,
    renewal_delay: Option<Duration>,
}

impl std::fmt::Debug for NetQrRunner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("NetQrRunner")
            .field("guard", &self.guard)
            .field("renewal_delay", &self.renewal_delay)
            .finish()
    }
}

impl NetQrRunner {
    /// Constructing sends nothing and does not touch `Transports::real()`.
    pub fn new(
        guard: Arc<TransportGuard>,
        identity: Arc<Identity>,
        cooldowns: Arc<Cooldowns>,
    ) -> Self {
        Self {
            guard,
            identity,
            cooldowns,
            renewal_delay: None,
        }
    }

    pub fn guard(&self) -> &Arc<TransportGuard> {
        &self.guard
    }

    pub fn set_renewal_delay(&mut self, delay: Duration) {
        self.renewal_delay = Some(delay);
    }
}

impl QrRunner for NetQrRunner {
    fn run<'a>(
        &'a self,
        update: &'a (dyn Fn(RemoteAuthUpdate) + Send + Sync),
        mut cancel: watch::Receiver<bool>,
    ) -> BoxFuture<'a, Result<Secret, RemoteAuthError>> {
        Box::pin(async move {
            let transports = self.guard.resolve().map_err(|err| RemoteAuthError {
                stage: RemoteAuthStage::Failed,
                message: err.to_string(),
                rate_limited: false,
                challenge: false,
                retry_after: None,
            })?;
            let mut remote =
                RemoteAuth::new(transports, self.identity.clone(), self.cooldowns.clone());
            if let Some(delay) = self.renewal_delay {
                remote.set_renewal_delay(delay);
            }
            let cancel_token = CancellationToken::new();
            let _bridge = if *cancel.borrow() {
                cancel_token.cancel();
                AbortOnDrop(None)
            } else {
                let child = cancel_token.clone();
                AbortOnDrop(Some(tokio::spawn(async move {
                    while cancel.changed().await.is_ok() {
                        if *cancel.borrow() {
                            child.cancel();
                            break;
                        }
                    }
                })))
            };
            remote.run(update, &cancel_token).await
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum QrFlowError {
    #[error("{0}")]
    Offline(TransportGuardError),
    #[error("QR sign-in is already running.")]
    AlreadyRunning,
    #[error("QR sign-in was canceled.")]
    Canceled,
    #[error("{0}")]
    Remote(RemoteAuthError),
}

/// Explicit-start-only QR sign-in state machine.
///
/// Constructing this type does **not** connect, generate keys, or emit updates.
pub struct RemoteAuthController {
    guard: Arc<TransportGuard>,
    generation: AtomicU64,
    started_count: AtomicU64,
    active_cancel: Option<watch::Sender<bool>>,
    stage: RemoteAuthStage,
}

impl std::fmt::Debug for RemoteAuthController {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RemoteAuthController")
            .field("stage", &self.stage)
            .field("active", &self.is_active())
            .field("started_count", &self.started_count())
            .finish()
    }
}

impl RemoteAuthController {
    /// Idle by default — never auto-starts QR sign-in.
    pub fn new(guard: Arc<TransportGuard>) -> Self {
        Self {
            guard,
            generation: AtomicU64::new(0),
            started_count: AtomicU64::new(0),
            active_cancel: None,
            stage: RemoteAuthStage::Canceled,
        }
    }

    pub fn is_active(&self) -> bool {
        self.active_cancel.is_some()
    }

    pub fn stage(&self) -> RemoteAuthStage {
        self.stage
    }

    pub fn generation(&self) -> u64 {
        self.generation.load(Ordering::Relaxed)
    }

    /// Number of times [`RemoteAuthController::start`] actually invoked a runner.
    pub fn started_count(&self) -> u64 {
        self.started_count.load(Ordering::Relaxed)
    }

    /// Cancels any active QR attempt and advances the generation so late callbacks are dropped.
    pub fn cancel(&mut self) {
        self.generation.fetch_add(1, Ordering::Relaxed);
        if let Some(tx) = self.active_cancel.take() {
            let _ = tx.send(true);
        }
        self.stage = RemoteAuthStage::Canceled;
    }

    /// Explicitly starts one QR sign-in attempt. Refuses offline mode before invoking `runner`.
    pub async fn start<R: QrRunner>(
        &mut self,
        runner: &R,
        on_update: &(dyn Fn(RemoteAuthUpdate) + Send + Sync),
    ) -> Result<Secret, QrFlowError> {
        // Guard first: offline/demo mode refuses without ever touching the runner or network.
        if let Err(err) = self.guard.resolve() {
            self.stage = RemoteAuthStage::Failed;
            return Err(QrFlowError::Offline(err));
        }
        if self.active_cancel.is_some() {
            return Err(QrFlowError::AlreadyRunning);
        }
        let attempt = self.generation.fetch_add(1, Ordering::Relaxed) + 1;
        let (tx, mut rx) = watch::channel(false);
        self.active_cancel = Some(tx);
        self.started_count.fetch_add(1, Ordering::Relaxed);
        self.stage = RemoteAuthStage::Connecting;

        let generation = &self.generation;
        let forward = |update: RemoteAuthUpdate| {
            if generation.load(Ordering::Relaxed) == attempt {
                on_update(update);
            }
        };

        let runner_rx = rx.clone();
        let result = tokio::select! {
            biased;
            _ = rx.changed() => Err(QrFlowError::Canceled),
            res = runner.run(&forward, runner_rx) => match res {
                Ok(secret) => Ok(secret),
                Err(err) => Err(QrFlowError::Remote(err)),
            },
        };

        if self.generation.load(Ordering::Relaxed) == attempt {
            self.active_cancel = None;
            self.stage = match &result {
                Ok(_) => RemoteAuthStage::Approved,
                Err(QrFlowError::Canceled) => RemoteAuthStage::Canceled,
                Err(QrFlowError::Remote(e)) => e.stage,
                Err(_) => RemoteAuthStage::Failed,
            };
        }
        result
    }
}
