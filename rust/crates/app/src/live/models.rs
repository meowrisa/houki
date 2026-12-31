//! Conversions between `aaacord_session`/`aaacord_directory`/`aaacord_state` types and the
//! plain view models used by `signin`, `social`, `tools`, and `members`, plus favorite
//! persistence inside `Settings`.

use crate::{
    face,
    members::{Person, Row as MemberRow},
    signin::{AccountRow, AccountsModel},
    social::{
        FriendEntry, FriendsModel, MutualServer, NotificationEntry, NotificationKind,
        NotificationPrefs, NotificationsModel, ProfileBadge, ProfileModel, ProfileRole,
        SelfProfileModel,
    },
    tools::{
        AppCommand, CommandChoice, CommandModal, CommandOption, CommandOptionType,
        CommandOptionValue, ForumPostItem, ForumViewModel, GifItem, ModalField, ModalFieldValue,
        SearchArea, SearchHit, StagedCommand, ThreadItem, ThreadListModel,
    },
};
use aaacord_content::links::safe_remote_url;
use aaacord_content::parse::ModalRequest;
use aaacord_directory::{
    PresenceStore, Status, UserCache,
    guild::GuildDirectory,
    presence::Presence,
    relationships::parse_user,
    roster::{MemberRoster, RosterRow, heading_label},
};
use aaacord_net::api::{CommandRef, CommandValue, FavoriteGif, PathOption};
use aaacord_session::{AccountSlot, ActivityHit, NotificationItem};
use aaacord_state::{Settings, Workspace, alerts::Ping, settings::Alerts, workspace::DM_GROUP_ID};
use aaacord_types::json::Json as _;
use aaacord_types::{Channel, Id, Post, Relationship, Role, RoomKind, Text, User, compare_ids};
use gpui::SharedString;
use std::{collections::HashMap, sync::Arc};

/// A choice's value as text; numbers keep their exact spelling.
fn choice_text(value: &serde_json::Value) -> String {
    match value {
        serde_json::Value::Number(number) => number.to_string(),
        other => other.as_str().unwrap_or_default().to_owned(),
    }
}

fn command_option(item: &serde_json::Value, depth: u32) -> CommandOption {
    let length = |key| item.int(key).and_then(|n| usize::try_from(n).ok());
    CommandOption {
        kind: CommandOptionType::from_code(item.int("type").unwrap_or(0)),
        name: item.str_("name").to_owned(),
        description: item.str_("description").to_owned(),
        required: item.flag("required"),
        choices: item
            .list("choices")
            .iter()
            .take(25)
            .map(|choice| CommandChoice {
                name: choice.str_("name").to_owned(),
                value: choice_text(choice.field("value")),
            })
            .collect(),
        // A group holds subcommands, which hold values: nothing nests deeper.
        sub: if depth < 2 {
            command_options(item, depth + 1)
        } else {
            Vec::new()
        },
        autocomplete: item.flag("autocomplete"),
        min_value: item.field("min_value").as_f64(),
        max_value: item.field("max_value").as_f64(),
        min_length: length("min_length"),
        max_length: length("max_length"),
    }
}

fn command_options(item: &serde_json::Value, depth: u32) -> Vec<CommandOption> {
    let options = item.list("options").iter().take(25);
    options
        .map(|option| command_option(option, depth))
        .collect()
}

/// The slash commands of an application command index.
pub fn parse_commands(index: &serde_json::Value) -> Vec<AppCommand> {
    let apps: HashMap<&str, &str> = index
        .list("applications")
        .iter()
        .map(|app| (app.str_("id"), app.str_("name")))
        .collect();
    index
        .list("application_commands")
        .iter()
        .filter(|item| item.int("type").unwrap_or(1) == 1)
        .filter_map(|item| {
            let (id, app, name) = (
                item.str_("id"),
                item.str_("application_id"),
                item.str_("name"),
            );
            if id.is_empty() || app.is_empty() || name.is_empty() {
                return None;
            }
            Some(AppCommand {
                id: id.to_owned(),
                app_id: app.to_owned(),
                app_name: apps.get(app).copied().unwrap_or_default().to_owned(),
                is_server: !item.str_("guild_id").is_empty(),
                name: name.to_owned(),
                description: item.str_("description").to_owned(),
                version: item.str_("version").to_owned(),
                options: command_options(item, 0),
                contexts: item
                    .list("contexts")
                    .iter()
                    .map(|c| c.as_i64().and_then(|n| i32::try_from(n).ok()).unwrap_or(-1))
                    .collect(),
            })
        })
        .collect()
}

/// The values an app offers for what has been typed.
pub fn command_choices(choices: Vec<(Text, serde_json::Value)>) -> Vec<CommandChoice> {
    choices
        .into_iter()
        .map(|(name, value)| CommandChoice {
            name: name.to_string(),
            value: choice_text(&value),
        })
        .collect()
}

pub fn command_ref(command: &AppCommand) -> CommandRef<'_> {
    CommandRef {
        application_id: &command.app_id,
        id: &command.id,
        name: &command.name,
        kind: 1,
        version: &command.version,
    }
}

