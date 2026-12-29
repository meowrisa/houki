//! Which incoming messages raise a notification (`WindowBehavior.ShouldAlert`).

use crate::settings::{Alerts, Layout, Settings, UserStatus};
use crate::workspace::Room;
use aaacord_types::Post;

/// Facts about the moment a message arrived.
#[derive(Clone, Copy, Debug, Default)]
pub struct AlertContext<'a> {
    pub self_id: &'a str,
    pub app_focused: bool,
    /// The message's room is the one on screen.
    pub room_active: bool,
    /// The message replies to or otherwise mentions the user.
    pub mention: bool,
    /// The user's id or one of their roles is mentioned.
    pub direct_mention: bool,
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
        settings.notify_direct_messages
    } else if message.mentioned_everyone {
        settings.notify_everyone
    } else if context.mention || context.direct_mention {
        settings.notify_mentions
    } else {
        settings.notify_server_messages
    }
}
