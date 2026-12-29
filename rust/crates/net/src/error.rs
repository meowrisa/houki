//! Typed request failures. The distinction that matters to a caller is whether Discord can
//! have acted on the request: see [`Error::may_have_been_delivered`].
//!
//! No variant carries a URL, a body, a token or message text.

use std::time::Duration;

pub const SESSION_EXPIRED: &str = "Session expired. Sign in again.";
pub const SLOW_DOWN: &str = "Too many requests. Try again later.";
pub const INBOX_WARNING: &str = "Couldn’t load direct messages.";

/// Why Discord ended the whole session. Nothing else is sent after one of these.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rejection {
    /// HTTP 401, gateway close 4004 or an invalid initial gateway session.
    SessionExpired,
    /// A captcha or verification challenge. It is never solved or bypassed.
    Verification,
    /// The account is disabled or suspended.
    Restricted,
}

impl Rejection {
    pub fn reason(self) -> &'static str {
        match self {
            Self::SessionExpired => SESSION_EXPIRED,
            Self::Verification => "Verify your account in Discord.",
            Self::Restricted => {
                "Account disabled or suspended. Review your account standing in Discord."
            }
        }
    }

    fn message(self) -> &'static str {
        match self {
            Self::Verification => "Verification required. Open Discord to continue.",
            other => other.reason(),
        }
    }
}

/// Why the outcome of a request is unknown.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Uncertain {
    Timeout,
    /// The connection failed or broke.
    Network,
    /// A 408, 5xx, redirect or other status that does not say the request was refused.
    Status(u16),
    /// A success status whose body could not be read.
    BadResponse,
    /// The session was closed while the request was in flight.
    Closed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Error {
    /// Refused locally. Nothing was sent.
    Invalid(&'static str),
    /// The session had already ended. Nothing was sent.
    Ended,
    /// No live gateway connection. Nothing was sent.
    NotConnected,
    /// A cooldown (`local`) or a 429 answer. Either way Discord did not act on it.
    RateLimited { retry_after: Duration, local: bool },
    /// Challenge, disabled, suspended or 401. The session is now closed.
    SessionRejected(Rejection),
    /// A definite 4xx refusal of this request only.
    Rejected { status: u16, code: Option<i64> },
    /// The request may or may not have taken effect. Never replay it automatically.
    Uncertain(Uncertain),
}

impl Error {
    /// `true` when the caller must assume the action might have happened, and so must not
    /// repeat a send without reusing its nonce and asking the user.
    pub fn may_have_been_delivered(&self) -> bool {
        matches!(self, Self::Uncertain(_))
    }

    /// HTTP status behind the failure, when there was one.
    pub fn status(&self) -> Option<u16> {
        match self {
            Self::Rejected { status, .. } | Self::Uncertain(Uncertain::Status(status)) => {
                Some(*status)
            }
            Self::RateLimited { local: false, .. } => Some(429),
            Self::SessionRejected(Rejection::SessionExpired) => Some(401),
            _ => None,
        }
    }

    /// Text for accepting or previewing an invite.
    pub fn invite_message(&self) -> String {
        match self {
            Self::Invalid(message) => (*message).into(),
            Self::SessionRejected(Rejection::SessionExpired) => SESSION_EXPIRED.into(),
            Self::SessionRejected(rejection) => rejection.message().into(),
            Self::RateLimited { .. } => SLOW_DOWN.into(),
            _ => match self.status() {
                Some(404) => "This invite is invalid or has expired.",
                Some(403) => "You can’t join this server.",
                Some(400) => "Discord declined this invite.",
                _ => "Couldn’t reach Discord. Try again.",
            }
            .into(),
        }
    }

    /// Text for creating a server.
    pub fn create_guild_message(&self) -> String {
        match self {
            Self::Invalid(message) => (*message).into(),
            Self::SessionRejected(rejection) => rejection.message().into(),
            Self::RateLimited { .. } => SLOW_DOWN.into(),
            _ => match self.status() {
                Some(400) => "Discord declined this server name.",
                Some(403) => "You can’t create a server with this account.",
                _ => "Couldn’t create the server. Try again.",
            }
            .into(),
        }
    }

    /// Text for leaving a server or managing invites.
    pub fn server_action_message(&self) -> String {
        match self {
            Self::SessionRejected(rejection) => rejection.message().into(),
            Self::RateLimited { .. } => SLOW_DOWN.into(),
            _ => match self.status() {
                Some(403) => "You don’t have permission for this action.",
                Some(404) => "The server, channel or invite is no longer available.",
                _ => "Couldn’t complete the action. Check Discord before trying again.",
            }
            .into(),
        }
    }
}

fn status_message(status: u16) -> &'static str {
    match status {
        400 => "Request declined. Check Discord for details.",
        403 => "You don’t have access.",
        404 => "The channel or message is no longer available.",
        413 => "The upload exceeds Discord’s limit.",
        _ => "Discord couldn’t complete the request.",
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Invalid(message) => message,
            Self::Ended => "Session closed.",
            Self::NotConnected => "Live updates are not connected.",
            Self::RateLimited { .. } => SLOW_DOWN,
            Self::SessionRejected(rejection) => rejection.message(),
            Self::Rejected { status, .. } | Self::Uncertain(Uncertain::Status(status)) => {
                status_message(*status)
            }
            Self::Uncertain(Uncertain::Timeout) => "Connection timed out.",
            Self::Uncertain(Uncertain::Network) => "Check your connection.",
            Self::Uncertain(Uncertain::BadResponse) => "Unexpected response from Discord.",
            Self::Uncertain(Uncertain::Closed) => "Session closed.",
        })
    }
}

impl std::error::Error for Error {}