/// The way to the subcommand, and the values filled in.
pub fn command_parts(staged: &StagedCommand) -> (Vec<PathOption<'_>>, Vec<CommandValue<'_>>) {
    let path = staged
        .path
        .iter()
        .map(|step| PathOption {
            name: &step.name,
            kind: step.kind as i32,
        })
        .collect();
    let options = staged.value_options();
    let values = staged
        .values
        .iter()
        .filter_map(|(name, value)| {
            let option = options.iter().find(|option| option.name == *name)?;
            Some(CommandValue {
                name,
                kind: option.kind as i32,
                value: match value {
                    CommandOptionValue::Integer(n) => (*n).into(),
                    CommandOptionValue::Number(n) => (*n).into(),
                    CommandOptionValue::Boolean(b) => (*b).into(),
                    CommandOptionValue::String(text)
                    | CommandOptionValue::User(text)
                    | CommandOptionValue::Channel(text)
                    | CommandOptionValue::Role(text)
                    | CommandOptionValue::Mentionable(text)
                    | CommandOptionValue::Attachment(text) => text.as_str().into(),
                },
            })
        })
        .collect();
    (path, values)
}

/// The text fields of an app's form.
pub fn command_modal(request: &ModalRequest) -> CommandModal {
    let field =
        |part: &aaacord_types::Component, label: &Text, description: &Text, labelled| ModalField {
            custom_id: part.custom_id.to_string(),
            label: label.to_string(),
            description: description.to_string(),
            placeholder: part.placeholder.to_string(),
            value: part.value.to_string(),
            multiline: part.style == 2,
            required: part.required,
            min_length: part.min_length as usize,
            max_length: part.max_length as usize,
            labelled,
        };
    let (mut fields, mut notes) = (Vec::new(), Vec::new());
    for part in &request.components {
        match part.kind {
            1 => fields.extend(
                part.children
                    .iter()
                    .filter(|child| child.kind == 4)
                    .map(|child| field(child, &child.text, &Text::default(), false)),
            ),
            18 => {
                if let Some(child) = part.children.first().filter(|child| child.kind == 4) {
                    let label = if part.text.is_empty() {
                        &child.text
                    } else {
                        &part.text
                    };
                    fields.push(field(child, label, &part.description, true));
                }
            }
            10 if !part.text.is_empty() => notes.push(part.text.to_string()),
            _ => {}
        }
    }
    CommandModal {
        id: request.id.to_string(),
        application_id: request.application_id.to_string(),
        channel_id: request.channel_id.to_string(),
        guild_id: request.guild_id.as_ref().map(ToString::to_string),
        custom_id: request.custom_id.to_string(),
        title: request.title.to_string(),
        notes,
        fields,
    }
}

/// The filled-in form as Discord takes it.
pub fn modal_answer(modal: &CommandModal, values: &[ModalFieldValue]) -> Vec<serde_json::Value> {
    modal
        .fields
        .iter()
        .zip(values)
        .map(|(field, answer)| {
            let input = serde_json::json!({
                "type": 4, "custom_id": answer.custom_id, "value": answer.value,
            });
            if field.labelled {
                serde_json::json!({"type": 18, "component": input})
            } else {
                serde_json::json!({"type": 1, "components": [input]})
            }
        })
        .collect()
}

/// Discord's GIF catalogue, trending or found.
pub fn parse_gifs(root: &serde_json::Value) -> Vec<GifItem> {
    let rows = ["items", "gifs", "results"]
        .iter()
        .find_map(|key| root.get(key)?.as_array())
        .or_else(|| root.as_array());
    let safe = |value: &str| safe_remote_url(value).map(|url| url.to_string());
    let media = |value: &str| {
        let path = safe_remote_url(value)?.path().to_ascii_lowercase();
        [".gif", ".mp4", ".webm", ".webp", ".png", ".jpg", ".jpeg"]
            .iter()
            .any(|end| path.ends_with(end))
            .then(|| safe(value))?
    };
    let side = |row: &serde_json::Value, key| {
        let side = row.int(key).unwrap_or(0).clamp(0, 12_000);
        u32::try_from(side).unwrap_or(0)
    };
    rows.map_or(&[][..], Vec::as_slice)
        .iter()
        .filter_map(|row| {
            let url = media(row.str_("gif_src"))
                .or_else(|| media(row.str_("src")))
                .or_else(|| media(row.str_("url")))?;
            let title = row.str_("title");
            Some(GifItem {
                // Favorites are saved by address, so that is what names one here.
                id: url.clone(),
                title: if title.is_empty() {
                    "Discord GIF"
                } else {
                    title
                }
                .to_owned(),
                tags: Vec::new(),
                width: side(row, "width"),
                height: side(row, "height"),
                accent_color: GIF_COLOR,
                preview: safe(row.str_("preview"))
                    .or_else(|| safe(row.str_("src")))
                    .unwrap_or_else(|| url.clone()),
                url,
            })
        })
        .collect()
}

/// Behind a GIF whose picture has not loaded.
const GIF_COLOR: u32 = 0x4c566a;

/// A favorite saved in Discord's own client.
pub fn synced_gif(gif: FavoriteGif) -> GifItem {
    GifItem {
        id: gif.url.clone(),
        title: gif.title,
        tags: Vec::new(),
        width: gif.width,
        height: gif.height,
        accent_color: GIF_COLOR,
        preview: gif.preview_url,
        url: gif.url,
    }
}

