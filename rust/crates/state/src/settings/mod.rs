//! `workspace.json`: the 0.10.0 `Settings` object, its defaults, clamps and migration.

mod background;
mod file;
mod groups;
mod layout;
mod normalize;
mod options;
mod sound_pack;
mod switch;
pub use sound_pack::SoundPack;
pub mod wire;

pub use crate::palette::Palette;
pub use aaacord_types::UserStatus;
pub use background::Background;
pub use file::{default_dir, default_settings_path};
pub use groups::{
    SERVER_GROUP_PREFIX, ServerGroup, assign_server, create_group, delete_group, move_group,
    remove_server, rename_group, set_group_color, set_group_letter,
};
pub use layout::{AccountTabs, Layout, SavedMessage};
pub use options::{MicMode, ShareOptions, VoiceOptions, sound};
pub use switch::{Corner, DefaultOff, DefaultOn, MessageLogRetention, WindowOpacity};

use crate::shortcuts::Chord;
use indexmap::IndexMap;
use wire::{Wire, numbered, plain_value, stored};

numbered! {
    /// Whether the chat follows new messages.
    pub enum FollowNew {
        AtBottom = 0,
        Always = 1,
        Manual = 2,
    }
    default = AtBottom, undefined = AtBottom
}

numbered! {
    pub enum Alerts {
        MentionsAndDms = 0,
        All = 1,
        Off = 2,
    }
    default = MentionsAndDms, undefined = Off
}

/// `UserStatus` comes from `aaacord-types`; the file stores it as a number.
impl Wire for UserStatus {
    fn read<'de, A: serde::de::MapAccess<'de>>(map: &mut A) -> Result<Option<Self>, A::Error> {
        Ok(map.next_value::<Option<i32>>()?.map(|number| match number {
            1 => Self::Idle,
            2 => Self::DoNotDisturb,
            3 => Self::Invisible,
            _ => Self::Online,
        }))
    }

    fn write<M: serde::ser::SerializeMap>(
        &self,
        key: &'static str,
        map: &mut M,
    ) -> Result<(), M::Error> {
        let number = match self {
            Self::Online => 0,
            Self::Idle => 1,
            Self::DoNotDisturb => 2,
            Self::Invisible => 3,
        };
        map.serialize_entry(key, &number)
    }
}

plain_value!(Chord);

