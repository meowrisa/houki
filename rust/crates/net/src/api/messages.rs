//! History, sending, editing, reactions, pins, search and mentions.
//! Permission checks belong to the caller, which knows the room.

use super::{Upload, array, escape, id};
use crate::error::{Error, Uncertain};
use crate::rest::Session;
use crate::transport::{Body, Method, Part};
use aaacord_types::json::Json;
use aaacord_types::{Id, is_snowflake};
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde_json::{Value, json};
use zeroize::Zeroizing;

pub const HISTORY_PAGE_SIZE: usize = 60;
/// The most channels [`Session::mark_read`] takes at once.
pub const MAX_READS: usize = 100;
const SILENT: u64 = 1 << 12;
const VOICE_MESSAGE: u64 = 1 << 13;
const BAD_LENGTH: Error = Error::Invalid("Enter a message up to 2,000 characters.");

/// A new 24-character send nonce.
pub fn new_nonce() -> String {
    let mut nonce = uuid::Uuid::new_v4().simple().to_string();
    nonce.truncate(24);
    nonce
}

/// One message to send. A retry must reuse the draft so Discord can deduplicate it by
/// `nonce`; a changed draft needs a new one.
#[derive(Clone, Debug)]
pub struct Draft {
    pub content: String,
    pub reply_to: Option<Id>,
    pub uploads: Vec<Upload>,
    /// A Discord sticker. Custom local stickers are sent as uploads instead.
    pub sticker: Option<Id>,
    /// Suppress notifications.
    pub silent: bool,
    pub nonce: String,
}

impl Draft {
    pub fn new(content: impl Into<String>) -> Self {
        Self {
            content: content.into(),
            reply_to: None,
            uploads: Vec::new(),
            sticker: None,
            silent: false,
            nonce: new_nonce(),
        }
    }
}

/// `replied_user` is always false, and only the mention kinds present in the text may ping.
pub fn allowed_mentions(text: &str) -> Value {
    let mut parse = Vec::new();
    if text
        .match_indices("<@")
        .any(|(at, _)| text.as_bytes().get(at + 2) != Some(&b'&'))
    {
        parse.push("users");
    }
    if text.contains("<@&") {
        parse.push("roles");
    }
    if text.contains("@here") || text.contains("@everyone") {
        parse.push("everyone");
    }
    json!({"parse": parse, "replied_user": false})
}

/// UTF-16 length, as the C# client counts it.
fn length(text: &str) -> usize {
    text.encode_utf16().count()
}

#[derive(Debug)]
pub struct PinsPage {
    /// `{pinned_at, message}` entries.
    pub items: Vec<Value>,
    /// Cursor for the next page, if there is one.
    pub before: Option<String>,
}

#[derive(Debug)]
pub struct Mention {
    pub channel: Id,
    /// Empty for direct messages.
    pub guild: Id,
    pub message: Value,
}

#[derive(Debug)]
pub struct SearchHit {
    pub channel: Id,
    pub message: Value,
}

impl Session {
    pub async fn history(&self, channel: &str, before: Option<&str>) -> Result<Vec<Value>, Error> {
        let mut path = format!(
            "channels/{}/messages?limit={HISTORY_PAGE_SIZE}",
            id(channel)?
        );
        if let Some(before) = before {
            path += "&before=";
            path += id(before)?;
        }
        array(self.get(&path).await?)
    }

    /// The 50 messages around one message.
    pub async fn around(&self, channel: &str, message: &str) -> Result<Vec<Value>, Error> {
        let path = format!(
            "channels/{}/messages?around={}&limit=50",
            id(channel)?,
            id(message)?
        );
        array(self.get(&path).await?)
    }

    pub async fn unread_messages(
        &self,
        channel: &str,
        after: Option<&str>,
    ) -> Result<Vec<Value>, Error> {
        let mut path = format!("channels/{}/messages?limit=50", id(channel)?);
        if let Some(after) = after.filter(|a| !a.is_empty()) {
            path += "&after=";
            path += id(after)?;
        }
        array(self.get(&path).await?)
    }