/// Adds favorites from Discord that are not saved here, keeping their order. Returns
/// whether any was new.
pub fn merge_gif_favorites(settings: &mut Settings, synced: &[GifItem]) -> bool {
    let mut favorites = load_gif_favorites(settings);
    let mut fresh: Vec<String> = Vec::new();
    for gif in synced {
        let known = |saved: &String| saved.eq_ignore_ascii_case(&gif.url);
        if !favorites.iter().any(known) && !fresh.iter().any(known) {
            fresh.push(gif.url.clone());
        }
    }
    fresh.truncate(crate::tools::MAX_FAVORITE_GIFS.saturating_sub(favorites.len()));
    let any = !fresh.is_empty();
    if any {
        fresh.append(&mut favorites);
        store_gif_favorites(settings, &fresh);
    }
    any
}

/// What Discord answered about one person.
#[derive(Clone, Debug, Default)]
pub struct LoadedProfile {
    pub user: User,
    pub guild_nick: Text,
    pub badges: Vec<ProfileBadge>,
    pub mutual_servers: Vec<Id>,
    pub mutual_friends: Vec<Text>,
    pub mutual_friends_count: usize,
}

/// Your own membership after a nickname change, as a gateway update: only what changed, and
/// the nickname Discord answered with rather than the one that was asked for.
pub fn own_member_update(
    answer: &serde_json::Value,
    guild: &str,
    me: &str,
    asked: Option<&str>,
) -> serde_json::Value {
    let nick = if answer.get("nick").is_none() {
        asked.unwrap_or_default()
    } else {
        answer.str_("nick")
    };
    serde_json::json!({"guild_id": guild, "user": {"id": me}, "nick": nick})
}

/// Parsed user profile payload.
pub fn parse_profile(data: &serde_json::Value) -> LoadedProfile {
    let meta = data.field("user_profile");
    let mut user = parse_user(data.field("user"));
    let prefer = |field: &mut Text, value: &str| {
        if !value.is_empty() {
            *field = value.into();
        }
    };
    prefer(&mut user.bio, meta.str_("bio"));
    prefer(&mut user.pronouns, meta.str_("pronouns"));
    if user.banner.is_empty() {
        user.banner = meta.str_("banner").into();
    }
    user.accent = user
        .accent
        .or_else(|| u32::try_from(meta.int("accent_color")?).ok());
    let mutual_friends: Vec<Text> = data
        .list("mutual_friends")
        .iter()
        .map(|friend| friend.display_name())
        .filter(|name| !name.is_empty())
        .take(100)
        .map(Into::into)
        .collect();
    LoadedProfile {
        guild_nick: data.field("guild_member").str_("nick").into(),
        badges: data
            .list("badges")
            .iter()
            .filter(|badge| !badge.str_("description").is_empty())
            .take(32)
            .map(|badge| ProfileBadge {
                id: badge.str_("id").into(),
                description: badge.str_("description").into(),
                color: None,
                glyph: None,
                icon: face::badge(badge.str_("icon")),
            })
            .collect(),
        mutual_servers: data
            .list("mutual_guilds")
            .iter()
            .filter_map(|guild| guild.id("id"))
            .collect(),
        mutual_friends_count: data
            .int("mutual_friends_count")
            .and_then(|count| usize::try_from(count).ok())
            .unwrap_or(mutual_friends.len()),
        mutual_friends,
        user,
    }
}

/// A favorite known only by its address, as saved from a message.
pub fn saved_gif(address: &str) -> Option<GifItem> {
    let url = safe_remote_url(address)?;
    let name = url.path_segments()?.next_back().unwrap_or_default();
    let title = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    Some(GifItem {
        id: address.to_owned(),
        title: if title.is_empty() { "Saved GIF" } else { title }.to_owned(),
        tags: Vec::new(),
        width: 0,
        height: 0,
        accent_color: GIF_COLOR,
        preview: address.to_owned(),
        url: address.to_owned(),
    })
}

fn post_face(post: &Arc<Post>) -> Option<SharedString> {
    face::account(&post.user_id, post.avatar.as_deref()?)
}

/// Converts `AccountSlot` rows into the sign-in `AccountsModel` without exposing tokens.
pub fn accounts_model(
    is_demo: bool,
    slots: &[AccountSlot],
    current_id: Option<&str>,
    pending: bool,
    notice: impl Into<String>,
) -> AccountsModel {
    let mut accounts = Vec::with_capacity(slots.len());
    for slot in slots {
        let is_current = current_id.is_some_and(|id| id == &*slot.id);
        let has_session = slot.session_key.is_some();
        let status = if is_current {
            "Signed in".to_owned()
        } else {
            slot.status.clone()
        };
        let is_error = status.to_ascii_lowercase().contains("expired")
            || status.to_ascii_lowercase().contains("failed")
            || status.to_ascii_lowercase().contains("rejected");
        accounts.push(AccountRow {
            id: slot.id.clone(),
            name: slot.name.clone().into(),
            handle: slot.handle.clone().into(),
            status: status.into(),
            is_current,
            has_session,
            is_error,
            face: face::account(&slot.id, &slot.avatar),
        });
    }
    AccountsModel {
        accounts,
        is_demo,
        pending,
        notice: notice.into().into(),
    }
}

