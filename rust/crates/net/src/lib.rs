//! Discord networking for Houki: identity, REST, gateway, sign-in and the account store.
//!
//! All traffic goes through the [`transport`] traits. Creating any object here sends nothing.
//! Async work needs a tokio runtime with the time driver (and IO for the real transports).
//!
//! | Module | Responsibility |
//! | --- | --- |
//! | [`identity`] | Browser identity headers and properties |
//! | [`rest`], [`api`] | Session requests, messages, commands, and API endpoints |
//! | [`gateway`] | Gateway connection, heartbeats, and event allowlist |
//! | [`email_auth`], [`remote_auth`], [`cooldown`], [`qr`] | Email/QR sign-in, cooldowns, and QR encoding |
//! | [`accounts`] | DPAPI-protected saved-account store |

pub mod accounts;
pub mod api;
pub mod cooldown;
pub mod email_auth;
pub mod error;
pub mod gateway;
pub mod identity;
pub mod qr;
mod rate_limit;
pub mod remote_auth;
pub mod rest;
pub mod secret;
pub mod transport;

pub use error::{Error, Rejection, Uncertain};
pub use identity::Identity;
pub use rest::Session;
pub use secret::Secret;
pub use tokio_util::sync::CancellationToken;
pub use transport::Transports;

#[cfg(test)]
mod test_support;
