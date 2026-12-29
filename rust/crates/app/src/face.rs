//! Which account and server picture to draw: an address on Discord's CDN, built from ids
//! and hashes for Discord's CDN. Anything that is not a plain
//! id and hash gives no picture, and the caller draws an initial instead.
//!
//! The address goes to [`media::get`](crate::media::get), which fetches it once for every
//! view while small pictures are allowed and the window is signed in.

use crate::media::{self, Source};
use aaacord_content::emoji::custom_url;
use aaacord_types::{CustomEmoji, Member};
use gpui::{App, RenderImage, SharedString};
use std::sync::Arc;

fn id(text: &str) -> bool {
    (1..=20).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

fn hash(text: &str) -> bool {
    (1..=128).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

/// The picture of an account, without a size.
pub fn account(user: &str, avatar: &str) -> Option<SharedString> {
    (id(user) && hash(avatar)).then(|| format!("avatars/{user}/{avatar}").into())
}

/// The picture a member chose for one server, or else that of the account.
pub fn member(guild: Option<&str>, member: &Member) -> Option<SharedString> {
    guild
        .and_then(|guild| in_server(guild, &member.id, &member.guild_avatar))
        .or_else(|| account(&member.id, &member.avatar))
}

pub fn in_server(guild: &str, user: &str, avatar: &str) -> Option<SharedString> {
    (id(guild) && id(user) && hash(avatar))
        .then(|| format!("guilds/{guild}/users/{user}/avatars/{avatar}").into())
}

pub fn server(guild: &str, icon: &str) -> Option<SharedString> {
    (id(guild) && hash(icon)).then(|| format!("icons/{guild}/{icon}").into())
}

fn named(text: &str) -> bool {
    (1..=128).contains(&text.len())
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
}

/// The picture of a profile badge.
pub fn badge(icon: &str) -> Option<Source> {
    named(icon)
        .then(|| Source::Icon(format!("https://cdn.discordapp.com/badge-icons/{icon}.png").into()))
}

/// The picture beside a server tag.
pub fn tag_badge(guild: &str, badge: &str) -> Option<Source> {
    (id(guild) && named(badge)).then(|| {
        let address = format!("https://cdn.discordapp.com/guild-tag-badges/{guild}/{badge}.png");
        Source::Icon(address.into())
    })
}

/// What [`media::get`](crate::media::get) loads for a face drawn `edge` logical pixels wide.
pub fn source(face: &str, edge: f32) -> Source {
    let pixels = if edge > 32. { 128 } else { 64 };
    Source::Icon(format!("https://cdn.discordapp.com/{face}.png?size={pixels}").into())
}

/// The picture of a face from [`account`], [`member`] or [`server`], once it has loaded.
pub fn picture(face: Option<&SharedString>, edge: f32, cx: &mut App) -> Option<Arc<RenderImage>> {
    media::get(&source(face?, edge), cx)
}

/// A server's own emoji.
pub fn emoji(emoji: &CustomEmoji) -> Option<Source> {
    id(&emoji.id).then(|| Source::Icon(custom_url(emoji, 64).into()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_plain_ids_and_hashes_make_an_address() {
        assert_eq!(account("12", "a_9f").as_deref(), Some("avatars/12/a_9f"));
        for (user, avatar) in [
            ("", "ab"),
            ("12", ""),
            ("1/2", "ab"),
            ("12", "../x"),
            ("12", "a?b"),
        ] {
            assert_eq!(account(user, avatar), None);
        }
        assert_eq!(server("7", "ff").as_deref(), Some("icons/7/ff"));
        assert_eq!(server("dm", "ff"), None);
        let mut person = Member {
            id: "12".into(),
            avatar: "aa".into(),
            guild_avatar: "bb".into(),
            ..Default::default()
        };
        assert_eq!(
            member(Some("7"), &person).as_deref(),
            Some("guilds/7/users/12/avatars/bb")
        );
        assert_eq!(member(None, &person).as_deref(), Some("avatars/12/aa"));
        person.guild_avatar = "".into();
        assert_eq!(member(Some("7"), &person).as_deref(), Some("avatars/12/aa"));
    }
}