/// Converts relationships and presence into [`FriendsModel`].
pub fn friends_model(
    signed_in: bool,
    relationships: &[Relationship],
    presence: &PresenceStore,
) -> FriendsModel {
    let entries = friend_entries(relationships, presence);
    FriendsModel {
        signed_in,
        busy: false,
        entries,
        notice: None,
        notice_error: false,
    }
}

/// Converts relationships and presence into plain [`FriendEntry`] rows.
pub fn friend_entries(
    relationships: &[Relationship],
    presence: &PresenceStore,
) -> Vec<FriendEntry> {
    relationships
        .iter()
        .map(|rel| {
            let entry = presence.get(&rel.user.id);
            let status = entry.map_or(Status::Offline, |p| p.status);
            let activity = entry.map_or_else(String::new, Presence::summary);
            FriendEntry::from_relationship(rel, status, activity)
        })
        .collect()
}

/// Reads notification delivery toggles from `Settings`.
pub fn notification_prefs(settings: &Settings) -> NotificationPrefs {
    NotificationPrefs {
        server_messages: settings.notify_server_messages,
        direct_messages: settings.notify_direct_messages,
        everyone: settings.notify_everyone,
        roles: settings.notify_roles.0,
        mentions: settings.notify_mentions,
        notify_when_focused: settings.notify_when_focused,
        tray_notify: settings.tray_notify,
        sound: settings.notify_sound,
        popup: settings.popup,
        flash: settings.flash,
        silence_all: settings.notify == Alerts::Off || settings.notify_none,
        favorites_only: settings.notify_favorites_only.0,
        show_preview: settings.show_preview,
    }
}

/// Conversations with unread messages, without the muted ones.
pub fn unread_dms<'a>(
    workspace: &'a Workspace,
    layout: &'a aaacord_state::Layout,
) -> impl Iterator<Item = &'a aaacord_state::workspace::Room> {
    workspace
        .group(DM_GROUP_ID)
        .filter(|_| !layout.muted.contains(DM_GROUP_ID))
        .into_iter()
        .flat_map(|group| &group.rooms)
        .filter(|id| !layout.muted.contains(*id))
        .filter_map(|id| workspace.room(id))
        .filter(|room| room.unread > 0)
}

/// Builds [`NotificationsModel`] from live reducer notifications, activity, unread
/// conversations, and saved bookmarks.
pub fn notifications_model(
    signed_in: bool,
    settings: &Settings,
    workspace: &Workspace,
    layout: &aaacord_state::Layout,
    live_notifications: &[NotificationItem],
    activity: &[ActivityHit],
) -> NotificationsModel {
    let server_of = |id: &Id| -> Id {
        let room = workspace.room(id).filter(|r| !r.channel.kind.is_dm());
        room.map(|r| r.channel.guild_id.as_ref().unwrap_or(&r.group_id).clone())
            .unwrap_or_else(|| "".into())
    };
    let mut for_you = Vec::new();
    for room in unread_dms(workspace, layout) {
        let last = room.messages.last();
        let text = last
            .map(|p| {
                if p.text.is_empty() && !p.attachments.is_empty() {
                    p.attachments
                        .iter()
                        .map(|a| &*a.name)
                        .collect::<Vec<_>>()
                        .join(", ")
                } else {
                    p.text.to_string()
                }
            })
            .unwrap_or_else(|| format!("{} unread", room.unread));
        let message = last
            .map(|p| p.id.clone())
            .or_else(|| room.channel.last_id.clone())
            .unwrap_or_else(|| "".into());
        for_you.push(NotificationEntry {
            room: room.channel.id.clone(),
            guild: "".into(),
            at: last
                .map(|p| p.at)
                .or_else(|| aaacord_types::snowflake_time(&message)),
            message,
            group: room.group_name.clone(),
            room_label: room.label(),
            author: last.map(|p| p.author.clone()).unwrap_or_else(|| "".into()),
            text: text.into(),
            kind: NotificationKind::Direct,
            loaded: true,
            face: last.and_then(post_face),
        });
    }

    let mut broad = Vec::new();
    for item in live_notifications {
        let room = workspace.room(&item.channel_id);
        let (list, kind) = match item.ping {
            Ping::You if item.reply => (&mut for_you, NotificationKind::Reply),
            Ping::You => (&mut for_you, NotificationKind::Mention),
            Ping::Role => (&mut broad, NotificationKind::Role),
            Ping::Everyone => (&mut broad, NotificationKind::Everyone),
        };
        list.push(NotificationEntry {
            room: item.channel_id.clone(),
            guild: item.guild_id.clone(),
            message: item.message_id.clone(),
            group: room
                .map(|r| r.group_name.clone())
                .unwrap_or_else(|| "".into()),
            room_label: room
                .map(|r| r.label())
                .unwrap_or_else(|| item.channel_id.clone()),
            author: item.author.clone(),
            text: item.preview.clone(),
            at: Some(item.at),
            kind,
            loaded: room.is_some(),
            face: item
                .avatar
                .as_deref()
                .and_then(|hash| face::account(&item.user_id, hash)),
        });
    }
    for_you.sort_by_key(|entry| std::cmp::Reverse(entry.at));
    let activity = activity
        .iter()
        .map(|hit| {
            let room = workspace.room(&hit.channel_id);
            NotificationEntry {
                room: hit.channel_id.clone(),
                guild: hit.guild_id.clone(),
                message: hit.message_id.clone(),
                group: room
                    .map(|r| r.group_name.clone())
                    .unwrap_or_else(|| "".into()),
                room_label: room
                    .map(|r| r.label())
                    .unwrap_or_else(|| hit.channel_id.clone()),
                author: hit.author.clone(),
                text: hit.preview.clone(),
                at: Some(hit.at),
                kind: NotificationKind::Activity,
                loaded: room.is_some(),
                face: room
                    .and_then(|r| r.message(&hit.message_id))
                    .and_then(post_face),
            }
        })
        .collect();

    let bookmarks = layout
        .bookmarks
        .iter()
        .map(|saved| {
            let room = workspace.room(&saved.channel);
            let post = room.and_then(|r| r.message(&saved.message));
            NotificationEntry {
                room: saved.channel.clone(),
                guild: server_of(&saved.channel),
                message: saved.message.clone(),
                group: room
                    .map(|r| r.group_name.clone())
                    .unwrap_or_else(|| "".into()),
                room_label: room
                    .map(|r| r.label())
                    .unwrap_or_else(|| saved.channel.clone()),
                author: post.map(|p| p.author.clone()).unwrap_or_else(|| "".into()),
                text: post.map(|p| p.text.clone()).unwrap_or_else(|| "".into()),
                at: post.map(|p| p.at),
                kind: NotificationKind::Bookmark,
                loaded: room.is_some(),
                face: post.and_then(post_face),
            }
        })
        .collect();

    NotificationsModel {
        signed_in,
        busy: false,
        for_you,
        broad,
        activity,
        bookmarks,
        notice: None,
        notice_error: false,
        prefs: notification_prefs(settings),
        favorites_only: settings.notifications_favorites_only.0,
        favorite_servers: layout.favorite_servers.iter().cloned().collect(),
    }
}

