//! Which links are safe to open or load, and what Discord links and invites name.

mod gifs;

pub use gifs::*;
pub use url::Url;

use crate::text::{starts_with_ignore_ascii_case, utf16_len};
use aaacord_types::{Id, is_snowflake};

fn parse_web(value: &str) -> Option<Url> {
    if value.chars().any(char::is_control)
        || !(starts_with_ignore_ascii_case(value, "http://")
            || starts_with_ignore_ascii_case(value, "https://"))
    {
        return None;
    }
    let url = Url::parse(value).ok()?;
    let anonymous = url.username().is_empty() && url.password().is_none();
    (anonymous && url.host_str().is_some_and(|host| !host.is_empty())).then_some(url)
}

/// An `http` or `https` link without credentials, fit to show as clickable.
pub fn web_link(value: &str) -> Option<Url> {
    (value.len() <= 8192).then(|| parse_web(value)).flatten()
}

/// The stricter, shorter form required of saved and fetched media addresses.
pub fn safe_remote_url(value: &str) -> Option<Url> {
    let value = value.trim();
    (utf16_len(value) <= 2048)
        .then(|| parse_web(value))
        .flatten()
}

fn plain_https(url: &Url) -> bool {
    url.scheme() == "https"
        && url.port().is_none()
        && url.username().is_empty()
        && url.password().is_none()
}

/// An `https` address on a named host, not a bare address or a name of this network.
pub fn is_public_https(url: &Url) -> bool {
    let named = matches!(url.host(), Some(url::Host::Domain(name))
        if name.contains('.') && !name.ends_with(".local") && !name.ends_with(".localhost"));
    plain_https(url) && named
}

/// Discord's own media hosts, plus Spotify cover art.
pub fn is_cdn(url: &Url) -> bool {
    if !plain_https(url) {
        return false;
    }
    let (host, path) = (url.host_str().unwrap_or(""), url.path());
    if host == "i.scdn.co" {
        return path.starts_with("/image/");
    }
    if host.starts_with("images-ext-") && host.ends_with(".discordapp.net") {
        return path.starts_with("/external/");
    }
    if !matches!(host, "cdn.discordapp.com" | "media.discordapp.net") {
        return false;
    }
    const PATHS: [&str; 12] = [
        "/attachments/",
        "/avatars/",
        "/banners/",
        "/icons/",
        "/role-icons/",
        "/emojis/",
        "/stickers/",
        "/app-assets/",
        "/app-icons/",
        "/badge-icons/",
        "/guild-tag-badges/",
        "/guilds/",
    ];
    PATHS.iter().any(|prefix| path.starts_with(prefix))
        || host == "media.discordapp.net" && path.starts_with("/external/")
}

/// [`is_cdn`] plus the Tenor and Giphy media hosts that embeds may play from.
pub fn is_embed_media(url: &Url) -> bool {
    if is_cdn(url) {
        return true;
    }
    if !plain_https(url) {
        return false;
    }
    let host = url.host_str().unwrap_or("");
    let tenor = host == "c.tenor.com" || host.starts_with("media") && host.ends_with(".tenor.com");
    tenor
        || matches!(
            host,
            "media.giphy.com"
                | "i.giphy.com"
                | "media0.giphy.com"
                | "media1.giphy.com"
                | "media2.giphy.com"
                | "media3.giphy.com"
                | "media4.giphy.com"
        )
}

/// Removes sentence punctuation and unbalanced closing brackets from a bare link.
pub fn trim_url(url: &str) -> &str {
    let mut url = url.trim_end_matches(['.', ',', ';', ':', '!', '?']);
    for (open, close) in [('(', ')'), ('[', ']')] {
        if !url.ends_with(close) {
            continue;
        }
        let opened = url.matches(open).count();
        let mut closed = url.matches(close).count();
        while closed > opened && url.ends_with(close) {
            url = &url[..url.len() - 1];
            closed -= 1;
        }
    }
    url
}

/// A link to a channel or message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DiscordLink {
    /// `None` for `@me`, a direct message.
    pub guild_id: Option<Id>,
    pub channel_id: Id,
    pub message_id: Option<Id>,
}

impl DiscordLink {
    /// Whether the guild segment agrees with a known room.
    pub fn matches_room(&self, dm: bool, guild_id: Option<&str>) -> bool {
        if dm {
            self.guild_id.is_none()
        } else {
            guild_id.is_some() && self.guild_id.as_deref() == guild_id
        }
    }
}

/// Reads `https://discord.com/channels/<guild|@me>/<channel>[/<message>]`.
pub fn discord_link(url: &Url) -> Option<DiscordLink> {
    let host = url.host_str()?;
    if !plain_https(url)
        || !matches!(
            host,
            "discord.com" | "canary.discord.com" | "ptb.discord.com" | "discordapp.com"
        )
    {
        return None;
    }
    let parts: Vec<&str> = url.path().trim_end_matches('/').split('/').collect();
    let (guild, channel, message) = match parts[..] {
        [_, "channels", guild, channel] => (guild, channel, None),
        [_, "channels", guild, channel, message] => (guild, channel, Some(message)),
        _ => return None,
    };
    if !is_snowflake(channel)
        || message.is_some_and(|id| !is_snowflake(id))
        || !(guild == "@me" || is_snowflake(guild))
    {
        return None;
    }
    Some(DiscordLink {
        guild_id: (guild != "@me").then(|| guild.into()),
        channel_id: channel.into(),
        message_id: message.map(Into::into),
    })
}

/// The address to copy for a channel or message.
pub fn channel_link(guild_id: Option<&str>, channel_id: &str, message_id: Option<&str>) -> String {
    let guild = guild_id.filter(|id| !id.is_empty()).unwrap_or("@me");
    let mut link = format!("https://discord.com/channels/{guild}/{channel_id}");
    if let Some(message) = message_id {
        link.push('/');
        link.push_str(message);
    }
    link
}

/// The code in an invite link, or a bare code.
pub fn invite_code(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() || utf16_len(text) > 300 {
        return None;
    }
    const BARE_LINKS: [&str; 6] = [
        "discord.gg/",
        "www.discord.gg/",
        "discord.com/invite/",
        "discordapp.com/invite/",
        "ptb.discord.com/invite/",
        "canary.discord.com/invite/",
    ];
    let link = text.contains("://")
        || BARE_LINKS
            .iter()
            .any(|prefix| starts_with_ignore_ascii_case(text, prefix));
    let code = if link {
        let url = if starts_with_ignore_ascii_case(text, "http") {
            Url::parse(text)
        } else {
            Url::parse(&format!("https://{text}"))
        }
        .ok()?;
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
        let mut parts = url.path().split('/').filter(|part| !part.is_empty());
        let first = parts.next()?;
        if host.ends_with("discord.gg") {
            first.to_owned()
        } else if first.eq_ignore_ascii_case("invite") {
            parts.next()?.to_owned()
        } else {
            return None;
        }
    } else {
        text.to_owned()
    };
    let valid = (2..=64).contains(&code.len())
        && code
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_');
    valid.then_some(code)
}
