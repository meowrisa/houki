//! Sticker packs, Discord's GIF search and the read-only frecency settings.

use super::{FrecencySettings, escape, id};
use crate::error::Error;
use crate::rest::Session;
use aaacord_types::json::Json;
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

    /// The account's synced favorites and emoji ranks. There is no write counterpart.
    pub async fn frecency_settings(&self) -> Result<FrecencySettings, Error> {
        let data = self.get("users/@me/settings-proto/2").await?;
        Ok(FrecencySettings::from_base64(data.str_("settings")))
    }
}