/// Builds the bottom-left [`SelfProfileModel`] from the current workspace and settings.
#[allow(clippy::too_many_arguments)]
pub fn self_profile_model(
    workspace: &Workspace,
    settings: &Settings,
    user: Option<&User>,
    profile: Option<&LoadedProfile>,
    presence: Option<&Presence>,
    own_activities: &[aaacord_types::activity::OwnActivity],
    listening_with: Option<Text>,
    custom_emoji: &str,
    custom_text: &str,
) -> SelfProfileModel {
    let demo = workspace.is_demo();
    let user = profile.map(|profile| &profile.user).or(user);
    let (custom_emoji, custom_text) = match presence {
        // Set on another device, with no settings here to tell the two parts apart.
        Some(presence) if custom_emoji.is_empty() && custom_text.is_empty() => {
            ("", &*presence.custom)
        }
        _ => (custom_emoji, custom_text),
    };
    let activities = if !own_activities.is_empty() {
        own_activities
            .iter()
            .map(crate::social::model::activity_from_own)
            .collect()
    } else {
        presence.map(|p| p.activities.clone()).unwrap_or_default()
    };
    SelfProfileModel {
        badges: profile.map(|p| p.badges.clone()).unwrap_or_default(),
        tag_badge: user.and_then(|u| face::tag_badge(&u.tag_guild_id, &u.tag_badge)),
        id: workspace.id().clone(),
        display_name: user
            .filter(|u| !u.name.is_empty())
            .map(|u| u.name.clone())
            .unwrap_or_else(|| workspace.user.clone()),
        handle: user
            .filter(|u| !u.handle.is_empty())
            .map(|u| u.handle.clone())
            .unwrap_or_else(|| {
                if demo {
                    "local-demo".into()
                } else {
                    workspace.user.clone()
                }
            }),
        tag: user.map(|u| u.tag.clone()).unwrap_or_else(|| "".into()),
        pronouns: user
            .map(|u| u.pronouns.clone())
            .unwrap_or_else(|| "".into()),
        bio: user.map(|u| u.bio.clone()).unwrap_or_else(|| "".into()),
        flags: user.map_or(0, |u| u.flags),
        accent: user.and_then(|u| u.accent),
        face: user.and_then(|u| face::account(&u.id, &u.avatar)),
        availability: settings.presence,
        custom_emoji: custom_emoji.into(),
        custom_text: custom_text.into(),
        platforms: presence.map(|p| p.platforms.clone()).unwrap_or_default(),
        activities,
        listening_with,
        allow_images: settings.images && !settings.low_data,
        use_demo_banner: demo,
        now_ms: chrono::Utc::now().timestamp_millis(),
    }
}

