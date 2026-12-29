//! The account directory, invites and server membership.

use super::{array, id};
use crate::error::{Error, INBOX_WARNING, Uncertain};
use crate::rest::Session;
use crate::transport::{Body, Method};
use aaacord_types::json::Json;
use aaacord_types::{Id, is_snowflake};
use serde_json::{Value, json};

#[derive(Debug)]
pub struct Directory {
    pub me: Value,
    pub guilds: Vec<Value>,
    pub dms: Vec<Value>,
    /// Set when direct messages were refused; the rest of the account still loads.
    pub warning: Option<&'static str>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteInfo {
    pub code: String,
    pub guild_id: Id,
    pub guild_name: String,
    pub guild_icon: String,
    pub channel_id: String,
    pub channel_name: String,
    pub inviter: String,
    pub members: i64,
    pub online: i64,
    pub expires_at: String,
}

/// The code from an invite link or a bare code, if it is one of Discord's.
pub fn parse_invite_code(input: &str) -> Option<String> {
    let mut text = input.trim().to_owned();
    if text.is_empty() || text.len() > 300 {
        return None;
    }
    const LINKS: [&str; 6] = [
        "discord.gg/",
        "www.discord.gg/",
        "discord.com/invite/",
        "discordapp.com/invite/",
        "ptb.discord.com/invite/",
        "canary.discord.com/invite/",
    ];
    let lower = text.to_ascii_lowercase();
    if text.contains("://") || LINKS.iter().any(|p| lower.starts_with(p)) {
        let candidate = if lower.starts_with("http") {
            text.clone()
        } else {
            format!("https://{text}")
        };
        let url = url::Url::parse(&candidate).ok()?;
        let host = url.host_str()?;
        if !matches!(
            host,
            "discord.gg"
                | "www.discord.gg"
                | "discord.com"
                | "www.discord.com"
                | "discordapp.com"
                | "www.discordapp.com"
                | "ptb.discord.com"
                | "canary.discord.com"
        ) {
            return None;
        }
        let parts: Vec<&str> = url.path().split('/').filter(|p| !p.is_empty()).collect();
        let code = if host.ends_with("discord.gg") {
            parts.first()
        } else if parts.len() >= 2 && parts[0].eq_ignore_ascii_case("invite") {
            parts.get(1)
        } else {
            None
        }?;
        text = (*code).to_owned();
    }
    ((2..=64).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'))
    .then_some(text)
}

fn invite_code(input: &str) -> Result<String, Error> {
    parse_invite_code(input).ok_or(Error::Invalid("Enter a valid Discord invite link or code."))
}

fn parse_invite(data: &Value, fallback: &str) -> Result<InviteInfo, Error> {
    let guild = data.field("guild");
    let (guild_id, guild_name) = (guild.str_("id"), guild.str_("name"));
    if guild_id.is_empty() || guild_name.is_empty() {
        return Err(Error::Invalid("This invite isn’t for a server."));
    }
    let channel = data.field("channel");
    let code = Some(data.str_("code"))
        .filter(|c| !c.is_empty())
        .unwrap_or(fallback);
    Ok(InviteInfo {
        code: code.into(),
        guild_id: guild_id.into(),
        guild_name: guild_name.into(),
        guild_icon: guild.str_("icon").into(),
        channel_id: channel.str_("id").into(),
        channel_name: channel.str_("name").into(),
        inviter: data.field("inviter").display_name().into(),
        members: data.int("approximate_member_count").unwrap_or(0),
        online: data.int("approximate_presence_count").unwrap_or(0),
        expires_at: data.str_("expires_at").into(),
    })
}

fn require_id(value: &Value) -> Result<(), Error> {
    if is_snowflake(value.str_("id")) {
        Ok(())
    } else {
        Err(Error::Uncertain(Uncertain::BadResponse))
    }
}

impl Session {
    /// The signed-in user. Remembers the id so the gateway can refuse another account.
    pub async fn me(&self) -> Result<Value, Error> {
        let me = self.get("users/@me").await?;
        require_id(&me)?;
        self.set_self_id(me.str_("id").into());
        Ok(me)
    }

    pub async fn guilds(&self) -> Result<Vec<Value>, Error> {
        array(self.get("users/@me/guilds?limit=200").await?)
    }

    pub async fn private_channels(&self) -> Result<Vec<Value>, Error> {
        array(self.get("users/@me/channels").await?)
    }

    pub async fn guild_channels(&self, guild: &str) -> Result<Vec<Value>, Error> {
        let path = format!("guilds/{}/channels", id(guild)?);
        array(self.get(&path).await?)
    }

    /// The sign-in requests in order: account, servers, direct messages. `stage` is told
    /// which one is starting.
    pub async fn directory(&self, mut stage: impl FnMut(&'static str)) -> Result<Directory, Error> {
        stage("Account");
        let me = self.me().await?;
        stage("Servers");
        let guilds = self.guilds().await?;
        guilds.iter().try_for_each(require_id)?;
        stage("Direct messages");
        let (dms, warning) = match self.private_channels().await {
            Ok(dms) => {
                dms.iter().try_for_each(require_id)?;
                (dms, None)
            }
            Err(Error::Rejected {
                status: 403 | 404, ..
            }) => (Vec::new(), Some(INBOX_WARNING)),
            Err(error) => return Err(error),
        };
        Ok(Directory {
            me,
            guilds,
            dms,
            warning,
        })
    }

    pub async fn invite(&self, input: &str) -> Result<InviteInfo, Error> {
        let code = invite_code(input)?;
        let data = self
            .get(&format!(
                "invites/{code}?with_counts=true&with_expiration=true"
            ))
            .await?;
        parse_invite(&data, &code)
    }

    /// Joins the server. Call only on an explicit user action.
    pub async fn accept_invite(&self, input: &str) -> Result<InviteInfo, Error> {
        let code = invite_code(input)?;
        let data = self.post(&format!("invites/{code}"), &json!({})).await?;
        let info = parse_invite(&data, &code);
        match info {
            Ok(info) => Ok(info),
            // The accept answer can omit the guild; the lookup fills it in.
            Err(_) if data.field("guild").str_("id").is_empty() => self.invite(&code).await,
            Err(error) => Err(error),
        }
    }

    /// A day-long unlimited invite. Returns the code.
    pub async fn create_invite(&self, channel: &str) -> Result<String, Error> {
        let path = format!("channels/{}/invites", id(channel)?);
        let result = self
            .post(
                &path,
                &json!({"max_age": 86400, "max_uses": 0, "temporary": false, "unique": true}),
            )
            .await?;
        let code = result.str_("code");
        if parse_invite_code(code).as_deref() == Some(code) {
            Ok(code.to_owned())
        } else {
            Err(Error::Uncertain(Uncertain::BadResponse))
        }
    }

    pub async fn revoke_invite(&self, code: &str) -> Result<(), Error> {
        if parse_invite_code(code).as_deref() != Some(code) {
            return Err(Error::Invalid("Invalid invite code."));
        }
        self.act(Method::Delete, &format!("invites/{code}")).await
    }

    /// Changes the account's own nickname in a server, or clears it with `None`. Answers with
    /// the member as it is now.
    pub async fn set_nickname(&self, guild: &str, nick: Option<&str>) -> Result<Value, Error> {
        let path = format!("guilds/{}/members/@me", id(guild)?);
        let nick = nick.map(str::trim).filter(|nick| !nick.is_empty());
        if nick.is_some_and(|nick| nick.chars().count() > 32) {
            return Err(Error::Invalid("Nickname must be 32 characters or fewer."));
        }
        let body = Body::json(&json!({"nick": nick}));
        self.request(Method::Patch, &path, body).await
    }

    pub async fn leave_guild(&self, guild: &str) -> Result<(), Error> {
        let path = format!("users/@me/guilds/{}", id(guild)?);
        self.request(Method::Delete, &path, Body::Empty)
            .await
            .map(drop)
    }

    pub async fn create_guild(&self, name: &str) -> Result<Value, Error> {
        let name = name.trim();
        if !(2..=100).contains(&name.encode_utf16().count()) {
            return Err(Error::Invalid("Enter a server name (2–100 characters)."));
        }
        let data = self.post("guilds", &json!({"name": name})).await?;
        require_id(&data)?;
        Ok(data)
    }
}
