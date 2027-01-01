//! REST action methods for history paging, search, pins, bookmarks, friends, profiles,
//! forums/threads, slash commands, GIF/sticker catalogs, and server management.
//!
//! Every method delegates to `aaacord_net::rest::Session` and stops the session immediately
//! on [`Error::SessionRejected`].

use aaacord_content::parse::parse_post;
use aaacord_directory::UserCache;
use aaacord_directory::relationships::{parse_relationship, parse_user};
use aaacord_directory::threads::{ThreadMember, parse_thread, parse_thread_member};
use aaacord_net::api::{
    CommandRef, CommandValue, FrecencySettings, HISTORY_PAGE_SIZE, InviteInfo, Mention,
    ModalSubmit, PathOption, PinsPage, Target,
};
use aaacord_net::error::Error;
use aaacord_net::rest::Session;
use aaacord_state::Layout;
use aaacord_state::settings::SavedMessage;
use aaacord_state::workspace::Room;
use aaacord_types::{Channel, Component, Id, Post, Relationship, User};
use serde_json::Value;
use std::sync::Arc;

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedSearchHit {
    pub channel_id: Id,
    pub post: Post,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ParsedMention {
    pub channel_id: Id,
    pub guild_id: Id,
    pub post: Post,
}

#[derive(Clone, Debug, PartialEq)]
pub struct HistoryResult {
    pub loaded: usize,
    pub end_reached: bool,
}

/// Checks for session rejection and closes the session immediately if triggered.
fn guard_rejection<T>(session: &Session, result: Result<T, Error>) -> Result<T, Error> {
    if let Err(Error::SessionRejected(_)) = &result {
        session.close();
    }
    result
}

/// Loads one page of message history (newest or older than the oldest loaded post)
/// and merges it into `room` using `snapshot` and `deleted_while_loading`.
pub async fn load_history(
    session: &Session,
    room: &mut Room,
    older: bool,
) -> Result<HistoryResult, Error> {
    if !room.channel.access.history {
        return Err(Error::Invalid(
            "You don't have permission to read this channel's history.",
        ));
    }
    if room.loading {
        return Err(Error::Invalid("History is already loading."));
    }
    let before = if older {
        room.messages.first().map(|p| p.id.clone())
    } else {
        None
    };
    let snapshot: Vec<Arc<Post>> = room.messages.clone();
    room.loading = true;
    let raw = session.history(&room.channel.id, before.as_deref()).await;
    let raw = match guard_rejection(session, raw) {
        Ok(items) => items,
        Err(err) => {
            room.deleted_while_loading = None;
            room.loading = false;
            return Err(err);
        }
    };
    let end_reached = raw.len() < HISTORY_PAGE_SIZE;
    let mut parsed: Vec<Post> = raw.iter().filter_map(|v| parse_post(v).ok()).collect();
    // REST returns newest first; Room::merge_history expects oldest first.
    parsed.reverse();
    let count_before = room.messages.len();
    room.merge_history(parsed, &snapshot, older);
    room.deleted_while_loading = None;
    room.loading = false;
    room.loaded = true;
    room.history_end = end_reached || (older && room.messages.len() == count_before);
    Ok(HistoryResult {
        loaded: raw.len(),
        end_reached: room.history_end,
    })
}

pub const MESSAGE_GONE: &str = "Message not found. It may have been deleted.";

/// Loads messages around a jumped-to message id and replaces the room's view.
pub async fn load_around(
    session: &Session,
    room: &mut Room,
    message_id: &str,
) -> Result<usize, Error> {
    let snapshot: Vec<Arc<Post>> = room.messages.clone();
    room.loading = true;
    let raw = guard_rejection(session, session.around(&room.channel.id, message_id).await);
    let raw = match raw {
        Ok(items) => items,
        Err(err) => {
            room.deleted_while_loading = None;
            room.loading = false;
            return Err(err);
        }
    };
    let mut parsed: Vec<Post> = raw.iter().filter_map(|v| parse_post(v).ok()).collect();
    parsed.reverse();
    if !parsed.iter().any(|post| &*post.id == message_id) {
        // What was on screen stays there.
        room.deleted_while_loading = None;
        room.loading = false;
        return Err(Error::Invalid(MESSAGE_GONE));
    }
    room.merge_history(parsed, &snapshot, false);
    room.deleted_while_loading = None;
    room.loading = false;
    room.loaded = true;
    room.history_end = false;
    room.at_latest = false;
    Ok(raw.len())
}

/// Guild message search, parsed into [`Post`] hits.
pub async fn search_messages(
    session: &Session,
    guild_id: &str,
    query: &str,
    offset: u32,
) -> Result<Vec<ParsedSearchHit>, Error> {
    let hits = guard_rejection(session, session.search(guild_id, query, offset).await)?;
    Ok(hits
        .into_iter()
        .filter_map(|hit| {
            Some(ParsedSearchHit {
                channel_id: hit.channel,
                post: parse_post(&hit.message).ok()?,
            })
        })
        .collect())
}

/// Mentions feed parsed for the Notifications panel.
pub async fn load_mentions(session: &Session) -> Result<Vec<ParsedMention>, Error> {
    let rows: Vec<Mention> = guard_rejection(session, session.mentions().await)?;
    Ok(rows
        .into_iter()
        .filter_map(|m| {
            Some(ParsedMention {
                channel_id: m.channel,
                guild_id: m.guild,
                post: parse_post(&m.message).ok()?,
            })
        })
        .collect())
}

// Pins & local bookmarks.

pub async fn load_pins(
    session: &Session,
    channel_id: &str,
    before: Option<&str>,
) -> Result<PinsPage, Error> {
    guard_rejection(session, session.pins(channel_id, before).await)
}

pub async fn set_pin(
    session: &Session,
    channel_id: &str,
    message_id: &str,
    pin: bool,
) -> Result<(), Error> {
    guard_rejection(session, session.pin(channel_id, message_id, pin).await)
}

/// Adds or removes a local bookmark in `layout.bookmarks`. Returns `true` if now bookmarked.
pub fn toggle_bookmark(layout: &mut Layout, channel_id: &str, message_id: &str) -> bool {
    if let Some(index) = layout
        .bookmarks
        .iter()
        .position(|b| &*b.channel == channel_id && &*b.message == message_id)
    {
        layout.bookmarks.remove(index);
        false
    } else {
        layout
            .bookmarks
            .insert(0, SavedMessage::new(channel_id, message_id));
        true
    }
}

pub fn bookmarks(layout: &Layout) -> &[SavedMessage] {
    &layout.bookmarks
}

// Friends & relationships.

pub async fn load_friends(
    session: &Session,
    users: &UserCache,
) -> Result<Vec<Relationship>, Error> {
    let rows = guard_rejection(session, session.relationships().await)?;
    Ok(rows
        .iter()
        .filter_map(|v| parse_relationship(v, users))
        .collect())
}

pub async fn add_friend(
    session: &Session,
    username: &str,
    discriminator: Option<&str>,
    note: Option<&str>,
) -> Result<(), Error> {
    guard_rejection(
        session,
        session.add_friend(username, discriminator, note).await,
    )
}

pub async fn accept_friend(session: &Session, user_id: &str) -> Result<(), Error> {
    guard_rejection(session, session.accept_friend(user_id).await)
}

pub async fn block_user(session: &Session, user_id: &str) -> Result<(), Error> {
    guard_rejection(session, session.block_user(user_id).await)
}

/// Ignores an incoming friend request, cancels an outgoing request, removes a friend, or unblocks.
pub async fn remove_relationship(session: &Session, user_id: &str) -> Result<(), Error> {
    guard_rejection(session, session.remove_relationship(user_id).await)
}

pub async fn ignore_friend_request(session: &Session, user_id: &str) -> Result<(), Error> {
    remove_relationship(session, user_id).await
}

pub async fn remove_friend(session: &Session, user_id: &str) -> Result<(), Error> {
    remove_relationship(session, user_id).await
}

pub async fn create_dm(session: &Session, user_id: &str) -> Result<Value, Error> {
    guard_rejection(session, session.create_dm(user_id).await)
}

// Profiles.

pub async fn load_user(session: &Session, user_id: &str) -> Result<User, Error> {
    let value = guard_rejection(session, session.user(user_id).await)?;
    Ok(parse_user(&value))
}

pub async fn load_profile(
    session: &Session,
    user_id: &str,
    guild_id: Option<&str>,
) -> Result<Value, Error> {
    guard_rejection(session, session.profile(user_id, guild_id).await)
}

// Threads and forums.

pub async fn load_active_threads(session: &Session, guild_id: &str) -> Result<Vec<Channel>, Error> {
    let value = guard_rejection(session, session.active_threads(guild_id).await)?;
    let rows = value
        .get("threads")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    Ok(rows
        .iter()
        .filter_map(|v| parse_thread(v, guild_id, None))
        .collect())
}

pub async fn load_archived_threads(
    session: &Session,
    channel_id: &str,
    guild_id: &str,
    before: Option<&str>,
    limit: u32,
) -> Result<(Vec<Channel>, bool), Error> {
    let value = guard_rejection(
        session,
        session.archived_threads(channel_id, before, limit).await,
    )?;
    let rows = value
        .get("threads")
        .and_then(Value::as_array)
        .map_or(&[][..], Vec::as_slice);
    let has_more = value
        .get("has_more")
        .and_then(Value::as_bool)
        .unwrap_or(false);
    Ok((
        rows.iter()
            .filter_map(|v| parse_thread(v, guild_id, None))
            .collect(),
        has_more,
    ))
}

pub async fn load_thread_members(
    session: &Session,
    thread_id: &str,
) -> Result<Vec<ThreadMember>, Error> {
    let rows = guard_rejection(session, session.thread_members(thread_id).await)?;
    Ok(rows.iter().map(parse_thread_member).collect())
}

pub async fn create_thread(
    session: &Session,
    channel_id: &str,
    guild_id: &str,
    title: &str,
    auto_archive: u32,
    kind: u8,
) -> Result<Option<Channel>, Error> {
    let value = guard_rejection(
        session,
        session
            .create_thread(channel_id, title, auto_archive, kind)
            .await,
    )?;
    Ok(parse_thread(&value, guild_id, None))
}

pub async fn create_thread_from_message(
    session: &Session,
    channel_id: &str,
    guild_id: &str,
    message_id: &str,
    title: &str,
    auto_archive: u32,
) -> Result<Option<Channel>, Error> {
    let value = guard_rejection(
        session,
        session
            .create_thread_from_message(channel_id, message_id, title, auto_archive)
            .await,
    )?;
    Ok(parse_thread(&value, guild_id, None))
}

pub async fn create_forum_post(
    session: &Session,
    channel_id: &str,
    guild_id: &str,
    title: &str,
    message: &str,
    auto_archive: u32,
    tags: &[&str],
) -> Result<Option<Channel>, Error> {
    let value = guard_rejection(
        session,
        session
            .create_forum_post(channel_id, title, message, auto_archive, tags)
            .await,
    )?;
    Ok(parse_thread(&value, guild_id, None))
}

pub async fn join_thread(session: &Session, thread_id: &str) -> Result<(), Error> {
    guard_rejection(session, session.join_thread(thread_id).await)
}

pub async fn leave_thread(session: &Session, thread_id: &str) -> Result<(), Error> {
    guard_rejection(session, session.leave_thread(thread_id).await)
}

// Slash commands & interactions.

pub async fn load_command_index(session: &Session, guild_id: Option<&str>) -> Result<Value, Error> {
    guard_rejection(session, session.command_index(guild_id).await)
}

pub async fn autocomplete_command(
    session: &Session,
    target: Target<'_>,
    command: &CommandRef<'_>,
    path: &[PathOption<'_>],
    values: &[CommandValue<'_>],
    focused: &CommandValue<'_>,
    nonce: &str,
) -> Result<(), Error> {
    guard_rejection(
        session,
        session
            .autocomplete(target, command, path, values, focused, nonce)
            .await,
    )
}

pub async fn run_command(
    session: &Session,
    target: Target<'_>,
    command: &CommandRef<'_>,
    path: &[PathOption<'_>],
    values: &[CommandValue<'_>],
    nonce: &str,
) -> Result<(), Error> {
    guard_rejection(
        session,
        session
            .run_command(target, command, path, values, nonce)
            .await,
    )
}

pub async fn submit_modal(
    session: &Session,
    modal: &ModalSubmit<'_>,
    nonce: &str,
) -> Result<(), Error> {
    guard_rejection(session, session.submit_modal(modal, nonce).await)
}

pub async fn interact_component(
    session: &Session,
    target: Target<'_>,
    post: &Post,
    part: &Component,
    values: &[&str],
) -> Result<(), Error> {
    guard_rejection(session, session.interact(target, post, part, values).await)
}

// GIF & sticker catalog + favorites.

pub async fn load_sticker_packs(session: &Session) -> Result<Value, Error> {
    guard_rejection(session, session.sticker_packs().await)
}

pub async fn load_guild_stickers(session: &Session, guild_id: &str) -> Result<Value, Error> {
    guard_rejection(session, session.guild_stickers(guild_id).await)
}

pub async fn search_gifs(session: &Session, query: &str, limit: u32) -> Result<Value, Error> {
    guard_rejection(session, session.gif_search(query, limit).await)
}

pub async fn trending_gifs(session: &Session, limit: u32) -> Result<Value, Error> {
    guard_rejection(session, session.gif_trending(limit).await)
}

pub async fn load_frecency_settings(session: &Session) -> Result<FrecencySettings, Error> {
    guard_rejection(session, session.frecency_settings().await)
}

// Server join, create, leave & invites.

pub async fn preview_invite(session: &Session, input: &str) -> Result<InviteInfo, Error> {
    guard_rejection(session, session.invite(input).await)
}

pub async fn accept_invite(session: &Session, input: &str) -> Result<InviteInfo, Error> {
    guard_rejection(session, session.accept_invite(input).await)
}

pub async fn create_invite(session: &Session, channel_id: &str) -> Result<String, Error> {
    guard_rejection(session, session.create_invite(channel_id).await)
}

pub async fn revoke_invite(session: &Session, code: &str) -> Result<(), Error> {
    guard_rejection(session, session.revoke_invite(code).await)
}

pub async fn create_server(session: &Session, name: &str) -> Result<Value, Error> {
    guard_rejection(session, session.create_guild(name).await)
}

pub async fn leave_server(session: &Session, guild_id: &str) -> Result<(), Error> {
    guard_rejection(session, session.leave_guild(guild_id).await)
}

/// Changes your own nickname in a server; `None` clears it. Answers with the member.
pub async fn set_nickname(
    session: &Session,
    guild_id: &str,
    nick: Option<&str>,
) -> Result<Value, Error> {
    guard_rejection(session, session.set_nickname(guild_id, nick).await)
}