/// Builds a [`ProfileModel`] for another user from cached workspace/guild data.
#[allow(clippy::too_many_arguments)]
pub fn profile_model(
    workspace: &Workspace,
    settings: &Settings,
    user_id: &str,
    profile: Option<&LoadedProfile>,
    known: Option<User>,
    presence: Option<&Presence>,
    own_activities: &[aaacord_types::activity::OwnActivity],
    listening_to: Option<Id>,
    guild_id: Option<&str>,
) -> ProfileModel {
    let mut user = profile
        .map(|p| p.user.clone())
        .or(known)
        .unwrap_or_else(|| User {
            id: user_id.into(),
            name: user_id.into(),
            ..Default::default()
        });
    let mut guild_nick = "".into();
    let mut roles = Vec::new();
    let mut mutual_servers = Vec::new();

    for group in workspace.groups() {
        if let Some(member) = group.member(user_id) {
            if &*user.name == user_id && !member.name.is_empty() {
                user.name = member.name.clone();
            }
            if user.handle.is_empty() && !member.handle.is_empty() {
                user.handle = member.handle.clone();
            }
            user.bot |= member.bot;
            if user.avatar.is_empty() {
                user.avatar = member.avatar.clone();
            }
            if group.id.as_ref() != aaacord_state::workspace::DM_GROUP_ID {
                mutual_servers.push(MutualServer {
                    id: group.id.clone(),
                    name: group.name.clone(),
                });
            }
            if guild_id.is_some_and(|g| g == &*group.id) {
                guild_nick = member.nick.clone();
                roles = group
                    .roles
                    .iter()
                    .filter(|r| member.roles.contains(&r.id))
                    .map(|r| ProfileRole {
                        id: r.id.clone(),
                        name: r.name.clone(),
                        color: (r.color > 0).then_some(r.color),
                        position: r.position,
                        unicode_emoji: r.unicode_emoji.clone(),
                    })
                    .collect();
                roles.sort_by_key(|a| std::cmp::Reverse(a.position));
            }
        }
    }

    for id in profile.iter().flat_map(|p| &p.mutual_servers) {
        if let Some(group) = workspace.group(id)
            && !mutual_servers.iter().any(|known| known.id == *id)
        {
            mutual_servers.push(MutualServer {
                id: id.clone(),
                name: group.name.clone(),
            });
        }
    }
    if let Some(profile) = profile
        && guild_nick.is_empty()
    {
        guild_nick = profile.guild_nick.clone();
    }

    let status = presence.map_or(Status::Offline, |p| p.status);
    let custom_status = presence
        .map(|p| p.custom.clone())
        .unwrap_or_else(|| "".into());
    let activities = presence.map(|p| p.activities.clone()).unwrap_or_default();

    ProfileModel {
        user,
        guild_nick,
        status,
        custom_status,
        platforms: presence.map(|p| p.platforms.clone()).unwrap_or_default(),
        badges: profile.map(|p| p.badges.clone()).unwrap_or_default(),
        mutual_servers,
        mutual_friends: profile
            .map(|p| p.mutual_friends.clone())
            .unwrap_or_default(),
        mutual_friends_count: profile.map_or(0, |p| p.mutual_friends_count),
        roles,
        activities,
        own_party_ids: own_activities
            .iter()
            .filter(|a| !a.party_id.is_empty())
            .map(|a| a.party_id.clone())
            .collect(),
        listening_to,
        allow_images: settings.images && !settings.low_data,
        can_message: user_id != &**workspace.id(),
        use_demo_banner: workspace.is_demo(),
        now_ms: chrono::Utc::now().timestamp_millis(),
    }
}

/// Builds a [`ForumViewModel`] for a forum or media-forum channel.
pub fn forum_model(workspace: &Workspace, room_id: &str, threads: &[Channel]) -> ForumViewModel {
    let Some(room) = workspace.room(room_id) else {
        return ForumViewModel::default();
    };
    let is_media = room.channel.kind == RoomKind::MediaForum;
    let mut posts = Vec::new();
    for thread in threads {
        let is_child = thread.parent_id.as_deref() == Some(room_id);
        if !is_child {
            continue;
        }
        let thread_room = workspace.room(&thread.id);
        let first = thread_room.and_then(|r| r.messages.first());
        posts.push(ForumPostItem {
            channel: thread.clone(),
            author: first
                .map(|p| p.author.to_string())
                .unwrap_or_else(|| "".into()),
            preview: first
                .map(|p| p.text.to_string())
                .unwrap_or_else(|| "".into()),
            unread: thread_room.map_or(0, |r| r.unread),
            loaded_messages: thread_room.map_or(0, |r| r.messages.len()),
            pinned: false,
            media_tint: is_media.then_some(0x4C566A),
            media_label: is_media.then(|| thread.name.to_string()),
        });
    }
    ForumViewModel {
        room_id: room.channel.id.clone(),
        room_name: room.label().to_string(),
        topic: room.channel.topic.to_string(),
        is_media,
        can_post: room.channel.access.send,
        forum: room.channel.forum.clone().unwrap_or_default(),
        posts,
    }
}

