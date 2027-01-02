//! Clamps, fallbacks, migration and the account and group helpers of [`Settings`].

use super::{AccountTabs, Alerts, Layout, ServerGroup, Settings, ShareOptions, sound};
use crate::shortcuts;
use aaacord_types::{DEMO_ID, Id};

fn local_font(name: &str, fallback: &str) -> String {
    let usable = (1..=100).contains(&name.encode_utf16().count())
        && !name
            .chars()
            .any(|c| c.is_control() || r#"\/:*?"<>|"#.contains(c))
        && name.chars().any(char::is_alphanumeric);
    if usable {
        name.trim().into()
    } else {
        fallback.into()
    }
}

fn account_key(account: &str) -> &str {
    match account.trim() {
        "" => DEMO_ID,
        id => id,
    }
}

impl Settings {
    /// Applies the 0.10.0 clamps, fallbacks and `SettingsRevision` migration. Idempotent.
    pub fn normalize(&mut self) {
        if self.settings_revision < 2 {
            self.auto_history = true;
            self.settings_revision = 2;
        }
        self.sidebar = if self.sidebar.is_finite() {
            self.sidebar.clamp(165.0, 380.0)
        } else {
            215.0
        };
        self.size = self.size.clamp(10, 24);
        self.profiles.values_mut().for_each(Layout::normalize);
        self.audio.normalize();
        self.sharing.normalize();
        self.background.normalize();
        let quality = ShareOptions::live(self.go_live_height, true, self.go_live_fps);
        (self.go_live_height, self.go_live_fps) = (quality.height, quality.fps);
        shortcuts::normalize(self);
        self.tab_width = self.tab_width.clamp(90, 260);
        self.wheel_speed = self.wheel_speed.clamp(25, 400);
        self.window_width = self.window_width.clamp(650, 16000);
        self.window_height = self.window_height.clamp(430, 16000);
        self.window_opacity.0 = self.window_opacity.0.clamp(20, 100);
        self.sidebar_size = if self.sidebar_size.is_finite() {
            (self.sidebar_size.clamp(10.0, 18.0) * 2.0).round_ties_even() / 2.0
        } else {
            12.5
        };
        self.sidebar_height = self.sidebar_height.clamp(20, 36);
        self.avatar_size = self.avatar_size.clamp(16, 64);
        self.extra_spacing = self.extra_spacing.clamp(0, 16);
        self.emoji_size = self.emoji_size.clamp(16, 48);
        self.image_width = self.image_width.clamp(160, 640);
        if self.notify == Alerts::Off {
            self.notify_server_messages = false;
            self.notify_direct_messages = false;
            self.notify_everyone = false;
            self.notify_mentions = false;
        }
        self.sound_pack.normalize();
        self.sound_volume = self.sound_volume.clamp(0, 100);
        if !self.message_pings {
            self.ping_sound_enabled = false;
            self.mention_sound_enabled = false;
        }
        if !self.voice_sounds {
            self.join_sound_enabled = false;
            self.leave_sound_enabled = false;
        }
        if !self.ring_sounds {
            self.call_sound_enabled = false;
        }
        for choice in [
            &mut self.ping_sound,
            &mut self.mention_sound,
            &mut self.join_sound,
            &mut self.leave_sound,
            &mut self.disconnect_sound,
            &mut self.call_sound,
        ] {
            *choice = sound::normalize(choice);
        }
        if !matches!(self.away_after, 5 | 10 | 15 | 30 | 60) {
            self.away_after = 0;
        }
        self.chat_font = local_font(&self.chat_font, "Segoe UI");
        self.sidebar_font = local_font(&self.sidebar_font, "Segoe UI");
        self.code_font = local_font(&self.code_font, "Consolas");
        self.normalize_server_groups();
    }

    /// Effective window opacity in 20..=100%. Honors legacy `TransparentBackgrounds: true`
    /// as 82% when `WindowOpacity` is still at its default 100%.
    pub fn effective_window_opacity(&self) -> i32 {
        let clamped = self.window_opacity.0.clamp(20, 100);
        if clamped < 100 {
            clamped
        } else if self.transparent_backgrounds.0 {
            82
        } else {
            100
        }
    }

    pub fn set_window_opacity(&mut self, value: i32) {
        let clamped = value.clamp(20, 100);
        self.window_opacity.0 = clamped;
        self.transparent_backgrounds.0 = clamped < 100;
    }

    pub fn is_window_transparent(&self) -> bool {
        self.effective_window_opacity() < 100
    }

    /// Drops blank accounts and cleans every account's groups.
    pub fn normalize_server_groups(&mut self) {
        self.server_groups
            .retain(|profile, _| !profile.trim().is_empty());
        self.server_groups
            .values_mut()
            .for_each(ServerGroup::normalize_all);
    }

    pub(crate) fn normalize_account_tabs(&mut self) {
        self.account_tabs.retain(|id, _| !id.is_empty());
    }

    /// The layout of one account (`"demo"` for the local demo), created when missing.
    pub fn profile_mut(&mut self, account: &str) -> &mut Layout {
        if !self.profiles.contains_key(account) {
            self.profiles.insert(account.to_string(), Layout::default());
        }
        &mut self.profiles[account]
    }

    /// One account's server groups, cleaned and created when missing. Blank means the demo.
    pub fn server_groups_mut(&mut self, account: &str) -> &mut Vec<ServerGroup> {
        let groups = self
            .server_groups
            .entry(account_key(account).to_string())
            .or_default();
        ServerGroup::normalize_all(groups);
        groups
    }

    /// One account's server groups as they are, empty when it has none.
    pub fn server_groups_of(&self, account: &str) -> &[ServerGroup] {
        self.server_groups
            .get(account_key(account))
            .map_or(&[], Vec::as_slice)
    }

    /// Records the account's open tabs before switching away from it.
    pub fn remember_account_tabs(&mut self, account: &str, tabs: &[Id], current: Option<&Id>) {
        if account == DEMO_ID {
            return;
        }
        let entry = if self.restore {
            AccountTabs {
                tabs: tabs.to_vec(),
                current: current.cloned(),
                ..Default::default()
            }
        } else {
            AccountTabs::default()
        };
        self.account_tabs.insert(account.to_string(), entry);
    }

    /// Restores an account's saved tabs into its layout at app login.
    pub fn apply_saved_tabs(&mut self, account: &str) {
        if account == DEMO_ID {
            return;
        }
        let Some(saved) = self.account_tabs.get(account).cloned() else {
            return;
        };
        let layout = self.profile_mut(account);
        layout.tabs = saved.tabs;
        layout.current = saved.current;
    }

    /// Starts an account switched to mid-session with no tabs, keeping its saved ones.
    pub fn prepare_fresh_account_tabs(&mut self, account: &str) {
        let layout = self.profile_mut(account);
        let entry = AccountTabs {
            tabs: std::mem::take(&mut layout.tabs),
            current: layout.current.take(),
            ..Default::default()
        };
        if account != DEMO_ID && !self.account_tabs.contains_key(account) {
            self.account_tabs.insert(account.to_string(), entry);
        }
    }
}
