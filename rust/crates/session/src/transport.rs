//! Runtime transport guard that keeps offline/demo mode and tests strictly off the network.
//!
//! Only [`TransportMode::Live`] may construct [`Transports::real`], and [`TransportMode::Offline`]
//! refuses every network request without ever touching `Transports::real`.

use aaacord_net::transport::{TransportError, Transports};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransportGuardError {
    #[error("Network access is disabled in offline mode.")]
    OfflineRefused,
    #[error("Real transports are unavailable: {0}")]
    RealUnavailable(TransportError),
}

/// Explicitly selects how a session accesses the network.
#[derive(Clone)]
pub enum TransportMode {
    /// Demo / offline mode: never constructs `Transports::real()` and refuses all network calls.
    Offline,
    /// Tests and local harnesses: uses caller-supplied in-memory or loopback transports.
    Injected(Transports),
    /// Live mode: lazily constructs `Transports::real()` on explicit network access only.
    Live,
}

impl std::fmt::Debug for TransportMode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Offline => "TransportMode::Offline",
            Self::Injected(_) => "TransportMode::Injected(..)",
            Self::Live => "TransportMode::Live",
        })
    }
}

/// Runtime guard wrapping [`TransportMode`] with observable telemetry for offline assertions.
pub struct TransportGuard {
    mode: TransportMode,
    refused_attempts: AtomicUsize,
    real_attempted: AtomicBool,
}

impl std::fmt::Debug for TransportGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TransportGuard")
            .field("mode", &self.mode)
            .field(
                "refused_attempts",
                &self.refused_attempts.load(Ordering::Relaxed),
            )
            .field(
                "real_attempted",
                &self.real_attempted.load(Ordering::Relaxed),
            )
            .finish()
    }
}

impl TransportGuard {
    pub fn offline() -> Self {
        Self {
            mode: TransportMode::Offline,
            refused_attempts: AtomicUsize::new(0),
            real_attempted: AtomicBool::new(false),
        }
    }

    pub fn injected(transports: Transports) -> Self {
        Self {
            mode: TransportMode::Injected(transports),
            refused_attempts: AtomicUsize::new(0),
            real_attempted: AtomicBool::new(false),
        }
    }

    /// Creates a live guard. Constructing it sends nothing and does not call `Transports::real()`.
    pub fn live() -> Self {
        Self {
            mode: TransportMode::Live,
            refused_attempts: AtomicUsize::new(0),
            real_attempted: AtomicBool::new(false),
        }
    }

    pub fn from_mode(mode: TransportMode) -> Self {
        Self {
            mode,
            refused_attempts: AtomicUsize::new(0),
            real_attempted: AtomicBool::new(false),
        }
    }

    pub fn mode(&self) -> &TransportMode {
        &self.mode
    }

    pub fn is_offline(&self) -> bool {
        matches!(self.mode, TransportMode::Offline)
    }

    pub fn allows_network(&self) -> bool {
        !self.is_offline()
    }

    /// Number of network requests refused because the guard is in [`TransportMode::Offline`].
    pub fn refused_attempts(&self) -> usize {
        self.refused_attempts.load(Ordering::Relaxed)
    }

    /// `true` only if [`TransportGuard::resolve`] attempted to build `Transports::real()`.
    /// Always `false` in offline and injected modes.
    pub fn real_attempted(&self) -> bool {
        self.real_attempted.load(Ordering::Relaxed)
    }

    /// Returns a [`Transports`] handle if allowed, refusing [`TransportMode::Offline`] before
    /// `Transports::real()` can ever be reached.
    pub fn resolve(&self) -> Result<Transports, TransportGuardError> {
        match &self.mode {
            TransportMode::Offline => {
                self.refused_attempts.fetch_add(1, Ordering::Relaxed);
                Err(TransportGuardError::OfflineRefused)
            }
            TransportMode::Injected(transports) => Ok(transports.clone()),
            TransportMode::Live => {
                self.real_attempted.store(true, Ordering::Relaxed);
                Transports::real().map_err(TransportGuardError::RealUnavailable)
            }
        }
    }
}