stored! {
    /// Everything stored in `workspace.json`. Ranges are enforced by [`Settings::normalize`].
    #[derive(Clone, Debug, PartialEq)]
    pub struct Settings {
        "Audio" => pub audio: VoiceOptions = VoiceOptions::default(),
        "Sharing" => pub sharing: ShareOptions = ShareOptions::default(),
        "GoLiveHeight" => pub go_live_height: i32 = 720,
        "GoLiveFps" => pub go_live_fps: i32 = 30,
        "Light" => pub light: bool = false,
        "TransparentBackgrounds" => pub transparent_backgrounds: DefaultOff = DefaultOff(false),
        "WindowOpacity" => pub window_opacity: WindowOpacity = WindowOpacity(100),
        "Avatars" => pub avatars: bool = true,
        "Clock24" => pub clock24: bool = false,
        "Restore" => pub restore: bool = true,
        "Compact" => pub compact: bool = true,
        "ShowSidebar" => pub show_sidebar: bool = true,
        "VoiceTiles" => pub voice_tiles: bool = true,
        "VoiceNames" => pub voice_names: bool = true,
        "MixerOnTop" => pub mixer_on_top: bool = false,
        "OpenMixer" => pub open_mixer: bool = false,
        "LastAccountId" => pub last_account_id: String = String::new(),
        "EmojiFavorites" => pub emoji_favorites: Vec<String> = Vec::new(),
        "EmojiUsage" => pub emoji_usage: IndexMap<String, i32> = IndexMap::new(),
        "Sidebar" => pub sidebar: f64 = 215.0,
        "Size" => pub size: i32 = 13,
        "Profiles" => pub profiles: IndexMap<String, Layout> = IndexMap::new(),
        "ShowStatus" => pub show_status: bool = true,
        "ShowTabs" => pub show_tabs: bool = true,
        "ShowMemberList" => pub show_member_list: bool = true,
        "MinimalMembers" => pub minimal_members: bool = false,
        "CloseButtons" => pub close_buttons: bool = true,
        "StrongSelection" => pub strong_selection: bool = false,
        "CycleWithWheel" => pub cycle_with_wheel: bool = false,
        "MiddleClickClose" => pub middle_click_close: bool = true,
        "TabWidth" => pub tab_width: i32 = 163,
        "InvertWheel" => pub invert_wheel: bool = false,
        "WheelSpeed" => pub wheel_speed: i32 = 100,
        "Follow" => pub follow: FollowNew = FollowNew::AtBottom,
        "AutoHistory" => pub auto_history: bool = true,
        "SettingsRevision" => pub settings_revision: i32 = 2,
        "Topmost" => pub topmost: bool = false,
        "MinimizeToTray" => pub minimize_to_tray: bool = false,
        "CloseToTray" => pub close_to_tray: bool = false,
        "RememberSize" => pub remember_size: bool = true,
        "WindowWidth" => pub window_width: i32 = 1024,
        "WindowHeight" => pub window_height: i32 = 754,
        "Maximized" => pub maximized: bool = false,
        "Palette" => pub palette: Palette = Palette::Relay,
        "Background" => pub background: Background = Background::default(),
        "QuickActions" => pub quick_actions: bool = true,
        "MessageLog" => pub message_log: bool = false,
        "MessageLogRetention" => pub message_log_retention: MessageLogRetention = MessageLogRetention::OnClose,
        "LogEdits" => pub log_edits: bool = true,
        "LogDeletes" => pub log_deletes: bool = true,
        "LogBots" => pub log_bots: bool = false,
        "LogOwnMessages" => pub log_own_messages: bool = true,
        "SilentMessages" => pub silent_messages: bool = false,
        "AnonymiseUploads" => pub anonymise_uploads: bool = false,
        "RevealAllSpoilers" => pub reveal_all_spoilers: bool = false,
        "ViewRaw" => pub view_raw: bool = false,
        "CallTimer" => pub call_timer: bool = false,
        "ChatFont" => pub chat_font: String = "Segoe UI".into(),
        "CodeFont" => pub code_font: String = "Consolas".into(),
        "SidebarFont" => pub sidebar_font: String = "Segoe UI".into(),
        "SidebarSize" => pub sidebar_size: f64 = 12.5,
        "SidebarHeight" => pub sidebar_height: i32 = 24,
        "RoundAvatars" => pub round_avatars: bool = false,
        "AvatarSize" => pub avatar_size: i32 = 29,
        "DmAvatars" => pub dm_avatars: bool = true,
        "NameColors" => pub name_colors: bool = true,
        "Nicknames" => pub nicknames: bool = true,
        "PresenceDots" => pub presence_dots: bool = true,
        "ExtraSpacing" => pub extra_spacing: i32 = 0,
        "Timestamps" => pub timestamps: bool = true,
        "Seconds" => pub seconds: bool = false,
        "Markdown" => pub markdown: bool = true,
        "LargeEmoji" => pub large_emoji: bool = true,
        "EmojiSize" => pub emoji_size: i32 = 26,
        "Images" => pub images: bool = true,
        "RemoteImages" => pub remote_images: bool = false,
        "ImageWidth" => pub image_width: i32 = 320,
        "Embeds" => pub embeds: bool = true,
        "ShowReactions" => pub show_reactions: bool = true,
        "LowData" => pub low_data: bool = false,
        "CtrlSend" => pub ctrl_send: bool = false,
        "NewlineInCode" => pub newline_in_code: bool = true,
        "ShowTyping" => pub show_typing: bool = true,
        "ReportTyping" => pub report_typing: bool = false,
        /// Tells Discord which messages have been read, so its own apps agree.
        "ReportRead" => pub report_read: DefaultOn = DefaultOn(true),
        /// Checks GitHub Releases for newer Houki versions at startup (ignored on Nix builds).
        "CheckForUpdates" => pub check_for_updates: DefaultOn = DefaultOn(true),
        "ConnectOnStartup" => pub connect_on_startup: bool = false,
        "AutoReconnect" => pub auto_reconnect: bool = true,
        "JoinMuted" => pub join_muted: bool = false,
        "JoinDeafened" => pub join_deafened: bool = false,
        "Presence" => pub presence: UserStatus = UserStatus::Online,
        "AwayAfter" => pub away_after: i32 = 0,
        /// Shares what games and apps report about themselves.
        "ShareRichPresence" => pub share_rich_presence: DefaultOff = DefaultOff(false),
        /// Shares games that are running but report nothing.
        "ShareDetectedGames" => pub share_detected_games: DefaultOff = DefaultOff(false),
        /// Shares the song playing in Spotify.
        "ShareSpotify" => pub share_spotify: DefaultOff = DefaultOff(false),
        "HideTitle" => pub hide_title: bool = false,
        "RememberRead" => pub remember_read: bool = true,
        "Notify" => pub notify: Alerts = Alerts::MentionsAndDms,
        "NotifyServerMessages" => pub notify_server_messages: bool = false,
        "NotifyDirectMessages" => pub notify_direct_messages: bool = true,
        "NotifyEveryone" => pub notify_everyone: bool = true,
        "NotifyMentions" => pub notify_mentions: bool = true,
        /// Mentions of the user's roles, which `NotifyMentions` leaves out.
        "NotifyRoles" => pub notify_roles: DefaultOff = DefaultOff(false),
        "NotifyFavoritesOnly" => pub notify_favorites_only: DefaultOff = DefaultOff(false),
        "NotificationsFavoritesOnly" => pub notifications_favorites_only: DefaultOff = DefaultOff(false),
        "Flash" => pub flash: bool = true,
        "Popup" => pub popup: bool = false,
        "PopupCorner" => pub popup_corner: Corner = Corner::BottomRight,
        "TrayNotify" => pub tray_notify: bool = false,
        "NotifySound" => pub notify_sound: bool = true,
        "SoundPack" => pub sound_pack: SoundPack = SoundPack::Houki,
        "SoundVolume" => pub sound_volume: i32 = 100,
        "NotifyNone" => pub notify_none: bool = false,
        "MessagePings" => pub message_pings: bool = true,
        "RingSounds" => pub ring_sounds: bool = true,
        "VoiceSounds" => pub voice_sounds: bool = true,
        "DisconnectSounds" => pub disconnect_sounds: bool = true,
        "PingSoundEnabled" => pub ping_sound_enabled: bool = true,
        "MentionSoundEnabled" => pub mention_sound_enabled: bool = true,
        "JoinSoundEnabled" => pub join_sound_enabled: bool = true,
        "LeaveSoundEnabled" => pub leave_sound_enabled: bool = true,
        "CallSoundEnabled" => pub call_sound_enabled: bool = true,
        /// Mute, unmute, deafen and undeafen sounds.
        "MuteSounds" => pub mute_sounds: DefaultOn = DefaultOn(true),
        "PingSound" => pub ping_sound: String = String::new(),
        "MentionSound" => pub mention_sound: String = String::new(),
        "JoinSound" => pub join_sound: String = String::new(),
        "LeaveSound" => pub leave_sound: String = String::new(),
        "DisconnectSound" => pub disconnect_sound: String = String::new(),
        "CallSound" => pub call_sound: String = String::new(),
        "NotifyWhenFocused" => pub notify_when_focused: bool = false,
        "ShowPreview" => pub show_preview: bool = false,
        "Shortcuts" => pub shortcuts: IndexMap<String, Chord> = IndexMap::new(),
        "AccountTabs" => pub account_tabs: IndexMap<String, AccountTabs> = IndexMap::new(),
        "ServerGroups" => pub server_groups: IndexMap<String, Vec<ServerGroup>> = IndexMap::new(),
        "Gifs" => pub gifs: Option<serde_json::Value> = None,
    }
    runtime {
        /// Beside the open workspace file. A store without a file has no user packs.
        pub sounds_dir: Option<std::path::PathBuf>,
        /// The account this instance is signed into. Never stored.
        pub active_profile_id: Option<String>,
        /// An account switched to in this session whose saved tabs stay untouched. Never stored.
        pub fresh_account_id: Option<String>,
    }
}