/// Builds a [`ThreadListModel`] for a channel or active thread.
pub fn thread_list_model(workspace: &Workspace, room_id: &str) -> ThreadListModel {
    let Some(room) = workspace.room(room_id) else {
        return ThreadListModel::default();
    };
    let is_thread = room.channel.thread.is_some();
    let parent_id = if is_thread {
        room.channel
            .parent_id
            .clone()
            .unwrap_or_else(|| room.channel.id.clone())
    } else {
        room.channel.id.clone()
    };
    let parent_room = workspace.room(&parent_id);
    // Without the `#`, which the views write themselves.
    let parent_name = parent_room.unwrap_or(room).channel.name.clone();
    let is_forum = parent_room
        .is_some_and(|r| matches!(r.channel.kind, RoomKind::Forum | RoomKind::MediaForum));

    let mut threads = Vec::new();
    for candidate in workspace.rooms() {
        if candidate.channel.parent_id.as_ref() == Some(&parent_id)
            && candidate.channel.thread.is_some()
        {
            let last = candidate.messages.last();
            threads.push(ThreadItem {
                channel: candidate.channel.clone(),
                parent_name: parent_name.to_string(),
                author: last.map(|p| p.author.to_string()).unwrap_or_default(),
                preview: last.map(|p| p.text.to_string()).unwrap_or_default(),
                unread: candidate.unread,
                loaded_messages: candidate.messages.len(),
            });
        }
    }

    let current_thread = is_thread.then(|| {
        let last = room.messages.last();
        ThreadItem {
            channel: room.channel.clone(),
            parent_name: parent_name.to_string(),
            author: last.map(|p| p.author.to_string()).unwrap_or_default(),
            preview: last.map(|p| p.text.to_string()).unwrap_or_default(),
            unread: room.unread,
            loaded_messages: room.messages.len(),
        }
    });

    ThreadListModel {
        parent_id,
        parent_name: parent_name.to_string(),
        is_forum,
        can_create: parent_room.is_some_and(|r| r.channel.access.send),
        can_create_private: parent_room.is_some_and(|r| r.channel.access.send),
        current_thread,
        threads,
    }
}

/// Builds local [`SearchHit`] entries from loaded messages, bookmarks, pins, or activity.
pub fn search_hits_from_workspace(
    workspace: &Workspace,
    layout: &aaacord_state::Layout,
    area: SearchArea,
    current_room_id: Option<&str>,
    activity: &[ActivityHit],
) -> Vec<SearchHit> {
    let mut hits = Vec::new();
    match area {
        SearchArea::LoadedMessages => {
            for room in workspace.rooms() {
                if room.is_page() {
                    continue;
                }
                for post in &room.messages {
                    hits.push(SearchHit {
                        room_id: Some(room.channel.id.clone()),
                        room_label: room.label().to_string(),
                        room_group: room.group_name.to_string(),
                        dm: room.channel.kind.is_dm(),
                        channel_id: room.channel.id.clone(),
                        message_id: post.id.clone(),
                        post: Some((**post).clone()),
                    });
                }
            }
        }
        SearchArea::ChannelPins => {
            if let Some(room) = current_room_id.and_then(|id| workspace.room(id)) {
                for post in room
                    .messages
                    .iter()
                    .rev()
                    .filter(|p| p.pinned && !p.deleted)
                {
                    hits.push(SearchHit {
                        room_id: Some(room.channel.id.clone()),
                        room_label: room.label().to_string(),
                        room_group: room.group_name.to_string(),
                        dm: room.channel.kind.is_dm(),
                        channel_id: room.channel.id.clone(),
                        message_id: post.id.clone(),
                        post: Some((**post).clone()),
                    });
                }
            }
        }
        SearchArea::Bookmarks => {
            for saved in &layout.bookmarks {
                let room = workspace.room(&saved.channel);
                let post = room
                    .and_then(|r| r.message(&saved.message))
                    .map(|p| (**p).clone());
                hits.push(SearchHit {
                    room_id: room.map(|r| r.channel.id.clone()),
                    room_label: room.map(|r| r.label()).unwrap_or_default().to_string(),
                    room_group: room.map(|r| r.group_name.to_string()).unwrap_or_default(),
                    dm: room.is_some_and(|r| r.channel.kind.is_dm()),
                    channel_id: saved.channel.clone(),
                    message_id: saved.message.clone(),
                    post,
                });
            }
        }
        SearchArea::Activity => {
            for hit in activity {
                let room = workspace.room(&hit.channel_id);
                let post = room
                    .and_then(|r| r.message(&hit.message_id))
                    .map(|p| (**p).clone());
                hits.push(SearchHit {
                    room_id: room.map(|r| r.channel.id.clone()),
                    room_label: room.map(|r| r.label()).unwrap_or_default().to_string(),
                    room_group: room.map(|r| r.group_name.to_string()).unwrap_or_default(),
                    dm: room.is_some_and(|r| r.channel.kind.is_dm()),
                    channel_id: hit.channel_id.clone(),
                    message_id: hit.message_id.clone(),
                    post,
                });
            }
        }
        SearchArea::Server => {}
    }
    hits
}