    /// Sends once. `guild` is only used to complete a reply reference.
    pub async fn send(
        &self,
        channel: &str,
        guild: Option<&str>,
        draft: &Draft,
    ) -> Result<Value, Error> {
        let channel = id(channel)?;
        let files = &draft.uploads;
        if draft.sticker.is_some() && !files.is_empty() {
            return Err(Error::Invalid("Send stickers separately from attachments."));
        }
        if length(&draft.content) > 2000
            || draft.content.trim().is_empty() && files.is_empty() && draft.sticker.is_none()
        {
            return Err(Error::Invalid(
                "Enter a message up to 2,000 characters or attach a file.",
            ));
        }
        if draft.nonce.is_empty() || draft.nonce.len() > 25 {
            return Err(Error::Invalid("Invalid message nonce."));
        }
        Upload::validate(files)?;
        let memo = files.iter().find_map(|f| f.memo.as_ref());
        if memo.is_some() && (files.len() != 1 || !draft.content.is_empty()) {
            return Err(Error::Invalid("Voice messages must be sent alone."));
        }
        let mut body = json!({
            "content": draft.content,
            "allowed_mentions": allowed_mentions(&draft.content),
            "enforce_nonce": true,
            "nonce": draft.nonce,
        });
        if let Some(reply) = &draft.reply_to {
            let mut reference = json!({"message_id": id(reply)?, "channel_id": channel, "fail_if_not_exists": false});
            if let Some(guild) = guild.filter(|g| is_snowflake(g)) {
                reference["guild_id"] = guild.into();
            }
            body["message_reference"] = reference;
        }
        if let Some(sticker) = &draft.sticker {
            body["sticker_ids"] = json!([id(sticker)?]);
        }
        if draft.silent {
            body["flags"] = SILENT.into();
        }
        let path = format!("channels/{channel}/messages");
        if files.is_empty() {
            return self.post(&path, &body).await;
        }
        body["attachments"] = files
            .iter()
            .enumerate()
            .map(|(i, f)| json!({"id": i, "filename": f.name(), "description": f.description}))
            .collect();
        if let Some(memo) = memo {
            if let Some(map) = body.as_object_mut() {
                map.remove("content");
            }
            body["flags"] = (if draft.silent { SILENT } else { 0 } | VOICE_MESSAGE).into();
            body["attachments"] = json!([{"id": 0, "filename": files[0].name(), "duration_secs": memo.seconds, "waveform": STANDARD.encode(&memo.waveform)}]);
        }
        let mut parts = vec![Part {
            name: "payload_json".into(),
            file_name: None,
            content_type: "application/json; charset=utf-8",
            data: body.to_string().into_bytes(),
        }];
        for (i, file) in files.iter().enumerate() {
            parts.push(Part {
                name: format!("files[{i}]"),
                // Keep a name from breaking out of the header.
                file_name: Some(
                    file.name()
                        .replace(|c: char| c == '"' || c.is_control(), "_"),
                ),
                content_type: if file.memo.is_some() {
                    "audio/ogg"
                } else {
                    "application/octet-stream"
                },
                data: file.read().await?,
            });
        }
        self.request(Method::Post, &path, Body::Multipart(parts))
            .await
    }

    pub async fn edit(&self, channel: &str, message: &str, text: &str) -> Result<Value, Error> {
        if length(text) > 2000 || text.trim().is_empty() {
            return Err(BAD_LENGTH);
        }
        let path = format!("channels/{}/messages/{}", id(channel)?, id(message)?);
        let body = Body::Json(Zeroizing::new(
            json!({"content": text, "allowed_mentions": allowed_mentions(text)})
                .to_string()
                .into_bytes(),
        ));
        self.request(Method::Patch, &path, body).await
    }

    pub async fn delete(&self, channel: &str, message: &str) -> Result<(), Error> {
        let path = format!("channels/{}/messages/{}", id(channel)?, id(message)?);
        self.act(Method::Delete, &path).await
    }

    /// `emoji` is [`aaacord_types::Reaction::api_name`], not yet percent-encoded.
    pub async fn react(
        &self,
        channel: &str,
        message: &str,
        emoji: &str,
        add: bool,
    ) -> Result<(), Error> {
        if emoji.is_empty() || emoji.len() > 128 {
            return Err(Error::Invalid("Unknown emoji."));
        }
        let path = format!(
            "channels/{}/messages/{}/reactions/{}/@me",
            id(channel)?,
            id(message)?,
            escape(emoji)
        );
        self.act(if add { Method::Put } else { Method::Delete }, &path)
            .await
    }

