//! Which incoming messages raise a notification (`WindowBehavior.ShouldAlert`).

use crate::settings::{Alerts, Layout, Settings, UserStatus};
use crate::workspace::Room;
use aaacord_types::Post;

/// How a message calls for the reader. One that does so in several ways counts as the most
/// personal of them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ping {
    /// Mentions the user, which a reply does unless its author turned that off.
    You,
    /// Mentions one of the user's roles.
    Role,
    /// `@everyone` or `@here`.
    Everyone,
}

/// Facts about the moment a message arrived.
#[derive(Clone, Copy, Debug, Default)]
pub struct AlertContext<'a> {
    pub self_id: &'a str,
    pub app_focused: bool,
    /// The message's room is the one on screen.
    pub room_active: bool,
    pub ping: Option<Ping>,
}

pub fn should_alert(
    settings: &Settings,
    layout: &Layout,
    room: &Room,
    message: &Post,
    context: AlertContext<'_>,
) -> bool {
    let muted = |id: &str| layout.muted.contains(id);
    if settings.notify_none
        || settings.notify == Alerts::Off
        || settings.presence == UserStatus::DoNotDisturb
        || *message.user_id == *context.self_id
        || muted(&room.channel.id)
        || room.channel.kind.is_dm() && muted("dm")
        || room.channel.guild_id.as_deref().is_some_and(muted)
    {
        return false;
    }
    if context.app_focused && (!settings.notify_when_focused || context.room_active) {
        return false;
    }
    let guild = room.channel.guild_id.as_ref().unwrap_or(&room.group_id);
    if settings.notify_favorites_only.0
        && !room.channel.kind.is_dm()
        && !layout.favorite_servers.contains(guild)
    {
        return false;
    }
    if room.channel.kind.is_dm() {
        return settings.notify_direct_messages;
    }
    match context.ping {
        Some(Ping::You) => settings.notify_mentions,
        Some(Ping::Role) => settings.notify_roles.0,
        Some(Ping::Everyone) => settings.notify_everyone,
        None => settings.notify_server_messages,
    }
}