/// Converts a live [`MemberRoster`] window into [`MemberRow`]s for [`crate::members::Members`].
pub fn live_member_rows(
    roster: &MemberRoster,
    guild: &GuildDirectory,
    users: &UserCache,
    presence: &PresenceStore,
    nicknames: bool,
) -> Vec<MemberRow> {
    let roles: Vec<&Role> = guild.roles().collect();
    let role_map: HashMap<&str, &Role> = roles.iter().map(|r| (&*r.id, *r)).collect();
    let mut rows = Vec::new();
    let mut seen_heading = false;
    let total = roster.total().max(roster.len()).max(1);
    let (window, _) = roster.window(0, total, 0);
    for entry in window {
        match entry {
            RosterRow::Heading { id, count } => {
                seen_heading = true;
                let role = role_map.get(&*id).copied();
                rows.push(MemberRow::Heading {
                    title: heading_label(&id, role).to_owned().into(),
                    count,
                    color: role.map_or(0, |r| r.color),
                    icon: role
                        .map(|r| r.unicode_emoji.to_string().into())
                        .unwrap_or_default(),
                });
            }
            RosterRow::Member { id, offline } => {
                if !seen_heading {
                    seen_heading = true;
                    rows.push(MemberRow::Heading {
                        title: if offline { "Offline" } else { "Online" }.into(),
                        count: roster.total().max(roster.len()),
                        color: 0,
                        icon: "".into(),
                    });
                }
                let member = guild.find_member(&id);
                let user = users.get(&id);
                let p = presence.get(&id);
                let status = if offline {
                    Status::Offline
                } else {
                    p.map_or(Status::Offline, |p| p.status)
                };
                let activity = if status.is_online() {
                    p.map(Presence::summary).unwrap_or_default()
                } else {
                    String::new()
                };
                let name = member
                    .map(|m| if nicknames { m.display() } else { &m.name })
                    .filter(|s| !s.is_empty())
                    .or_else(|| user.map(|u| &u.name).filter(|s| !s.is_empty()))
                    .map(|s| s.to_string())
                    .unwrap_or_else(|| "Unknown user".to_owned());
                let account = member
                    .map(|m| m.name.to_string())
                    .or_else(|| user.map(|u| u.name.to_string()))
                    .unwrap_or_else(|| name.clone());
                let color = member
                    .and_then(|m| {
                        roles
                            .iter()
                            .filter(|r| r.color > 0 && m.roles.contains(&r.id))
                            .max_by(|a, b| {
                                a.position
                                    .cmp(&b.position)
                                    .then_with(|| compare_ids(&b.id, &a.id))
                            })
                            .map(|r| r.color)
                    })
                    .unwrap_or(0);
                let bot = member.is_some_and(|m| m.bot) || user.is_some_and(|u| u.bot);
                let face = member
                    .and_then(|m| face::member(Some(guild.guild_id()), m))
                    .or_else(|| face::account(&id, &user?.avatar));
                rows.push(MemberRow::Member(Person {
                    id,
                    name: name.into(),
                    account: account.into(),
                    color,
                    bot,
                    status,
                    activity: activity.into(),
                    face,
                }));
            }
            RosterRow::Space(_) | RosterRow::Loading => {}
        }
    }
    rows
}

/// Encodes a list of strings as a JSON string array literal.
fn json_string_array(items: &[String]) -> String {
    let mut out = String::from("[");
    for (i, item) in items.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        out.push('"');
        for ch in item.chars() {
            match ch {
                '"' => out.push_str("\\\""),
                '\\' => out.push_str("\\\\"),
                '\n' => out.push_str("\\n"),
                '\r' => out.push_str("\\r"),
                '\t' => out.push_str("\\t"),
                c if c.is_control() => out.push_str(&format!("\\u{:04x}", c as u32)),
                c => out.push(c),
            }
        }
        out.push('"');
    }
    out.push(']');
    out
}

/// Loads persisted favorite GIF IDs from `Settings::gifs`.
pub fn load_gif_favorites(settings: &Settings) -> Vec<String> {
    settings
        .gifs
        .as_ref()
        .and_then(|v| v.get("favorites"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Persists favorite GIF IDs into `Settings::gifs` without clobbering other keys.
pub fn save_gif_favorite(settings: &mut Settings, id: &str, favorite: bool) {
    let mut favs = load_gif_favorites(settings);
    favs.retain(|existing| !existing.eq_ignore_ascii_case(id));
    if favorite {
        favs.insert(0, id.to_owned());
        favs.truncate(crate::tools::MAX_FAVORITE_GIFS);
    }
    store_gif_favorites(settings, &favs);
}

fn store_gif_favorites(settings: &mut Settings, favs: &[String]) {
    let stickers = load_sticker_favorites(settings);
    let raw = format!(
        r#"{{"Gifs":{{"favorites":{},"sticker_favorites":{}}}}}"#,
        json_string_array(favs),
        json_string_array(&stickers)
    );
    if let Ok(parsed) = Settings::from_json(raw.as_bytes()) {
        settings.gifs = parsed.gifs;
    }
}

/// Loads persisted favorite sticker keys from `Settings::gifs` (`sticker_favorites`).
pub fn load_sticker_favorites(settings: &Settings) -> Vec<String> {
    settings
        .gifs
        .as_ref()
        .and_then(|v| v.get("sticker_favorites"))
        .and_then(|v| v.as_array())
        .map(|arr| {
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Persists a favorite sticker key into `Settings::gifs` (`sticker_favorites`).
pub fn save_sticker_favorite(settings: &mut Settings, key: &str, favorite: bool) {
    let gifs = load_gif_favorites(settings);
    let mut favs = load_sticker_favorites(settings);
    favs.retain(|existing| existing != key);
    if favorite {
        favs.insert(0, key.to_owned());
        favs.truncate(200);
    }
    let raw = format!(
        r#"{{"Gifs":{{"favorites":{},"sticker_favorites":{}}}}}"#,
        json_string_array(&gifs),
        json_string_array(&favs)
    );
    if let Ok(parsed) = Settings::from_json(raw.as_bytes()) {
        settings.gifs = parsed.gifs;
    }
}