    /// Callers throttle this to once per 9 s and keep it off by default.
    pub async fn typing(&self, channel: &str) -> Result<(), Error> {
        let path = format!("channels/{}/typing", id(channel)?);
        self.act(Method::Post, &path).await
    }

    /// Tells Discord each channel has been read up to its message, for at most
    /// [`MAX_READS`] channels. Callers space these out.
    pub async fn mark_read(&self, reads: &[(Id, Id)]) -> Result<(), Error> {
        for (channel, message) in reads {
            id(channel)?;
            id(message)?;
        }
        match reads {
            [] => Ok(()),
            [(channel, message)] => {
                let path = format!("channels/{channel}/messages/{message}/ack");
                self.post(&path, &json!({ "token": null })).await.map(drop)
            }
            _ if reads.len() > MAX_READS => Err(Error::Invalid("Too many channels at once.")),
            _ => {
                let states: Vec<Value> = reads
                    .iter()
                    .map(|(channel, message)| {
                        json!({"channel_id": &**channel, "message_id": &**message,
                               "read_state_type": 0})
                    })
                    .collect();
                let body = json!({ "read_states": states });
                self.post("read-states/ack-bulk", &body).await.map(drop)
            }
        }
    }

    pub async fn pin(&self, channel: &str, message: &str, pin: bool) -> Result<(), Error> {
        let path = format!("channels/{}/messages/pins/{}", id(channel)?, id(message)?);
        self.act(if pin { Method::Put } else { Method::Delete }, &path)
            .await
    }

    pub async fn pins(&self, channel: &str, before: Option<&str>) -> Result<PinsPage, Error> {
        let mut path = format!("channels/{}/messages/pins?limit=50", id(channel)?);
        if let Some(before) = before.filter(|b| !b.is_empty()) {
            path += "&before=";
            path += &escape(before);
        }
        let page = self.get(&path).await?;
        let items = page.list("items").to_vec();
        let before = page
            .flag("has_more")
            .then(|| {
                items
                    .last()
                    .and_then(|i| i.get("pinned_at")?.as_str().map(str::to_owned))
            })
            .flatten();
        Ok(PinsPage { items, before })
    }

    pub async fn mentions(&self) -> Result<Vec<Mention>, Error> {
        let mut rows = self
            .get("users/@me/mentions?limit=25&roles=true&everyone=true")
            .await?;
        if rows.is_object() {
            rows = rows.get_mut("items").map(Value::take).unwrap_or_default();
        }
        let Value::Array(rows) = rows else {
            return Ok(Vec::new());
        };
        Ok(rows
            .into_iter()
            .filter_map(|mut item| {
                let nested = item.field("message").is_object();
                let pick = |key: &str| {
                    Some(item.str_(key))
                        .filter(|v| !v.is_empty())
                        .unwrap_or_else(|| {
                            if nested {
                                item.field("message").str_(key)
                            } else {
                                ""
                            }
                        })
                };
                let (channel, guild): (Id, Id) =
                    (pick("channel_id").into(), pick("guild_id").into());
                let message = if nested {
                    item.get_mut("message")?.take()
                } else {
                    item
                };
                (message.is_object() && is_snowflake(&channel)).then_some(Mention {
                    channel,
                    guild,
                    message,
                })
            })
            .collect())
    }

    /// Guild message search, 25 results a page.
    pub async fn search(
        &self,
        guild: &str,
        query: &str,
        offset: u32,
    ) -> Result<Vec<SearchHit>, Error> {
        if query.is_empty() || length(query) > 1024 || offset > 9975 {
            return Err(Error::Invalid(
                "Choose a shorter search or narrow your query.",
            ));
        }
        let path = format!(
            "guilds/{}/messages/search?content={}&offset={offset}&limit=25",
            id(guild)?,
            escape(query)
        );
        let mut page = self.get(&path).await?;
        if page.field("retry_after").is_number() {
            return Err(Error::Invalid(
                "Discord is indexing this server. Try again later.",
            ));
        }
        let Some(Value::Array(groups)) = page.get_mut("messages").map(Value::take) else {
            return Ok(Vec::new());
        };
        let mut hits = Vec::new();
        for group in groups {
            for message in array(group)? {
                let channel = message.str_("channel_id");
                if !is_snowflake(channel) {
                    return Err(Error::Uncertain(Uncertain::BadResponse));
                }
                hits.push(SearchHit {
                    channel: channel.into(),
                    message,
                });
            }
        }
        Ok(hits)
    }
}
