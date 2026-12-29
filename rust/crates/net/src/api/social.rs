//! Relationships, users, profiles, direct messages and calls.

use super::{array, id};
use crate::error::Error;
use crate::rest::Session;
use crate::transport::{Body, Method};
use aaacord_types::is_snowflake;
use serde_json::{Map, Value, json};

impl Session {
    pub async fn relationships(&self) -> Result<Vec<Value>, Error> {
        array(self.get("users/@me/relationships").await?)
    }

    pub async fn add_friend(
        &self,
        username: &str,
        discriminator: Option<&str>,
        note: Option<&str>,
    ) -> Result<(), Error> {
        let mut body = Map::new();
        body.insert("username".into(), username.into());
        for (key, value) in [("discriminator", discriminator), ("note", note)] {
            if let Some(value) = value.filter(|v| !v.is_empty()) {
                body.insert(key.into(), value.into());
            }
        }
        self.post("users/@me/relationships", &Value::Object(body))
            .await
            .map(drop)
    }

    pub async fn accept_friend(&self, user: &str) -> Result<(), Error> {
        let path = format!("users/@me/relationships/{}", id(user)?);
        self.request(Method::Put, &path, Body::json(&json!({})))
            .await
            .map(drop)
    }

    pub async fn block_user(&self, user: &str) -> Result<(), Error> {
        let path = format!("users/@me/relationships/{}", id(user)?);
        self.request(Method::Put, &path, Body::json(&json!({ "type": 2 })))
            .await
            .map(drop)
    }

    pub async fn remove_relationship(&self, user: &str) -> Result<(), Error> {
        let path = format!("users/@me/relationships/{}", id(user)?);
        self.act(Method::Delete, &path).await
    }

    pub async fn user(&self, user: &str) -> Result<Value, Error> {
        let path = format!("users/{}", id(user)?);
        self.get(&path).await
    }

    /// The full profile; a guild id adds the member's per-server fields.
    pub async fn profile(&self, user: &str, guild: Option<&str>) -> Result<Value, Error> {
        let mut path = format!(
            "users/{}/profile?with_mutual_guilds=true&with_mutual_friends=true&with_mutual_friends_count=true",
            id(user)?
        );
        if let Some(guild) = guild.filter(|g| is_snowflake(g)) {
            path += "&guild_id=";
            path += guild;
        }
        self.get(&path).await
    }

    pub async fn create_dm(&self, user: &str) -> Result<Value, Error> {
        let body = json!({"recipient_id": id(user)?});
        self.post("users/@me/channels", &body).await
    }

    pub async fn ring(&self, channel: &str) -> Result<(), Error> {
        let path = format!("channels/{}/call/ring", id(channel)?);
        self.post(&path, &json!({"recipients": null}))
            .await
            .map(drop)
    }

    /// Stops ringing for this account.
    pub async fn decline(&self, channel: &str) -> Result<(), Error> {
        let path = format!("channels/{}/call/stop-ringing", id(channel)?);
        self.post(&path, &json!({})).await.map(drop)
    }
}
