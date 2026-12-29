//! Threads and forum posts.

use super::{array, escape, id};
use crate::error::Error;
use crate::rest::Session;
use crate::transport::Method;
use serde_json::{Value, json};

fn name(name: &str) -> Result<&str, Error> {
    let name = name.trim();
    match name.encode_utf16().count() {
        1..=100 => Ok(name),
        _ => Err(Error::Invalid("Enter a thread name up to 100 characters.")),
    }
}

fn archive(minutes: u32) -> Result<u32, Error> {
    if matches!(minutes, 60 | 1440 | 4320 | 10080) {
        Ok(minutes)
    } else {
        Err(Error::Invalid("Choose an auto-archive duration."))
    }
}

impl Session {
    pub async fn create_thread_from_message(
        &self,
        channel: &str,
        message: &str,
        title: &str,
        auto_archive: u32,
    ) -> Result<Value, Error> {
        let (title, minutes) = (name(title)?, archive(auto_archive)?);
        let path = format!(
            "channels/{}/messages/{}/threads",
            id(channel)?,
            id(message)?
        );
        self.post(
            &path,
            &json!({"name": title, "auto_archive_duration": minutes}),
        )
        .await
    }

    /// `kind` is 10 (announcement), 11 (public) or 12 (private).
    pub async fn create_thread(
        &self,
        channel: &str,
        title: &str,
        auto_archive: u32,
        kind: u8,
    ) -> Result<Value, Error> {
        let (title, minutes) = (name(title)?, archive(auto_archive)?);
        if !matches!(kind, 10..=12) {
            return Err(Error::Invalid("Choose a thread type."));
        }
        let path = format!("channels/{}/threads", id(channel)?);
        self.post(
            &path,
            &json!({"name": title, "auto_archive_duration": minutes, "type": kind}),
        )
        .await
    }

    pub async fn create_forum_post(
        &self,
        channel: &str,
        title: &str,
        message: &str,
        auto_archive: u32,
        tags: &[&str],
    ) -> Result<Value, Error> {
        let (title, minutes) = (name(title)?, archive(auto_archive)?);
        if message.trim().is_empty() || message.encode_utf16().count() > 2000 {
            return Err(Error::Invalid(
                "Enter a starter message up to 2,000 characters.",
            ));
        }
        let mut body = json!({"name": title, "auto_archive_duration": minutes, "message": {"content": message}});
        if !tags.is_empty() {
            if tags.len() > 5 {
                return Err(Error::Invalid("Choose up to 5 tags."));
            }
            body["applied_tags"] = tags
                .iter()
                .map(|t| id(t))
                .collect::<Result<Vec<_>, _>>()?
                .into();
        }
        let path = format!("channels/{}/threads", id(channel)?);
        self.post(&path, &body).await
    }

    pub async fn join_thread(&self, thread: &str) -> Result<(), Error> {
        let path = format!("channels/{}/thread-members/@me", id(thread)?);
        self.act(Method::Put, &path).await
    }

    pub async fn leave_thread(&self, thread: &str) -> Result<(), Error> {
        let path = format!("channels/{}/thread-members/@me", id(thread)?);
        self.act(Method::Delete, &path).await
    }

    /// `{threads, members, ...}`.
    pub async fn active_threads(&self, guild: &str) -> Result<Value, Error> {
        let path = format!("guilds/{}/threads/active", id(guild)?);
        self.get(&path).await
    }

    /// `{threads, members, has_more}`.
    pub async fn archived_threads(
        &self,
        channel: &str,
        before: Option<&str>,
        limit: u32,
    ) -> Result<Value, Error> {
        if !(1..=100).contains(&limit) {
            return Err(Error::Invalid("Choose a page size up to 100."));
        }
        let mut path = format!(
            "channels/{}/threads/archived/public?limit={limit}",
            id(channel)?
        );
        if let Some(before) = before.filter(|b| !b.is_empty()) {
            path += "&before=";
            path += &escape(before);
        }
        self.get(&path).await
    }

    pub async fn thread_members(&self, thread: &str) -> Result<Vec<Value>, Error> {
        let path = format!("channels/{}/thread-members?limit=100", id(thread)?);
        match self.get(&path).await? {
            Value::Null | Value::Object(_) => Ok(Vec::new()),
            rows => array(rows),
        }
    }
}
