//! Application commands, message components and modals (interaction types 2 to 5).
//! Sends interaction payloads without parsing UI responses.

use super::id;
use crate::error::Error;
use crate::rest::Session;
use aaacord_types::{Component, Post, is_snowflake};
use serde_json::{Map, Value, json};

const UNAVAILABLE: Error = Error::Invalid("This interaction is unavailable.");
const BAD_SELECTION: Error = Error::Invalid("Invalid selection.");

/// Identifies one command from the command index.
#[derive(Clone, Copy, Debug)]
pub struct CommandRef<'a> {
    pub application_id: &'a str,
    pub id: &'a str,
    pub name: &'a str,
    pub kind: i32,
    pub version: &'a str,
}

/// A subcommand group or subcommand on the way to the leaf options.
#[derive(Clone, Copy, Debug)]
pub struct PathOption<'a> {
    pub name: &'a str,
    pub kind: i32,
}

/// One filled-in option.
#[derive(Clone, Debug)]
pub struct CommandValue<'a> {
    pub name: &'a str,
    pub kind: i32,
    pub value: Value,
}

#[derive(Clone, Copy, Debug)]
pub struct Target<'a> {
    pub channel: &'a str,
    pub guild: Option<&'a str>,
}

#[derive(Clone, Debug)]
pub struct ModalSubmit<'a> {
    pub id: &'a str,
    pub application_id: &'a str,
    pub channel_id: &'a str,
    pub guild_id: Option<&'a str>,
    pub custom_id: &'a str,
    /// The filled-in component rows.
    pub components: Vec<Value>,
}

/// A snowflake-shaped nonce for the current time.
pub fn new_interaction_nonce() -> String {
    let ms = (chrono::Utc::now().timestamp_millis() - 1_420_070_400_000).max(0);
    ((ms << 22) + i64::from(rand::random::<u32>() & 0x003F_FFFF)).to_string()
}

