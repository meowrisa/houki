//! Every REST endpoint the C# client uses, as methods on [`crate::rest::Session`].
//!
//! Responses are Discord's JSON, untouched: message, channel and user parsing belongs to
//! `aaacord-content` and `aaacord-directory`. Message lists arrive newest first. Ids are
//! validated here, and a refused argument sends nothing.

mod activity;
mod favorites;
mod guilds;
mod interactions;
mod media;
mod messages;
mod social;
mod spotify;
mod threads;
mod uploads;

pub use activity::{ActivityInviteDraft, ResolvedActivity, RpcApplication, activity_payload};
pub use favorites::{
    CustomStatus, EmojiFrecencyEntry, FavoriteGif, FrecencySettings, decode_custom_status,
    decode_frecency_settings,
};
pub use guilds::{Directory, InviteInfo, parse_invite_code};
pub use interactions::{
    CommandRef, CommandValue, ModalSubmit, PathOption, Target, new_interaction_nonce,
};
pub use messages::{
    Draft, HISTORY_PAGE_SIZE, MAX_READS, Mention, PinsPage, SearchHit, allowed_mentions, new_nonce,
};
pub use spotify::{SPOTIFY_API_BASE, SpotifyApi, SpotifyError, SpotifyTrack};
pub use uploads::{MAX_FILE, MAX_FILES, MAX_TOTAL, Upload, VoiceMemo};

use crate::error::{Error, Uncertain};
use crate::rest::Session;
use crate::transport::{Body, Method};
use aaacord_types::is_snowflake;
use serde_json::Value;

pub(crate) const BAD_ID: &str = "Unexpected Discord identifier.";

pub(crate) fn id(value: &str) -> Result<&str, Error> {
    if is_snowflake(value) {
        Ok(value)
    } else {
        Err(Error::Invalid(BAD_ID))
    }
}

/// `Uri.EscapeDataString`: everything but the RFC 3986 unreserved characters.
pub(crate) fn escape(value: &str) -> String {
    use std::fmt::Write as _;
    let mut out = String::with_capacity(value.len());
    for byte in value.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'.' | b'_' | b'~') {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
    }
    out
}

/// A response that should have been a list.
pub(crate) fn array(value: Value) -> Result<Vec<Value>, Error> {
    match value {
        Value::Array(items) => Ok(items),
        _ => Err(Error::Uncertain(Uncertain::BadResponse)),
    }
}

impl Session {
    pub(crate) async fn get(&self, path: &str) -> Result<Value, Error> {
        self.request(Method::Get, path, Body::Empty).await
    }

    pub(crate) async fn post(&self, path: &str, body: &Value) -> Result<Value, Error> {
        self.request(Method::Post, path, Body::json(body)).await
    }

    /// A bodiless write whose response does not matter.
    pub(crate) async fn act(&self, method: Method, path: &str) -> Result<(), Error> {
        self.request(method, path, Body::Empty).await.map(drop)
    }
}

#[cfg(test)]
mod tests;
