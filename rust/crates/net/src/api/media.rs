//! Sticker packs, Discord's GIF search and the read-only favorite GIF list.

use super::{FavoriteGif, decode_favorite_gifs, escape, id};
use crate::error::Error;
use crate::rest::Session;
use aaacord_types::json::Json;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::Value;

impl Session {
    pub async fn sticker_packs(&self) -> Result<Value, Error> {
        self.get("sticker-packs").await
    }

    pub async fn guild_stickers(&self, guild: &str) -> Result<Value, Error> {
        let path = format!("guilds/{}/stickers", id(guild)?);
        self.get(&path).await
    }

    pub async fn gif_search(&self, query: &str, limit: u32) -> Result<Value, Error> {
        let path = format!(
            "gifs/search?q={}&limit={}&media_format=gif",
            escape(query),
            limit.clamp(1, 50)
        );
        self.get(&path).await
    }

    pub async fn gif_trending(&self, limit: u32) -> Result<Value, Error> {
        let path = format!(
            "gifs/trending?limit={}&media_format=gif",
            limit.clamp(1, 50)
        );
        self.get(&path).await
    }

    /// The account's synced favorites, newest first. There is no write counterpart.
    pub async fn favorite_gifs(&self) -> Result<Vec<FavoriteGif>, Error> {
        let data = self.get("users/@me/settings-proto/2").await?;
        Ok(STANDARD
            .decode(data.str_("settings"))
            .map(|bytes| decode_favorite_gifs(&bytes))
            .unwrap_or_default())
    }
}