fn command_data(
    command: &CommandRef<'_>,
    path: &[PathOption<'_>],
    leaf: Vec<Value>,
) -> Result<Value, Error> {
    let mut data = json!({"id": id(command.id)?, "name": command.name, "type": command.kind, "version": command.version});
    let mut options = leaf;
    for step in path.iter().rev() {
        options = vec![json!({"name": step.name, "type": step.kind, "options": options})];
    }
    if !options.is_empty() {
        data["options"] = options.into();
    }
    Ok(data)
}

fn leaf(values: &[CommandValue<'_>]) -> Vec<Value> {
    values
        .iter()
        .map(|v| json!({"name": v.name, "type": v.kind, "value": v.value}))
        .collect()
}

fn component_values(part: &Component, values: &[&str]) -> Result<(), Error> {
    let distinct = values
        .iter()
        .collect::<std::collections::HashSet<_>>()
        .len()
        == values.len();
    let known = values.iter().all(|v| {
        if part.kind == 3 {
            part.options.iter().any(|o| &*o.value == *v)
        } else {
            is_snowflake(v)
        }
    });
    let count = values.len() as u64;
    if count < u64::from(part.min) || count > u64::from(part.max) || !distinct || !known {
        Err(BAD_SELECTION)
    } else {
        Ok(())
    }
}

impl Session {
    /// `guild: None` is the index for direct messages.
    pub async fn command_index(&self, guild: Option<&str>) -> Result<Value, Error> {
        let path = match guild.filter(|g| !g.is_empty()) {
            Some(guild) => format!("guilds/{}/application-command-index", id(guild)?),
            None => "users/@me/application-command-index".into(),
        };
        self.get(&path).await
    }

    async fn command_interaction(
        &self,
        kind: u8,
        target: Target<'_>,
        command: &CommandRef<'_>,
        data: Value,
        nonce: &str,
    ) -> Result<(), Error> {
        let mut payload = json!({
            "type": kind,
            "application_id": id(command.application_id)?,
            "channel_id": id(target.channel)?,
            "session_id": &*self.gateway_session_id(),
            "nonce": nonce,
            "data": data,
        });
        if let Some(guild) = target.guild.filter(|g| !g.is_empty()) {
            payload["guild_id"] = id(guild)?.into();
        }
        self.post("interactions", &payload).await.map(drop)
    }

    /// Type 2. The result arrives as `INTERACTION_SUCCESS` or `FAILURE` with `nonce`.
    pub async fn run_command(
        &self,
        target: Target<'_>,
        command: &CommandRef<'_>,
        path: &[PathOption<'_>],
        values: &[CommandValue<'_>],
        nonce: &str,
    ) -> Result<(), Error> {
        let data = command_data(command, path, leaf(values))?;
        self.command_interaction(2, target, command, data, nonce)
            .await
    }

    /// Type 4. `focused` is the option being typed, with its partial text.
    pub async fn autocomplete(
        &self,
        target: Target<'_>,
        command: &CommandRef<'_>,
        path: &[PathOption<'_>],
        values: &[CommandValue<'_>],
        focused: &CommandValue<'_>,
        nonce: &str,
    ) -> Result<(), Error> {
        let mut options = leaf(values);
        options.push(json!({"name": focused.name, "type": focused.kind, "value": focused.value, "focused": true}));
        let data = command_data(command, path, options)?;
        self.command_interaction(4, target, command, data, nonce)
            .await
    }

    /// Whether a button or select on `post` can be used now.
    pub fn can_interact(&self, post: &Post, part: &Component) -> bool {
        self.live()
            && !self.gateway_session_id().is_empty()
            && !post.deleted
            && !part.disabled
            && post.application_id.as_deref().is_some_and(is_snowflake)
            && (1..=100).contains(&part.custom_id.encode_utf16().count())
            && (part.kind == 2 && (1..=4).contains(&part.style)
                || part.kind == 3
                || (5..=8).contains(&part.kind))
    }

    /// Type 3: press a button, or submit a select with `values`.
    pub async fn interact(
        &self,
        target: Target<'_>,
        post: &Post,
        part: &Component,
        values: &[&str],
    ) -> Result<(), Error> {
        if !self.can_interact(post, part) {
            return Err(UNAVAILABLE);
        }
        let mut data = Map::new();
        data.insert("component_type".into(), part.kind.into());
        data.insert("custom_id".into(), (*part.custom_id).into());
        if part.kind != 2 {
            component_values(part, values)?;
            data.insert("values".into(), values.into());
        }
        let application = post.application_id.as_deref().ok_or(UNAVAILABLE)?;
        let mut payload = json!({
            "type": 3,
            "application_id": id(application)?,
            "channel_id": id(target.channel)?,
            "message_id": id(&post.id)?,
            "message_flags": post.flags,
            "session_id": &*self.gateway_session_id(),
            "nonce": new_interaction_nonce(),
            "data": data,
        });
        if let Some(guild) = target.guild.filter(|g| !g.is_empty()) {
            payload["guild_id"] = id(guild)?.into();
        }
        self.post("interactions", &payload).await.map(drop)
    }

    /// Type 5.
    pub async fn submit_modal(&self, modal: &ModalSubmit<'_>, nonce: &str) -> Result<(), Error> {
        if !self.live() || self.gateway_session_id().is_empty() {
            return Err(Error::NotConnected);
        }
        let mut payload = json!({
            "type": 5,
            "application_id": id(modal.application_id)?,
            "session_id": &*self.gateway_session_id(),
            "nonce": nonce,
            "data": {"id": id(modal.id)?, "custom_id": modal.custom_id, "components": modal.components},
        });
        if is_snowflake(modal.channel_id) {
            payload["channel_id"] = modal.channel_id.into();
        }
        if let Some(guild) = modal.guild_id.filter(|g| is_snowflake(g)) {
            payload["guild_id"] = guild.into();
        }
        self.post("interactions", &payload).await.map(drop)
    }
}
