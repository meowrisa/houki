//! The Preferences window with all eight pages. Changes go to a draft; Apply or OK
//! copies it to the store, Cancel drops it.

mod sounds;

use crate::{
    art,
    calls::{
        VoicePreferences,
        preferences::{
            CaptureStep, ChordCapture, MULTI_KEY_WINDOW, VOICE_KEYBINDS, apply_shortcut,
            copy_voice_settings,
        },
    },
    frame::{self, Frame},
    icons::symbol,
    shell::addons::copy_addon_settings,
    store::{Store, StoreEvent},
    theme::{color, palette_name, theme},
    ui::{
        Button, Checkbox, Dropdown, DropdownEvent, Slider,
        form::{self, COLUMN_LABEL, LABEL, PAGE_PAD, TEXT, field, group},
        step_value,
    },
};
use aaacord_state::{
    Settings, palette,
    settings::{Alerts, Corner, FollowNew, UserStatus},
    shortcuts::{self, Action, Chord},
};
use aaacord_voice::cues::{self, Cue};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use std::rc::Rc;

const PAGES: [(&str, &str); 8] = [
    ("General", "\u{e713}"),
    ("Appearance", "\u{e790}"),
    ("Messages", "\u{e8bd}"),
    ("Privacy", "\u{e72e}"),
    ("Notifications", "\u{ea8f}"),
    ("Voice & video", "\u{e720}"),
    ("Shortcuts", "\u{e765}"),
    ("Add-ons", "\u{ea86}"),
];
const LIST: f32 = 125.;

const FOLLOW_OPTIONS: [(FollowNew, &str); 3] = [
    (FollowNew::AtBottom, "At bottom"),
    (FollowNew::Always, "Always"),
    (FollowNew::Manual, "Manually"),
];

const STATUS_OPTIONS: [(UserStatus, &str); 4] = [
    (UserStatus::Online, "Online"),
    (UserStatus::Idle, "Idle"),
    (UserStatus::DoNotDisturb, "Do not disturb"),
    (UserStatus::Invisible, "Invisible"),
];

const IDLE_MINUTES: [i32; 6] = [0, 5, 10, 15, 30, 60];

const IMAGE_MODES: [&str; 3] = ["Manual only", "Avatars and emoji", "All Discord images"];

const CORNERS: [(Corner, &str); 4] = [
    (Corner::BottomRight, "Bottom right"),
    (Corner::BottomLeft, "Bottom left"),
    (Corner::TopRight, "Top right"),
    (Corner::TopLeft, "Top left"),
];

/// Callback used by the Notifications `Browse…` button so tests stay offline and headless.
pub type SoundPicker = Rc<dyn Fn(&str) -> Result<Option<String>, ()>>;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SoundKind {
    Ping,
    Mention,
    Join,
    Leave,
    Disconnect,
    Call,
}

const EXTRA_PREVIEWS: [Cue; 5] = [
    Cue::Outgoing,
    Cue::Mute,
    Cue::Unmute,
    Cue::Deafen,
    Cue::Undeafen,
];

const SOUNDS: [(SoundKind, &str, Cue); 6] = [
    (SoundKind::Ping, "Ping sound", Cue::Ping),
    (SoundKind::Mention, "Mention sound", Cue::Mention),
    (SoundKind::Join, "Join sound", Cue::Join),
    (SoundKind::Leave, "Leave sound", Cue::Leave),
    (SoundKind::Disconnect, "Disconnect sound", Cue::Disconnect),
    (SoundKind::Call, "Call sounds", Cue::Incoming),
];

impl SoundKind {
    fn id(self) -> &'static str {
        match self {
            Self::Ping => "ping",
            Self::Mention => "mention",
            Self::Join => "join",
            Self::Leave => "leave",
            Self::Disconnect => "disconnect",
            Self::Call => "call",
        }
    }

    fn value(self, s: &Settings) -> &str {
        match self {
            Self::Ping => &s.ping_sound,
            Self::Mention => &s.mention_sound,
            Self::Join => &s.join_sound,
            Self::Leave => &s.leave_sound,
            Self::Disconnect => &s.disconnect_sound,
            Self::Call => &s.call_sound,
        }
    }

    fn set(self, s: &mut Settings, value: String) {
        match self {
            Self::Ping => s.ping_sound = value,
            Self::Mention => s.mention_sound = value,
            Self::Join => s.join_sound = value,
            Self::Leave => s.leave_sound = value,
            Self::Disconnect => s.disconnect_sound = value,
            Self::Call => s.call_sound = value,
        }
    }

    fn enabled(self, s: &Settings) -> bool {
        match self {
            Self::Ping => s.ping_sound_enabled,
            Self::Mention => s.mention_sound_enabled,
            Self::Join => s.join_sound_enabled,
            Self::Leave => s.leave_sound_enabled,
            Self::Disconnect => s.disconnect_sounds,
            Self::Call => s.call_sound_enabled,
        }
    }

    /// Updates the row enable flag and enables its sound group when turned on.
    fn enable(self, s: &mut Settings, on: bool) {
        match self {
            Self::Ping => {
                s.ping_sound_enabled = on;
                if on {
                    s.message_pings = true;
                }
            }
            Self::Mention => {
                s.mention_sound_enabled = on;
                if on {
                    s.message_pings = true;
                }
            }
            Self::Join => {
                s.join_sound_enabled = on;
                if on {
                    s.voice_sounds = true;
                }
            }
            Self::Leave => {
                s.leave_sound_enabled = on;
                if on {
                    s.voice_sounds = true;
                }
            }
            Self::Disconnect => s.disconnect_sounds = on,
            Self::Call => {
                s.call_sound_enabled = on;
                if on {
                    s.ring_sounds = true;
                }
            }
        }
    }
}

/// Validates notification delivery options before sending a test alert.
fn test_alert_error(draft: &Settings) -> Option<&'static str> {
    if draft.notify_none {
        return Some("Notifications are muted.");
    }
    if draft.notify == Alerts::Off
        || !(draft.notify_server_messages
            || draft.notify_direct_messages
            || draft.notify_everyone
            || draft.notify_roles.0
            || draft.notify_mentions)
    {
        return Some("Choose which messages trigger alerts.");
    }
    if !draft.tray_notify && !draft.notify_sound && !draft.popup && !draft.flash {
        return Some("Choose how to receive alerts.");
    }
    None
}

fn image_mode_index(s: &Settings) -> usize {
    if s.low_data {
        0
    } else if s.remote_images {
        2
    } else {
        1
    }
}

/// Events raised by Preferences controls that act outside the settings draft.
#[derive(Clone, Debug)]
pub enum PreferencesEvent {
    CheckForUpdates,
    OpenAddons,
    TestAlert(Box<Settings>),
    PreviewSound(Option<cues::Sound>),
}

/// The Preferences pages. Add-ons have their own window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    General,
    Appearance,
    Messages,
    Privacy,
    Notifications,
    Voice,
    Shortcuts,
}

impl Page {
    fn named(name: &str) -> Option<Self> {
        match name {
            "General" => Some(Self::General),
            "Appearance" => Some(Self::Appearance),
            "Messages" => Some(Self::Messages),
            "Privacy" => Some(Self::Privacy),
            "Notifications" => Some(Self::Notifications),
            "Voice & video" => Some(Self::Voice),
            "Shortcuts" => Some(Self::Shortcuts),
            _ => None,
        }
    }
}

/// Sidebar text size in px: its limits and step, as the 0.10.0 list offered them.
const SIDEBAR_TEXT: (f32, f32, f32) = (10., 18., 0.5);

/// Every palette in dark, then light, under the names the C# list uses.
pub fn themes() -> Vec<(palette::Palette, bool, String)> {
    use palette::Palette;
    Palette::ALL
        .iter()
        .flat_map(|&palette| [false, true].map(|light| (palette, light)))
        .map(|(palette, light)| {
            let name = match (palette, light) {
                (Palette::Catppuccin, true) => "Catppuccin Latte",
                (Palette::Catppuccin, false) => "Catppuccin Mocha",
                (Palette::TokyoNight, _) => "Tokyo Night",
                (Palette::RosePine, true) => "Rosé Pine Dawn",
                (Palette::RosePine, false) => "Rosé Pine",
                _ => palette_name(palette),
            };
            let mode = if light { "Light" } else { "Dark" };
            (palette, light, format!("{name} ({mode})"))
        })
        .collect()
}

/// What Apply writes: the draft, keeping everything this window does not own because the
/// client may have changed it while the window was open.
pub fn merged(draft: &Settings, live: &Settings) -> Settings {
    let mut next = draft.clone();
    next.sounds_dir.clone_from(&live.sounds_dir);
    next.profiles = live.profiles.clone();
    next.last_account_id = live.last_account_id.clone();
    next.server_groups = live.server_groups.clone();
    next.account_tabs = live.account_tabs.clone();
    next.emoji_favorites = live.emoji_favorites.clone();
    next.emoji_usage = live.emoji_usage.clone();
    next.gifs = live.gifs.clone();
    next.active_profile_id = live.active_profile_id.clone();
    next.fresh_account_id = live.fresh_account_id.clone();
    next.sidebar = live.sidebar;
    next.window_width = live.window_width;
    next.window_height = live.window_height;
    next.maximized = live.maximized;
    // The voice page applies its own, and the call views change them live.
    copy_voice_settings(live, &mut next);
    // The Add-ons window has its own draft.
    copy_addon_settings(live, &mut next);
    next
}

pub struct Preferences {
    pub(super) install_kind: crate::updater::InstallKind,
    store: Entity<Store>,
    page: Page,
    /// Built on the first visit: it lists devices.
    voice: Option<Entity<VoicePreferences>>,
    draft: Settings,
    feedback: SharedString,
    fonts: Vec<SharedString>,
    theme: Entity<Dropdown>,
    chat: Entity<Dropdown>,
    code: Entity<Dropdown>,
    sidebar_font: Entity<Dropdown>,
    follow: Entity<Dropdown>,
    presence: Entity<Dropdown>,
    away_after: Entity<Dropdown>,
    image_mode: Entity<Dropdown>,
    popup_corner: Entity<Dropdown>,
    sounds: [Entity<Dropdown>; 6],
    sound_controls: sounds::Controls,
    notifications: gpui::ScrollHandle,
    shortcut_capture: ChordCapture,
    shortcut_focus: FocusHandle,
    focus: FocusHandle,
    active: Option<bool>,
    _events: Vec<Subscription>,
    _choices: Vec<Subscription>,
    _sound_choices: [Option<Subscription>; 6],
}

impl EventEmitter<PreferencesEvent> for Preferences {}

impl Preferences {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let draft = store.read(cx).settings().clone();
        let mut fonts: Vec<SharedString> = cx
            .text_system()
            .all_font_names()
            .into_iter()
            .map(SharedString::from)
            .collect();
        fonts.sort();
        fonts.dedup();
        let focus = cx.focus_handle();
        let shortcut_focus = cx.focus_handle();
        window.focus(&focus, cx);
        let mut palette = (draft.palette, draft.light);
        let events = vec![cx.subscribe(&store, move |this, store, event, cx| {
            // A palette switch or settings import in the main window must not
            // be reverted by Apply. Leave pending edits in this draft alone.
            if matches!(event, StoreEvent::Settings) {
                let live = store.read(cx).settings();
                let update_palette = palette != (live.palette, live.light)
                    && palette == (this.draft.palette, this.draft.light);
                palette = (live.palette, live.light);
                if update_palette {
                    (this.draft.palette, this.draft.light) = palette;
                }
                if update_palette {
                    this.build(cx);
                }
            }
            if matches!(event, StoreEvent::Settings | StoreEvent::MessageLog) {
                cx.notify();
            }
        })];
        let empty = |cx: &mut Context<Self>| {
            cx.new(|cx| Dropdown::new("", Vec::<SharedString>::new(), 0, cx))
        };
        let mut this = Self {
            install_kind: crate::updater::InstallKind::current(),
            theme: empty(cx),
            chat: empty(cx),
            code: empty(cx),
            sidebar_font: empty(cx),
            follow: empty(cx),
            presence: empty(cx),
            away_after: empty(cx),
            image_mode: empty(cx),
            popup_corner: empty(cx),
            sounds: std::array::from_fn(|_| empty(cx)),
            sound_controls: Default::default(),
            notifications: gpui::ScrollHandle::new(),
            shortcut_capture: ChordCapture::default(),
            shortcut_focus,
            store,
            draft,
            page: Page::Appearance,
            voice: None,
            feedback: SharedString::default(),
            fonts,
            focus,
            active: None,
            _events: events,
            _choices: Vec::new(),
            _sound_choices: std::array::from_fn(|_| None),
        };
        this.build(cx);
        this
    }

    pub fn page(&self) -> Page {
        self.page
    }

    /// The voice page, once it has been visited.
    pub fn voice_page(&self) -> Option<&Entity<VoicePreferences>> {
        self.voice.as_ref()
    }

    /// Whether a shortcut row on the Shortcuts page is currently recording a chord.
    pub fn capturing_shortcut(&self) -> bool {
        self.shortcut_capture.is_active()
    }

    /// Installs a safe file picker for the Notifications `Browse…` buttons.
    pub fn set_sound_picker(&mut self, picker: SoundPicker) {
        self.sound_controls.picker = Some(picker);
    }

    #[cfg(feature = "shots")]
    pub fn scroll_notifications(&self) {
        self.notifications.scroll_to_bottom();
    }

    /// Switches pages. The voice page needs the call center the shell made.
    pub fn show_page(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if page == Page::Voice && !self.build_voice(cx) {
            return;
        }
        if page != Page::Voice
            && let Some(voice) = &self.voice
        {
            // Nothing keeps listening on a page that is not shown.
            voice.update(cx, |voice, cx| voice.stop_test(cx));
        }
        if page != Page::Shortcuts {
            self.shortcut_capture.cancel();
        }
        if page == Page::Voice
            && let Some(voice) = &self.voice
        {
            let draft = self.draft.clone();
            voice.update(cx, |voice, cx| voice.sync_shortcuts(&draft, cx));
        }
        if page == Page::Notifications {
            self.scan_packs(cx);
        }
        self.page = page;
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn build_voice(&mut self, cx: &mut Context<Self>) -> bool {
        if self.voice.is_none()
            && let Some(center) = self.store.read(cx).calls().cloned()
        {
            let store = self.store.clone();
            let host = cx.entity().downgrade();
            let draft = self.draft.clone();
            let voice = cx.new(|cx| {
                let mut page = VoicePreferences::new(store, center, cx);
                page.sync_shortcuts(&draft, cx);
                page.set_shortcut_sink(move |action, chord, cx| {
                    let _ = host.update(cx, |this, cx| {
                        match chord {
                            Some(value) => {
                                this.draft.shortcuts.insert(action.id().into(), value);
                            }
                            None => {
                                this.draft.shortcuts.shift_remove(action.id());
                            }
                        }
                        cx.notify();
                    });
                });
                page
            });
            self.voice = Some(voice);
        }
        self.voice.is_some()
    }

    /// Cancel: the voice page drops its draft and ends a microphone test.
    fn cancel(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_capture.cancel();
        if let Some(voice) = &self.voice {
            voice.update(cx, |voice, cx| voice.reset(cx));
        }
        window.remove_window();
    }

    pub fn assume_active(&mut self, active: bool) {
        self.active = Some(active);
    }

    pub fn set_feedback(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.feedback = text.into();
        cx.notify();
    }

    pub fn feedback(&self) -> &SharedString {
        &self.feedback
    }

    pub fn draft(&self) -> &Settings {
        &self.draft
    }

    /// Changes the draft, as the controls do.
    pub fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        change(&mut self.draft);
        cx.notify();
    }

    fn build_sound_dropdown(&mut self, index: usize, cx: &mut Context<Self>) {
        let (kind, label, _) = SOUNDS[index];
        let current = cues::normalize_choice(kind.value(&self.draft));
        let options = cues::choices(&current);
        let at = options
            .iter()
            .position(|(value, _)| *value == current)
            .unwrap_or(0);
        let labels: Vec<String> = options.iter().map(|(_, text)| text.clone()).collect();
        let values: Vec<String> = options.into_iter().map(|(value, _)| value).collect();
        let dropdown = cx.new(|cx| {
            Dropdown::new(label, labels, at, cx)
                .width(px(220.))
                .fill()
                .compact()
        });
        let sub = cx.subscribe(&dropdown, move |this, _, event: &DropdownEvent, cx| {
            let Some(next) = values.get(event.0).cloned() else {
                return;
            };
            let prev = cues::normalize_choice(kind.value(&this.draft));
            if next == prev {
                return;
            }
            let prev_len = cues::choices(&prev).len();
            let next_len = cues::choices(&next).len();
            kind.set(&mut this.draft, next);
            if prev_len != next_len {
                this.build_sound_dropdown(index, cx);
            }
            cx.notify();
        });
        self.sounds[index] = dropdown;
        self._sound_choices[index] = Some(sub);
    }

    /// Makes the lists show the draft. Run again when the draft is replaced.
    fn build(&mut self, cx: &mut Context<Self>) {
        let listed = themes();
        let chosen = listed
            .iter()
            .position(|(palette, light, _)| {
                *palette == self.draft.palette && *light == self.draft.light
            })
            .unwrap_or(0);
        let swatches = listed
            .iter()
            .map(|(palette, light, _)| palette::base_colors(*palette, *light).map(color).to_vec())
            .collect();
        self.theme = cx.new(|cx| {
            Dropdown::new(
                "Theme",
                listed.iter().map(|(_, _, name)| name.clone()),
                chosen,
                cx,
            )
            .width(px(407.))
            .fill()
            .compact()
            .swatches(swatches)
        });
        let font = |name: &'static str, current: &str, cx: &mut Context<Self>| {
            let mut list = self.fonts.clone();
            let at = match list.iter().position(|f| f.as_ref() == current) {
                Some(at) => at,
                None => {
                    list.insert(0, current.to_string().into());
                    0
                }
            };
            cx.new(|cx| {
                Dropdown::new(name, list, at, cx)
                    .width(px(407.))
                    .fill()
                    .compact()
            })
        };
        self.chat = font("Chat font", &self.draft.chat_font, cx);
        self.code = font("Code font", &self.draft.code_font, cx);
        self.sidebar_font = font("Sidebar font", &self.draft.sidebar_font, cx);

        let follow_at = FOLLOW_OPTIONS
            .iter()
            .position(|(mode, _)| *mode == self.draft.follow)
            .unwrap_or(0);
        self.follow = cx.new(|cx| {
            Dropdown::new(
                "Auto-scroll",
                FOLLOW_OPTIONS.iter().map(|(_, label)| *label),
                follow_at,
                cx,
            )
            .width(px(220.))
            .fill()
            .compact()
        });

        let status_at = STATUS_OPTIONS
            .iter()
            .position(|(status, _)| *status == self.draft.presence)
            .unwrap_or(0);
        self.presence = cx.new(|cx| {
            Dropdown::new(
                "Your status",
                STATUS_OPTIONS.iter().map(|(_, label)| *label),
                status_at,
                cx,
            )
            .width(px(260.))
            .fill()
            .compact()
        });

        let idle_at = IDLE_MINUTES
            .iter()
            .position(|&minutes| minutes == self.draft.away_after)
            .unwrap_or(0);
        self.away_after = cx.new(|cx| {
            Dropdown::new(
                "Idle after",
                IDLE_MINUTES.map(|m| {
                    if m == 0 {
                        "Never".to_string()
                    } else {
                        format!("{m} min")
                    }
                }),
                idle_at,
                cx,
            )
            .width(px(260.))
            .fill()
            .compact()
        });

        let img_at = image_mode_index(&self.draft);
        self.image_mode = cx.new(|cx| {
            Dropdown::new("Image downloads", IMAGE_MODES, img_at, cx)
                .width(px(260.))
                .fill()
                .compact()
        });

        let corner_at = CORNERS
            .iter()
            .position(|(corner, _)| *corner == self.draft.popup_corner)
            .unwrap_or(0);
        self.popup_corner = cx.new(|cx| {
            Dropdown::new(
                "Popup corner",
                CORNERS.map(|(_, label)| label),
                corner_at,
                cx,
            )
            .width(px(220.))
            .fill()
            .compact()
        });

        self.build_packs(cx);
        for index in 0..SOUNDS.len() {
            self.build_sound_dropdown(index, cx);
        }

        let theme_choice = cx.subscribe(&self.theme, |this, _, event: &DropdownEvent, cx| {
            if let Some((palette, light, _)) = themes().get(event.0) {
                (this.draft.palette, this.draft.light) = (*palette, *light);
                cx.notify();
            }
        });
        let chat = cx.subscribe(&self.chat, |this, list, _: &DropdownEvent, cx| {
            this.draft.chat_font = this.font_at(&list, cx);
        });
        let code = cx.subscribe(&self.code, |this, list, _: &DropdownEvent, cx| {
            this.draft.code_font = this.font_at(&list, cx);
        });
        let sidebar = cx.subscribe(&self.sidebar_font, |this, list, _: &DropdownEvent, cx| {
            this.draft.sidebar_font = this.font_at(&list, cx);
        });
        let follow = cx.subscribe(&self.follow, |this, _, event: &DropdownEvent, cx| {
            if let Some((mode, _)) = FOLLOW_OPTIONS.get(event.0) {
                this.draft.follow = *mode;
                cx.notify();
            }
        });
        let presence = cx.subscribe(&self.presence, |this, _, event: &DropdownEvent, cx| {
            if let Some((status, _)) = STATUS_OPTIONS.get(event.0) {
                this.draft.presence = *status;
                cx.notify();
            }
        });
        let away = cx.subscribe(&self.away_after, |this, _, event: &DropdownEvent, cx| {
            if let Some(&minutes) = IDLE_MINUTES.get(event.0) {
                this.draft.away_after = minutes;
                cx.notify();
            }
        });
        let image_mode = cx.subscribe(&self.image_mode, |this, _, event: &DropdownEvent, cx| {
            match event.0 {
                0 => {
                    this.draft.low_data = true;
                    this.draft.remote_images = false;
                }
                2 => {
                    this.draft.low_data = false;
                    this.draft.remote_images = true;
                }
                _ => {
                    this.draft.low_data = false;
                    this.draft.remote_images = false;
                }
            }
            cx.notify();
        });
        let corner = cx.subscribe(&self.popup_corner, |this, _, event: &DropdownEvent, cx| {
            if let Some(&(corner, _)) = CORNERS.get(event.0) {
                this.draft.popup_corner = corner;
                cx.notify();
            }
        });
        self._choices = vec![
            theme_choice,
            chat,
            code,
            sidebar,
            follow,
            presence,
            away,
            image_mode,
            corner,
        ];
        cx.notify();
    }

    fn font_at(&self, list: &Entity<Dropdown>, cx: &mut Context<Self>) -> String {
        cx.notify();
        let at = list.read(cx).selected();
        list.read(cx)
            .item(at)
            .map(ToString::to_string)
            .unwrap_or_default()
    }

    /// Validates notification settings and emits [`PreferencesEvent::TestAlert`] when valid.
    pub fn test_alert(&mut self, cx: &mut Context<Self>) -> bool {
        if let Some(error) = test_alert_error(&self.draft) {
            self.set_feedback(error, cx);
            return false;
        }
        cx.emit(PreferencesEvent::TestAlert(Box::new(self.draft.clone())));
        self.set_feedback("Notification sent", cx);
        true
    }

    /// Emits [`PreferencesEvent::PreviewSound`] for one of the 6 sound rows.
    pub fn preview_sound(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some((_, _, cue)) = SOUNDS.get(index).copied() {
            self.preview_cue(cue, cx);
        }
    }

    fn preview_cue(&self, cue: Cue, cx: &mut Context<Self>) {
        let settings = cues::CueSettings::from(&self.draft);
        cx.emit(PreferencesEvent::PreviewSound(settings.preview(cue)));
    }

    /// Resets a single sound row to its pack default (`""`).
    pub fn reset_sound(&mut self, index: usize, cx: &mut Context<Self>) {
        if let Some((kind, _, _)) = SOUNDS.get(index).copied() {
            kind.set(&mut self.draft, String::new());
            self.build_sound_dropdown(index, cx);
            cx.notify();
        }
    }

    /// Resets all six sound selections to the pack.
    pub fn reset_all_sounds(&mut self, cx: &mut Context<Self>) {
        for (index, (kind, _, _)) in SOUNDS.iter().enumerate() {
            kind.set(&mut self.draft, String::new());
            self.build_sound_dropdown(index, cx);
        }
        self.set_feedback("Sounds reset. Apply to save.", cx);
    }

    /// Begins capturing a shortcut chord for `action` (excluding Voice keybinds).
    pub fn begin_shortcut_capture(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if VOICE_KEYBINDS.contains(&action) {
            return;
        }
        self.shortcut_capture.start(action);
        self.feedback = "Press a shortcut. Backspace clears it. Esc cancels.".into();
        window.focus(&self.shortcut_focus, cx);
        cx.notify();
    }

    /// Sets `action`'s chord in the draft, rejecting conflicts and removing default overrides.
    pub fn set_shortcut(&mut self, action: Action, chord: Chord, cx: &mut Context<Self>) -> bool {
        if VOICE_KEYBINDS.contains(&action) {
            return false;
        }
        match apply_shortcut(&mut self.draft, action, chord) {
            Ok(()) => {
                if let Some(voice) = &self.voice {
                    let draft = self.draft.clone();
                    voice.update(cx, |voice, cx| voice.sync_shortcuts(&draft, cx));
                }
                self.set_feedback("Apply to save", cx);
                true
            }
            Err(error) => {
                self.set_feedback(error, cx);
                false
            }
        }
    }

    /// Resets one shortcut row to its default chord.
    pub fn reset_shortcut(&mut self, action: Action, cx: &mut Context<Self>) {
        self.shortcut_capture.cancel();
        self.set_shortcut(action, action.default_chord(), cx);
    }

    /// Clears all custom shortcuts (including voice keybinds, matching C# `draft.Shortcuts.Clear()`).
    pub fn reset_all_shortcuts(&mut self, cx: &mut Context<Self>) {
        self.shortcut_capture.cancel();
        self.draft.shortcuts.clear();
        if let Some(voice) = &self.voice {
            let draft = self.draft.clone();
            voice.update(cx, |voice, cx| voice.sync_shortcuts(&draft, cx));
        }
        self.set_feedback("Apply to save", cx);
    }

    fn shortcut_key_down(
        &mut self,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.shortcut_capture.is_active() {
            return;
        }
        cx.stop_propagation();
        window.prevent_default();
        if event.is_held {
            return;
        }
        match self
            .shortcut_capture
            .press(&event.keystroke.key, event.keystroke.modifiers)
        {
            CaptureStep::Continue => {}
            CaptureStep::Cancel => {
                self.set_feedback(SharedString::default(), cx);
            }
            CaptureStep::Commit(action, chord) => {
                self.set_shortcut(action, chord, cx);
            }
            CaptureStep::Wait(generation) => {
                let task = cx.spawn(async move |this, cx| {
                    cx.background_executor().timer(MULTI_KEY_WINDOW).await;
                    let _ = this.update(cx, |this, cx| {
                        if let Some((action, result)) = this.shortcut_capture.commit(generation) {
                            match result {
                                Ok(chord) => {
                                    this.set_shortcut(action, chord, cx);
                                }
                                Err(err) => {
                                    this.set_feedback(err, cx);
                                }
                            }
                        }
                    });
                });
                self.shortcut_capture.set_timer(task);
            }
        }
    }

    /// Writes the draft. `false` when something in it has to be fixed first.
    pub fn apply(&mut self, cx: &mut Context<Self>) -> bool {
        self.shortcut_capture.cancel();
        let draft = self.draft.clone();
        // Both pages are checked as they would be saved, before either is: a refusal must
        // leave nothing half applied.
        let next = merged(&draft, self.store.read(cx).settings());
        let problem = match self.voice.clone() {
            Some(voice) => voice.update(cx, |voice, cx| {
                voice.sync_shortcuts(&draft, cx);
                voice.problem(&next, cx)
            }),
            None => shortcuts::conflict(&next).map(SharedString::from),
        };
        if let Some(problem) = problem {
            self.set_feedback(problem, cx);
            return false;
        }
        self.store.update(cx, |store, cx| {
            store.configure(cx, |live| *live = merged(&draft, live));
        });
        if let Some(voice) = self.voice.clone() {
            voice.update(cx, |voice, cx| voice.sync_shortcuts(&draft, cx));
            // The shell's draft goes first, then the voice page's over it.
            if !voice.update(cx, |voice, cx| voice.apply(cx)) {
                let problem = voice.read(cx).feedback().clone();
                self.set_feedback(problem, cx);
                return false;
            }
        }
        self.draft = self.store.read(cx).settings().clone();
        self.build(cx);
        self.set_feedback("Preferences applied", cx);
        true
    }

    pub fn restore_defaults(&mut self, cx: &mut Context<Self>) {
        self.shortcut_capture.cancel();
        self.draft = merged(&Settings::default(), &self.draft);
        // Window placement and the sidebar width go back to their defaults too.
        let defaults = Settings::default();
        self.draft.sidebar = defaults.sidebar;
        if self.build_voice(cx)
            && let Some(voice) = &self.voice
        {
            voice.update(cx, |voice, cx| voice.restore_defaults(cx));
        }
        self.build(cx);
        self.set_feedback("Defaults ready. Apply to confirm.", cx);
    }

    fn ok(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.apply(cx) {
            window.remove_window();
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified()
            || self.capturing_key(cx)
            || self.capturing_shortcut()
        {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" => self.cancel(window, cx),
            // A focused button or list has already used its own Enter.
            "enter" => self.ok(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        set: impl Fn(&mut Settings, bool) + 'static,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let this = cx.entity().downgrade();
        Checkbox::new(id, label, on)
            .compact()
            .on_change(move |on, _, cx| {
                let _ = this.update(cx, |this, cx| this.edit(cx, |draft| set(draft, on)));
            })
    }

    /// Like [`Self::slider`], but in half pixels.
    fn sidebar_text_slider(&self, value: f64, width: f32, cx: &mut Context<Self>) -> gpui::Div {
        let this = cx.entity().downgrade();
        let (min, max, step) = SIDEBAR_TEXT;
        let slider = Slider::new(
            "sidebar-text-size",
            "Sidebar text size",
            value as f32,
            min..=max,
        )
        .step(step)
        .width(form::slider_width(width))
        .on_change(move |value, _, cx| {
            let _ = this.update(cx, |this, cx| {
                // Keyboard steps start from the saved value, which may lie between halves.
                let size = f64::from(step_value(value, &(min..=max), step));
                this.edit(cx, |draft| draft.sidebar_size = size);
            });
        });
        form::slider_row(slider, format!("{value} px"))
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(
        &self,
        id: &'static str,
        name: &'static str,
        value: i32,
        (min, max): (i32, i32),
        step: i32,
        suffix: &'static str,
        width: f32,
        set: impl Fn(&mut Settings, i32) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let this = cx.entity().downgrade();
        let slider = Slider::new(id, name, value as f32, min as f32..=max as f32)
            .step(step as f32)
            .width(form::slider_width(width))
            .on_change(move |value, _, cx| {
                let _ = this.update(cx, |this, cx| {
                    this.edit(cx, |draft| set(draft, value.round() as i32));
                });
            });
        form::slider_row(slider, format!("{value}{suffix}"))
    }
}

impl Render for Preferences {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.settings_colors();
        let width = f32::from(window.viewport_size().width);
        let content = width - LIST - 2. * PAGE_PAD - 2.;
        let wide = form::inner_width(content) - LABEL;
        let column = form::column_inner_width(content) - COLUMN_LABEL;
        let draft = self.draft.clone();

        let pages = PAGES.map(|(name, icon)| {
            let page = Page::named(name);
            let current = page == Some(self.page);
            div()
                .id(name)
                .role(if page.is_some() {
                    Role::Tab
                } else {
                    Role::Button
                })
                .aria_label(name)
                .aria_selected(current)
                .flex()
                .flex_none()
                .items_center()
                .h(px(25.))
                .pl(px(7.))
                .border_l_2()
                .border_color(if current {
                    c.accent
                } else {
                    gpui::transparent_black()
                })
                .when(current, |this| this.bg(c.selection))
                .when(!current, |this| this.hover(move |style| style.bg(c.hover)))
                .when_some(page, |this, page| {
                    this.cursor_pointer()
                        .focusable()
                        .tab_index(0)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.show_page(page, window, cx);
                        }))
                        .on_key_down(cx.listener(move |this, event, window, cx| {
                            if crate::ui::is_activation_key(event) {
                                cx.stop_propagation();
                                this.show_page(page, window, cx);
                            }
                        }))
                })
                // Add-ons is not a page here: the row opens their window.
                .when(page.is_none(), |this| {
                    this.cursor_pointer()
                        .focusable()
                        .tab_index(0)
                        .on_click(cx.listener(|_, _, _, cx| {
                            cx.emit(PreferencesEvent::OpenAddons);
                        }))
                        .on_key_down(|event, _, cx| {
                            if crate::ui::is_activation_key(event) {
                                cx.stop_propagation();
                            }
                        })
                })
                .child(
                    div()
                        .flex_none()
                        .w(px(20.))
                        .text_color(c.faint)
                        .child(symbol(icon, px(12.), cx)),
                )
                .child(div().min_w_0().truncate().child(name))
        });

        let active_page = match self.page {
            Page::General => {
                let workspace = group(
                    "Workspace",
                    div()
                        .child(self.check(
                            "gen-restore",
                            "Restore tabs per account",
                            draft.restore,
                            |s, on| s.restore = on,
                            cx,
                        ))
                        .child(self.check(
                            "gen-connect-startup",
                            "Connect saved account at startup",
                            draft.connect_on_startup,
                            |s, on| s.connect_on_startup = on,
                            cx,
                        ))
                        .child(self.check(
                            "gen-auto-reconnect",
                            "Reconnect automatically",
                            draft.auto_reconnect,
                            |s, on| s.auto_reconnect = on,
                            cx,
                        )),
                    &c,
                );
                let tabs = group(
                    "Tabs",
                    div()
                        .child(self.check(
                            "gen-close-buttons",
                            "Show close buttons",
                            draft.close_buttons,
                            |s, on| s.close_buttons = on,
                            cx,
                        ))
                        .child(self.check(
                            "gen-strong-selection",
                            "Highlight the whole active tab",
                            draft.strong_selection,
                            |s, on| s.strong_selection = on,
                            cx,
                        ))
                        .child(self.check(
                            "gen-middle-click",
                            "Middle-click to close tabs",
                            draft.middle_click_close,
                            |s, on| s.middle_click_close = on,
                            cx,
                        ))
                        .child(self.check(
                            "gen-wheel-tabs",
                            "Switch tabs with the scroll wheel",
                            draft.cycle_with_wheel,
                            |s, on| s.cycle_with_wheel = on,
                            cx,
                        ))
                        .child(field(
                            "Tab width",
                            COLUMN_LABEL,
                            self.slider(
                                "gen-tab-width",
                                "Tab width",
                                draft.tab_width,
                                (90, 260),
                                1,
                                " px",
                                column,
                                |s, v| s.tab_width = v,
                                cx,
                            ),
                        )),
                    &c,
                );
                let window_group = group(
                    "Window",
                    div()
                        .child(self.check(
                            "gen-remember-size",
                            "Remember window size",
                            draft.remember_size,
                            |s, on| s.remember_size = on,
                            cx,
                        ))
                        .children((!frame::is_wayland(cx)).then(|| {
                            self.check(
                                "gen-topmost",
                                "Always on top",
                                draft.topmost,
                                |s, on| s.topmost = on,
                                cx,
                            )
                        }))
                        .children((!frame::is_wayland(cx)).then(|| {
                            self.check(
                                "gen-minimize-tray",
                                "Minimize to tray",
                                draft.minimize_to_tray,
                                |s, on| s.minimize_to_tray = on,
                                cx,
                            )
                        }))
                        .children(frame::can_hide(window).then(|| {
                            // Wayland has no way off the screen but minimizing.
                            let label = if frame::is_wayland(cx) {
                                "Close button minimizes"
                            } else {
                                "Close to tray"
                            };
                            self.check(
                                "gen-close-tray",
                                label,
                                draft.close_to_tray,
                                |s, on| s.close_to_tray = on,
                                cx,
                            )
                        })),
                    &c,
                );
                let scrolling = group(
                    "Scrolling",
                    div()
                        .child(field("Auto-scroll", COLUMN_LABEL, self.follow.clone()))
                        .child(self.check(
                            "gen-auto-history",
                            "Load history at the top",
                            draft.auto_history,
                            |s, on| s.auto_history = on,
                            cx,
                        ))
                        .child(field(
                            "Wheel speed",
                            COLUMN_LABEL,
                            self.slider(
                                "gen-wheel-speed",
                                "Wheel speed",
                                draft.wheel_speed,
                                (25, 400),
                                5,
                                "%",
                                column,
                                |s, v| s.wheel_speed = v,
                                cx,
                            ),
                        ))
                        .child(self.check(
                            "gen-invert-wheel",
                            "Invert wheel in chat",
                            draft.invert_wheel,
                            |s, on| s.invert_wheel = on,
                            cx,
                        )),
                    &c,
                );
                let updates = group(
                    "Updates",
                    div()
                        .child(div().text_size(px(12.)).text_color(c.faint).child(format!(
                            "Houki {} · {}",
                            env!("CARGO_PKG_VERSION"),
                            self.install_kind.summary()
                        )))
                        .when(self.install_kind.supports_auto_check(), |this| {
                            let toggle = self.check(
                                "gen-auto-updates",
                                "Check for updates automatically",
                                draft.check_for_updates.0,
                                |s, on| s.check_for_updates.0 = on,
                                cx,
                            );
                            this.child(
                                div()
                                    .debug_selector(|| "gen-auto-updates".into())
                                    .child(toggle),
                            )
                        })
                        .when(self.install_kind.is_nix(), |this| {
                            this.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(c.faint)
                                    .child("Updates are managed by Nix."),
                            )
                        })
                        .child(
                            div()
                                .flex()
                                .pt(px(2.))
                                .debug_selector(|| "gen-check-updates".into())
                                .child(
                                    Button::new("gen-check-updates", "Check for updates…")
                                        .compact()
                                        .on_click(cx.listener(|_, _, _, cx| {
                                            cx.emit(PreferencesEvent::CheckForUpdates)
                                        })),
                                ),
                        ),
                    &c,
                );
                form::page("general")
                    .child(form::columns(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(workspace)
                            .child(tabs)
                            .child(window_group),
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(scrolling)
                            .child(updates),
                    ))
                    .into_any_element()
            }
            Page::Appearance => {
                let style = group(
                    "Style",
                    div()
                        .child(field("Theme", LABEL, self.theme.clone()))
                        .child(field(
                            "Window opacity",
                            LABEL,
                            self.slider(
                                "window-opacity",
                                "Window opacity",
                                draft.effective_window_opacity(),
                                (20, 100),
                                1,
                                "%",
                                wide,
                                Settings::set_window_opacity,
                                cx,
                            ),
                        )),
                    &c,
                );
                let fonts = group(
                    "Fonts",
                    div()
                        .child(field("Chat", LABEL, self.chat.clone()))
                        .child(field("Code", LABEL, self.code.clone()))
                        .child(field("Sidebar", LABEL, self.sidebar_font.clone()))
                        .child(field(
                            "Message text size",
                            LABEL,
                            self.slider(
                                "text-size",
                                "Message text size",
                                draft.size,
                                (10, 24),
                                1,
                                " px",
                                wide,
                                |s, v| s.size = v,
                                cx,
                            ),
                        ))
                        .child(field(
                            "Sidebar text size",
                            LABEL,
                            self.sidebar_text_slider(draft.sidebar_size, wide, cx),
                        ))
                        .child(field(
                            "Sidebar row height",
                            LABEL,
                            self.slider(
                                "row-height",
                                "Sidebar row height",
                                draft.sidebar_height,
                                (20, 36),
                                1,
                                " px",
                                wide,
                                |s, v| s.sidebar_height = v,
                                cx,
                            ),
                        )),
                    &c,
                );
                let view = group(
                    "View",
                    div()
                        .child(self.check(
                            "show-sidebar",
                            "Show sidebar",
                            draft.show_sidebar,
                            |s, on| s.show_sidebar = on,
                            cx,
                        ))
                        .child(self.check(
                            "show-members",
                            "Show member list",
                            draft.show_member_list,
                            |s, on| s.show_member_list = on,
                            cx,
                        ))
                        .child(self.check(
                            "minimal-members",
                            "Minimal member list",
                            draft.minimal_members,
                            |s, on| s.minimal_members = on,
                            cx,
                        ))
                        .child(self.check(
                            "show-tabs",
                            "Show tab bar",
                            draft.show_tabs,
                            |s, on| s.show_tabs = on,
                            cx,
                        ))
                        .child(self.check(
                            "show-status",
                            "Show status bar",
                            draft.show_status,
                            |s, on| s.show_status = on,
                            cx,
                        ))
                        .child(self.check(
                            "quick-actions",
                            "Quick actions on hover",
                            draft.quick_actions,
                            |s, on| s.quick_actions = on,
                            cx,
                        )),
                    &c,
                );
                let density = group(
                    "Density",
                    div()
                        .child(self.check(
                            "compact",
                            "Compact messages",
                            draft.compact,
                            |s, on| s.compact = on,
                            cx,
                        ))
                        .child(field(
                            "Extra spacing",
                            COLUMN_LABEL,
                            self.slider(
                                "extra-spacing",
                                "Extra spacing",
                                draft.extra_spacing,
                                (0, 16),
                                1,
                                " px",
                                column,
                                |s, v| s.extra_spacing = v,
                                cx,
                            ),
                        )),
                    &c,
                );
                form::page("appearance")
                    .child(style)
                    .child(fonts)
                    .child(form::columns(view, density))
                    .into_any_element()
            }
            Page::Messages => {
                let people = group(
                    "People",
                    div()
                        .child(self.check(
                            "msg-avatars",
                            "Show avatars in chat",
                            draft.avatars,
                            |s, on| s.avatars = on,
                            cx,
                        ))
                        .child(field(
                            "Avatar size",
                            COLUMN_LABEL,
                            self.slider(
                                "msg-avatar-size",
                                "Avatar size",
                                draft.avatar_size,
                                (16, 64),
                                1,
                                " px",
                                column,
                                |s, v| s.avatar_size = v,
                                cx,
                            ),
                        ))
                        .child(self.check(
                            "msg-round-avatars",
                            "Round chat avatars",
                            draft.round_avatars,
                            |s, on| s.round_avatars = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-dm-avatars",
                            "DM avatars in sidebar",
                            draft.dm_avatars,
                            |s, on| s.dm_avatars = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-name-colors",
                            "Color author names",
                            draft.name_colors,
                            |s, on| s.name_colors = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-nicknames",
                            "Use server nicknames",
                            draft.nicknames,
                            |s, on| s.nicknames = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-presence-dots",
                            "Show status dots",
                            draft.presence_dots,
                            |s, on| s.presence_dots = on,
                            cx,
                        )),
                    &c,
                );
                let chat = group(
                    "Chat",
                    div()
                        .child(self.check(
                            "msg-timestamps",
                            "Show timestamps",
                            draft.timestamps,
                            |s, on| s.timestamps = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-clock24",
                            "Use 24-hour timestamps",
                            draft.clock24,
                            |s, on| s.clock24 = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-seconds",
                            "Include seconds",
                            draft.seconds,
                            |s, on| s.seconds = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-markdown",
                            "Format Markdown and code",
                            draft.markdown,
                            |s, on| s.markdown = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-reactions",
                            "Show reactions",
                            draft.show_reactions,
                            |s, on| s.show_reactions = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-large-emoji",
                            "Enlarge emoji-only messages",
                            draft.large_emoji,
                            |s, on| s.large_emoji = on,
                            cx,
                        ))
                        .child(field(
                            "Emoji size",
                            COLUMN_LABEL,
                            self.slider(
                                "msg-emoji-size",
                                "Emoji size",
                                draft.emoji_size,
                                (16, 48),
                                1,
                                " px",
                                column,
                                |s, v| s.emoji_size = v,
                                cx,
                            ),
                        )),
                    &c,
                );
                let media = group(
                    "Media",
                    div()
                        .child(self.check(
                            "msg-images",
                            "Show images in chat",
                            draft.images,
                            |s, on| s.images = on,
                            cx,
                        ))
                        .child(field(
                            "Image width",
                            COLUMN_LABEL,
                            self.slider(
                                "msg-image-width",
                                "Image width",
                                draft.image_width,
                                (160, 640),
                                1,
                                " px",
                                column,
                                |s, v| s.image_width = v,
                                cx,
                            ),
                        ))
                        .child(self.check(
                            "msg-embeds",
                            "Show link previews",
                            draft.embeds,
                            |s, on| s.embeds = on,
                            cx,
                        )),
                    &c,
                );
                let composer = group(
                    "Composer",
                    div()
                        .child(self.check(
                            "msg-ctrl-send",
                            "Require Ctrl+Enter to send",
                            draft.ctrl_send,
                            |s, on| s.ctrl_send = on,
                            cx,
                        ))
                        .child(self.check(
                            "msg-newline-code",
                            "Newline in code blocks",
                            draft.newline_in_code,
                            |s, on| s.newline_in_code = on,
                            cx,
                        )),
                    &c,
                );
                form::page("messages")
                    .child(form::columns(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(people)
                            .child(chat),
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.))
                            .child(media)
                            .child(composer),
                    ))
                    .into_any_element()
            }
            Page::Privacy => {
                let addons = group(
                    "Add-ons",
                    div().child(
                        div().flex().pl(px(6.)).child(
                            Button::new("priv-configure-addons", "Configure add-ons…")
                                .compact()
                                .tooltip(
                                    "Message logger, silent messages, anonymized uploads and more.",
                                )
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(PreferencesEvent::OpenAddons);
                                })),
                        ),
                    ),
                    &c,
                );
                let discord = group(
                    "Discord",
                    div()
                        .child(field("Your status", LABEL, self.presence.clone()))
                        .children(
                            (!crate::shell::idle::unsupported())
                                .then(|| field("Idle after", LABEL, self.away_after.clone())),
                        )
                        .child(self.check(
                            "priv-show-typing",
                            "Show typing indicators",
                            draft.show_typing,
                            |s, on| s.show_typing = on,
                            cx,
                        ))
                        .child(self.check(
                            "priv-report-typing",
                            "Share my typing status",
                            draft.report_typing,
                            |s, on| s.report_typing = on,
                            cx,
                        ))
                        .child(self.check(
                            "priv-report-read",
                            "Mark messages read on Discord too",
                            draft.report_read.0,
                            |s, on| s.report_read.0 = on,
                            cx,
                        )),
                    &c,
                );
                let activity = group(
                    "Activity",
                    div()
                        .child(
                            self.check(
                                "priv-share-rich-presence",
                                "Share activity from games and apps",
                                draft.share_rich_presence.0,
                                |s, on| s.share_rich_presence.0 = on,
                                cx,
                            )
                            .tooltip("Let local games and apps show your activity on Discord."),
                        )
                        .child(
                            self.check(
                                "priv-share-detected-games",
                                "Detect running games",
                                draft.share_detected_games.0,
                                |s, on| s.share_detected_games.0 = on,
                                cx,
                            )
                            .tooltip("Show the game you’re playing in your Discord status."),
                        )
                        .child(
                            self.check(
                                "priv-share-spotify",
                                "Share Spotify",
                                draft.share_spotify.0,
                                |s, on| s.share_spotify.0 = on,
                                cx,
                            )
                            .tooltip("Show your Spotify track and let others listen along."),
                        ),
                    &c,
                );
                let local = group(
                    "On this PC",
                    div()
                        .child(self.check(
                            "priv-hide-title",
                            "Hide chat titles",
                            draft.hide_title,
                            |s, on| s.hide_title = on,
                            cx,
                        ))
                        .child(self.check(
                            "priv-remember-read",
                            "Remember read positions",
                            draft.remember_read,
                            |s, on| s.remember_read = on,
                            cx,
                        ))
                        .child(field("Image downloads", LABEL, self.image_mode.clone())),
                    &c,
                );
                form::page("privacy")
                    .child(addons)
                    .child(discord)
                    .child(activity)
                    .child(local)
                    .into_any_element()
            }
            Page::Notifications => {
                let delivery = group(
                    "Delivery",
                    div()
                        .child(self.check(
                            "notif-dm",
                            "Direct Messages",
                            draft.notify_direct_messages,
                            |s, on| {
                                s.notify_direct_messages = on;
                                if on {
                                    s.notify = Alerts::MentionsAndDms;
                                }
                            },
                            cx,
                        ))
                        .child(self.check(
                            "notif-mentions",
                            "Direct mentions and replies",
                            draft.notify_mentions,
                            |s, on| {
                                s.notify_mentions = on;
                                if on {
                                    s.notify = Alerts::MentionsAndDms;
                                }
                            },
                            cx,
                        ))
                        .child(self.check(
                            "notif-roles",
                            "Role mentions",
                            draft.notify_roles.0,
                            |s, on| {
                                s.notify_roles.0 = on;
                                if on {
                                    s.notify = Alerts::MentionsAndDms;
                                }
                            },
                            cx,
                        ))
                        .child(self.check(
                            "notif-everyone",
                            "@everyone and @here",
                            draft.notify_everyone,
                            |s, on| {
                                s.notify_everyone = on;
                                if on {
                                    s.notify = Alerts::MentionsAndDms;
                                }
                            },
                            cx,
                        ))
                        .child(self.check(
                            "notif-server",
                            "Other server messages",
                            draft.notify_server_messages,
                            |s, on| {
                                s.notify_server_messages = on;
                                if on {
                                    s.notify = Alerts::MentionsAndDms;
                                }
                            },
                            cx,
                        ))
                        .child(self.check(
                            "notif-favorites",
                            "Favorite servers only",
                            draft.notify_favorites_only.0,
                            |s, on| s.notify_favorites_only.0 = on,
                            cx,
                        ))
                        .child(self.check(
                            "notif-when-focused",
                            "Notify while Houki is focused",
                            draft.notify_when_focused,
                            |s, on| s.notify_when_focused = on,
                            cx,
                        ))
                        .child(self.check(
                            "notif-tray",
                            crate::shell::alerts::DESKTOP_NOTIFICATION,
                            draft.tray_notify,
                            |s, on| s.tray_notify = on,
                            cx,
                        ))
                        .child(self.check(
                            "notif-sound",
                            "Sound",
                            draft.notify_sound,
                            |s, on| s.notify_sound = on,
                            cx,
                        ))
                        .child(self.check(
                            "notif-popup",
                            "In-app popup",
                            draft.popup,
                            |s, on| s.popup = on,
                            cx,
                        ))
                        .child(field(
                            "Popup corner",
                            COLUMN_LABEL,
                            self.popup_corner.clone(),
                        ))
                        .children(frame::can_flash(cx).then(|| {
                            self.check(
                                "notif-flash",
                                "Flash taskbar",
                                draft.flash,
                                |s, on| s.flash = on,
                                cx,
                            )
                        }))
                        .child(self.check(
                            "notif-none",
                            "Mute all notifications",
                            draft.notify_none,
                            |s, on| s.notify_none = on,
                            cx,
                        ))
                        .child(self.check(
                            "notif-preview",
                            "Show sender and message",
                            draft.show_preview,
                            |s, on| s.show_preview = on,
                            cx,
                        ))
                        .child(
                            div().flex().pt(px(7.)).child(
                                Button::new("notif-test", "Test notification")
                                    .compact()
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.test_alert(cx);
                                    })),
                            ),
                        ),
                    &c,
                );

                let overrides = SOUNDS
                    .iter()
                    .any(|(kind, _, _)| !kind.value(&draft).is_empty());
                let pack_bar = div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .child(div().flex_1().child("Sound pack"))
                    .child(
                        Button::new("sounds-open", "Open folder")
                            .compact()
                            .padding_x(px(5.))
                            .tooltip(concat!(
                                "Use .wav files named ping, mention, join, leave, disconnect, ",
                                "mute, unmute, deafen, undeafen, incoming or outgoing. ",
                                "One folder per pack."
                            ))
                            .on_click(cx.listener(|this, _, _, cx| this.open_sounds(cx))),
                    )
                    .child(
                        Button::new("sounds-refresh", "Refresh")
                            .compact()
                            .padding_x(px(5.))
                            .on_click(cx.listener(|this, _, _, cx| this.scan_packs(cx))),
                    );
                let mut sounds_body = div()
                    .child(pack_bar)
                    .children(self.sound_controls.pack.clone())
                    .when(overrides, |body| {
                        body.child(
                            div()
                                .text_color(c.faint)
                                .child("Overrides below take priority."),
                        )
                    })
                    .child(field(
                        "Sound volume",
                        COLUMN_LABEL,
                        self.slider(
                            "notif-volume",
                            "Sound volume",
                            draft.sound_volume,
                            (0, 100),
                            5,
                            "%",
                            column,
                            |s, v| s.sound_volume = v,
                            cx,
                        ),
                    ));
                for (index, (kind, label, cue)) in SOUNDS.into_iter().enumerate() {
                    let row_id = kind.id();
                    let check_id: SharedString = format!("sound-enable-{row_id}").into();
                    let reset_id: SharedString = format!("sound-reset-{row_id}").into();
                    let browse_id: SharedString = format!("sound-browse-{row_id}").into();
                    let test_id: SharedString = format!("sound-test-{row_id}").into();
                    sounds_body = sounds_body.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .pt(px(2.))
                            .pb(px(4.))
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(
                                        div().flex_1().min_w_0().child(
                                            Checkbox::new(check_id, label, kind.enabled(&draft))
                                                .compact()
                                                .on_change({
                                                    let this = cx.entity().downgrade();
                                                    move |on, _, cx| {
                                                        let _ = this.update(cx, |this, cx| {
                                                            this.edit(cx, |d| kind.enable(d, on));
                                                        });
                                                    }
                                                }),
                                        ),
                                    )
                                    .child(
                                        Button::new(reset_id, "Reset")
                                            .compact()
                                            .min_width(px(44.))
                                            .tooltip("Use the pack sound")
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.reset_sound(index, cx);
                                            })),
                                    ),
                            )
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(4.))
                                    .child(
                                        div().flex_1().min_w_0().child(self.sounds[index].clone()),
                                    )
                                    .child(
                                        Button::new(browse_id, "Browse…")
                                            .compact()
                                            .min_width(px(58.))
                                            .padding_x(px(6.))
                                            .height(px(26.))
                                            .on_click(cx.listener(move |this, _, _, cx| {
                                                this.browse_sound(index, cx);
                                            })),
                                    )
                                    .child(
                                        div()
                                            .flex()
                                            .flex_none()
                                            .debug_selector(move || cue.name().into())
                                            .child(
                                                Button::new(test_id, "Test")
                                                    .tooltip(format!("Play: {}", cue.label()))
                                                    .compact()
                                                    .min_width(px(40.))
                                                    .height(px(26.))
                                                    .on_click(cx.listener(
                                                        move |this, _, _, cx| {
                                                            this.preview_sound(index, cx);
                                                        },
                                                    )),
                                            ),
                                    ),
                            ),
                    );
                }
                sounds_body = sounds_body.child(self.check(
                    "sound-enable-mute",
                    "Mute and deafen sounds",
                    draft.mute_sounds.0,
                    |s, on| {
                        s.mute_sounds.0 = on;
                        if on {
                            s.voice_sounds = true;
                        }
                    },
                    cx,
                ));
                sounds_body = sounds_body.child(
                    div().flex().pt(px(8.)).child(
                        Button::new("sound-reset-all", "Reset overrides")
                            .compact()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reset_all_sounds(cx);
                            })),
                    ),
                );
                let sounds_group = group("Sounds", sounds_body, &c);
                let mut tests = div().flex().flex_wrap().gap(px(4.));
                for cue in EXTRA_PREVIEWS {
                    tests = tests.child(
                        div()
                            .flex()
                            .flex_none()
                            .debug_selector(move || cue.name().into())
                            .child(
                                Button::new(
                                    SharedString::from(format!("sound-test-{}", cue.name())),
                                    cue.label(),
                                )
                                .compact()
                                .padding_x(px(6.))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.preview_cue(cue, cx)),
                                ),
                            ),
                    );
                }
                let extra = group("Test sounds", div().child(tests), &c);
                form::page("notifications")
                    .track_scroll(&self.notifications)
                    .child(form::columns(
                        form::column().child(delivery).child(extra),
                        sounds_group,
                    ))
                    .into_any_element()
            }
            Page::Voice => match self.voice.clone() {
                Some(voice) => div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .child(voice)
                    .into_any_element(),
                None => form::page("voice-empty").into_any_element(),
            },
            Page::Shortcuts => {
                let button_width = (form::inner_width(content) - LABEL - 68. - 12.).max(132.);
                let mut rows = div();
                for &action in Action::ALL {
                    if VOICE_KEYBINDS.contains(&action) {
                        continue;
                    }
                    let current = action.chord(&draft);
                    let recording = self.shortcut_capture.active_action() == Some(action);
                    let label = if recording {
                        SharedString::from("Press a shortcut…")
                    } else {
                        let text = current.to_string();
                        if text.is_empty() {
                            SharedString::from("Unassigned")
                        } else {
                            SharedString::from(text)
                        }
                    };
                    let is_default = current == action.default_chord();
                    let key_id: SharedString = format!("shortcut-key-{}", action.id()).into();
                    let reset_id: SharedString = format!("shortcut-reset-{}", action.id()).into();
                    rows = rows.child(
                        div()
                            .flex()
                            .items_center()
                            .py(px(1.))
                            .gap(px(6.))
                            .child(div().flex_none().w(px(LABEL)).child(action.label()))
                            .child(
                                Button::new(key_id, label)
                                    .width(px(button_width))
                                    .compact()
                                    .toggled(recording)
                                    .tooltip(
                                        "Click to set a shortcut. Backspace clears it. Esc cancels.",
                                    )
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.begin_shortcut_capture(action, window, cx);
                                    })),
                            )
                            .child(
                                Button::new(reset_id, "Reset")
                                    .compact()
                                    .width(px(68.))
                                    .disabled(is_default)
                                    .tooltip("Reset to default")
                                    .on_click(cx.listener(move |this, _, _, cx| {
                                        this.reset_shortcut(action, cx);
                                    })),
                            ),
                    );
                }
                rows = rows.child(
                    div().flex().pt(px(8.)).child(
                        Button::new("shortcuts-reset-all", "Reset all shortcuts")
                            .compact()
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.reset_all_shortcuts(cx);
                            })),
                    ),
                );
                form::page("shortcuts")
                    .track_focus(&self.shortcut_focus)
                    .capture_key_down(cx.listener(Self::shortcut_key_down))
                    .child(group("Keyboard shortcuts", rows, &c))
                    .into_any_element()
            }
        };

        let footer = form::footer(
            self.feedback.clone(),
            |this: &mut Self, _, cx| this.restore_defaults(cx),
            Self::ok,
            Self::cancel,
            |this, _, cx| {
                this.apply(cx);
            },
            cx,
        );

        let body = div()
            .id("preferences")
            .flex()
            .flex_col()
            .size_full()
            .text_size(TEXT)
            .line_height(form::LINE)
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(
                        div()
                            .id("preference-pages")
                            .role(Role::TabList)
                            .aria_label("Preference pages")
                            .flex()
                            .flex_col()
                            .flex_none()
                            .w(px(LIST))
                            .pt(px(8.))
                            .gap(px(0.))
                            .bg(c.base)
                            .border_r_1()
                            .border_color(c.line)
                            .children(pages),
                    )
                    .child(active_page),
            )
            .child(footer);

        let scale = window.scale_factor();
        let mut frame = Frame::new("Preferences - Houki", &self.focus, body)
            .icon(art::icon(cx, (16. * scale).round() as u32));
        if let Some(active) = self.active {
            frame = frame.active(active);
        }
        div()
            .size_full()
            .on_key_down(cx.listener(Self::key))
            .child(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_state::shortcuts::{Key, Mods};
    use gpui::TestAppContext;
    use std::cell::RefCell;

    fn setup(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::install(cx, Default::default(), false);
            crate::ui::init(cx);
        });
    }

    #[test]
    fn themes_carry_the_csharp_names() {
        let all = themes();
        assert_eq!(all.len(), palette::Palette::ALL.len() * 2);
        let name = |palette, light| {
            all.iter()
                .find(|t| t.0 == palette && t.1 == light)
                .map(|t| t.2.as_str())
        };
        use palette::Palette;
        assert_eq!(
            name(Palette::Catppuccin, false),
            Some("Catppuccin Mocha (Dark)")
        );
        assert_eq!(
            name(Palette::RosePine, true),
            Some("Rosé Pine Dawn (Light)")
        );
        assert_eq!(name(Palette::Nord, false), Some("Nord (Dark)"));
    }

    #[test]
    fn apply_keeps_what_the_client_owns() {
        let mut live = Settings {
            sidebar: 301.,
            sound_volume: 42,
            ping_sound: "cue:Join".into(),
            ..Settings::default()
        };
        live.profile_mut("demo").tabs = vec!["studio/general".into()];
        let draft = Settings {
            light: true,
            sidebar: 200.,
            sound_volume: 80,
            ping_sound: "cue:Mention".into(),
            ..Settings::default()
        };
        let next = merged(&draft, &live);
        assert!(next.light);
        assert_eq!(next.sidebar, 301.);
        assert_eq!(next.profiles, live.profiles);
        // Notifications now owns sounds and volume, so Apply writes the draft values.
        assert_eq!(next.sound_volume, 80);
        assert_eq!(next.ping_sound, "cue:Mention");
    }

    #[test]
    fn the_sidebar_text_slider_offers_ten_to_eighteen_in_halves() {
        use crate::ui::step_value;
        let (min, max, step) = SIDEBAR_TEXT;
        assert_eq!((min, max, step), (10., 18., 0.5));
        assert_eq!(step_value(12.6, &(min..=max), step), 12.5);
        assert_eq!(step_value(40., &(min..=max), step), 18.);
    }

    #[test]
    fn page_named_covers_all_eight_entries() {
        for (name, _) in PAGES {
            // The Add-ons row opens their window instead.
            assert_eq!(Page::named(name).is_none(), name == "Add-ons", "{name}");
        }
        assert_eq!(Page::named("Unknown"), None);
    }

    #[gpui::test]
    fn browse_sound_uses_one_native_prompt_and_keeps_the_old_choice_on_failure(
        cx: &mut TestAppContext,
    ) {
        setup(cx);
        let store = cx.new(|_| Store::demo(Settings::default(), None));
        let (prefs, cx) = cx.add_window_view(|window, cx| Preferences::new(store, window, cx));
        prefs.update(cx, |p, cx| p.browse_sound(0, cx));
        assert!(!cx.did_prompt_for_paths());
        prefs.update(cx, |p, cx| {
            p.enable_native_sounds();
            p.browse_sound(1, cx);
            p.browse_sound(0, cx);
        });
        cx.simulate_path_prompt_response(|options| {
            assert!(options.files && !options.directories && !options.multiple);
            Some(vec![r"C:\audio\rose.WAV".into()])
        });
        assert!(!cx.did_prompt_for_paths());
        cx.run_until_parked();
        for (answer, message) in [
            (None, ""),
            (Some("bad.ogg"), "Choose a .wav file."),
            (
                Some(r"\\server\share\sound.wav"),
                "Choose a local .wav file with a valid path.",
            ),
        ] {
            prefs.update(cx, |p, cx| p.browse_sound(1, cx));
            cx.simulate_path_prompt_response(|_| answer.map(|path| vec![path.into()]));
            cx.run_until_parked();
            prefs.read_with(cx, |p, _| {
                assert_eq!(p.draft.mention_sound, r"C:\audio\rose.WAV");
                assert!(p.draft.ping_sound.is_empty());
                assert_eq!(p.feedback().as_ref(), message);
            });
        }
        prefs.update(cx, |p, cx| {
            p.set_sound_picker(Rc::new(|_| Err(())));
            p.browse_sound(1, cx);
            assert_eq!(p.feedback().as_ref(), "File picker unavailable.");
            assert_eq!(p.draft.mention_sound, r"C:\audio\rose.WAV");
        });
    }

    #[gpui::test]
    fn notifications_preview_the_draft_pack_before_apply(cx: &mut TestAppContext) {
        use cues::SoundPack;
        setup(cx);
        let store = cx.new(|_| {
            Store::demo(
                Settings {
                    notify_none: true,
                    notify_sound: false,
                    ring_sounds: false,
                    voice_sounds: false,
                    mute_sounds: aaacord_state::settings::DefaultOn(false),
                    presence: UserStatus::DoNotDisturb,
                    ping_sound: "cue:Join".into(),
                    ..Default::default()
                },
                None,
            )
        });
        let (prefs, cx) =
            cx.add_window_view(|window, cx| Preferences::new(store.clone(), window, cx));
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&prefs, move |_, event: &PreferencesEvent, _| {
                if let PreferencesEvent::PreviewSound(s) = event {
                    seen.borrow_mut().push(s.clone());
                }
            })
        });
        let packs = prefs.read_with(cx, |p, _| p.sound_controls.pack.clone().unwrap());
        packs.update(cx, |_, cx| cx.emit(DropdownEvent(3)));
        cx.run_until_parked();
        prefs.update(cx, |p, cx| {
            assert_eq!(p.draft.sound_pack, SoundPack::Messenger);
            assert_eq!(p.draft.ping_sound, "cue:Join");
            p.draft.sound_volume = 37;
            p.preview_sound(0, cx);
            p.reset_sound(0, cx);
            for i in 0..SOUNDS.len() {
                p.preview_sound(i, cx);
            }
            for cue in EXTRA_PREVIEWS {
                p.preview_cue(cue, cx);
            }
            p.draft.sound_volume = 0;
            p.preview_sound(2, cx);
        });
        cx.run_until_parked();
        let events = events.borrow();
        assert_eq!(events.len(), 13);
        assert_eq!(events[0].as_ref().unwrap().cue, Cue::Join);
        assert!(events[12].is_none());
        for (sound, cue) in events[1..12].iter().zip([
            Cue::Ping,
            Cue::Mention,
            Cue::Join,
            Cue::Leave,
            Cue::Disconnect,
            Cue::Incoming,
            Cue::Outgoing,
            Cue::Mute,
            Cue::Unmute,
            Cue::Deafen,
            Cue::Undeafen,
        ]) {
            let sound = sound.as_ref().unwrap();
            assert_eq!(
                sound.wav(),
                cues::builtin_wave(&SoundPack::Messenger, cue, 37)
            );
        }
        assert_eq!(
            store.read_with(cx, |s, _| s.settings().sound_pack.clone()),
            SoundPack::Houki
        );
        assert!(prefs.update(cx, |p, cx| p.apply(cx)));
        assert_eq!(
            store.read_with(cx, |s, _| s.settings().sound_pack.clone()),
            SoundPack::Messenger
        );
    }

    #[cfg(debug_assertions)]
    #[gpui::test]
    fn every_preview_button_fits_and_plays_at_both_window_sizes(cx: &mut TestAppContext) {
        setup(cx);
        let store = cx.new(|_| Store::demo(Settings::default(), None));
        let (prefs, cx) = cx.add_window_view(|window, cx| Preferences::new(store, window, cx));
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let _sub = cx.update(|window, cx| {
            prefs.update(cx, |p, cx| p.show_page(Page::Notifications, window, cx));
            cx.subscribe(&prefs, move |_, event: &PreferencesEvent, _| {
                if let PreferencesEvent::PreviewSound(Some(sound)) = event {
                    seen.borrow_mut().push(sound.cue);
                }
            })
        });
        for (width, height) in [(706., 580.), (655., 390.)] {
            cx.simulate_resize(gpui::size(px(width), px(height)));
            cx.run_until_parked();
            let scroll = prefs.read_with(cx, |p, _| p.notifications.clone());
            for cue in Cue::ALL {
                let bounds = cx.debug_bounds(cue.name()).expect("preview button");
                let viewport = scroll.bounds();
                if !viewport.contains(&bounds.center()) {
                    prefs.update(cx, |_, cx| {
                        if bounds.top() < viewport.top() {
                            scroll.set_offset(Default::default());
                        } else {
                            scroll.scroll_to_bottom();
                        }
                        cx.notify();
                    });
                    cx.run_until_parked();
                }
                let bounds = cx.debug_bounds(cue.name()).unwrap();
                assert!(
                    bounds.left() >= viewport.left() && bounds.right() <= viewport.right(),
                    "{cue:?} {bounds:?}"
                );
                cx.simulate_click(bounds.center(), gpui::Modifiers::none());
                cx.run_until_parked();
                assert_eq!(
                    events.borrow_mut().pop(),
                    Some(cue),
                    "{cue:?} at {width}x{height}"
                );
            }
        }
    }

    #[gpui::test]
    fn refresh_finds_the_demo_folder_and_keeps_a_missing_selection(cx: &mut TestAppContext) {
        use cues::SoundPack;
        setup(cx);
        let temp = std::env::temp_dir().join(format!("houki-prefs-packs-{}", std::process::id()));
        let dir = temp.join("sounds").join("Keys");
        std::fs::create_dir_all(&dir).unwrap();
        let store = cx.new(|_| {
            Store::demo(
                Settings {
                    sound_pack: SoundPack::Folder("Keys".into()),
                    ..Default::default()
                },
                Some(temp.join("workspace.json")),
            )
        });
        let (prefs, cx) = cx.add_window_view(|window, cx| Preferences::new(store, window, cx));
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| p.show_page(Page::Notifications, window, cx))
        });
        for missing in [false, true] {
            if missing {
                std::fs::remove_dir_all(&temp).unwrap();
                prefs.update(cx, |p, cx| p.scan_packs(cx));
            }
            cx.run_until_parked();
            prefs.read_with(cx, |p, cx| {
                let list = p.sound_controls.pack.as_ref().unwrap().read(cx);
                assert_eq!(list.selected(), 5);
                assert_eq!(
                    list.item(5).unwrap().as_ref(),
                    if missing { "Keys (missing)" } else { "Keys" }
                );
                assert_eq!(p.draft.sound_pack, SoundPack::Folder("Keys".into()));
                assert_eq!(p.draft.sounds_dir.as_ref().unwrap(), dir.parent().unwrap());
            });
        }
    }

    #[gpui::test]
    fn notifications_test_alert_validation_and_sound_controls(cx: &mut TestAppContext) {
        setup(cx);
        let store = cx.new(|_| Store::demo(Settings::default(), None));
        let (prefs, cx) =
            cx.add_window_view(|window, cx| Preferences::new(store.clone(), window, cx));
        let events = Rc::new(RefCell::new(Vec::new()));
        let seen = events.clone();
        let _sub = cx.update(|_, cx| {
            cx.subscribe(&prefs, move |_, event: &PreferencesEvent, _| {
                seen.borrow_mut().push(event.clone());
            })
        });

        // NotifyNone blocks test alert.
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| d.notify_none = true);
            assert!(!p.test_alert(cx));
            assert_eq!(p.feedback().as_ref(), "Notifications are muted.");
        });
        // No trigger enabled blocks test alert.
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| {
                d.notify_none = false;
                d.notify_server_messages = false;
                d.notify_direct_messages = false;
                d.notify_everyone = false;
                d.notify_mentions = false;
            });
            assert!(!p.test_alert(cx));
            assert_eq!(
                p.feedback().as_ref(),
                "Choose which messages trigger alerts."
            );
        });
        // No delivery mechanism blocks test alert.
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| {
                d.notify_mentions = true;
                d.tray_notify = false;
                d.notify_sound = false;
                d.popup = false;
                d.flash = false;
            });
            assert!(!p.test_alert(cx));
            assert_eq!(p.feedback().as_ref(), "Choose how to receive alerts.");
        });
        // Valid draft emits TestAlert.
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| {
                d.notify_sound = true;
                d.sound_volume = 65;
            });
            assert!(p.test_alert(cx));
            assert_eq!(p.feedback().as_ref(), "Notification sent");
        });
        assert!(matches!(
            events.borrow().last(),
            Some(PreferencesEvent::TestAlert(s)) if s.sound_volume == 65
        ));

        // Sound picker (injected safe fake), preview, single reset, and reset all.
        prefs.update(cx, |p, cx| {
            p.set_sound_picker(Rc::new(|_| Ok(Some(r"C:\sounds\ping.wav".into()))));
            p.browse_sound(0, cx);
            assert_eq!(p.draft().ping_sound, r"C:\sounds\ping.wav");
            p.preview_sound(0, cx);
            p.edit(cx, |d| d.join_sound = "cue:Leave".into());
            p.reset_sound(0, cx);
            assert_eq!(p.draft().ping_sound, "");
            assert_eq!(p.draft().join_sound, "cue:Leave");
            p.reset_all_sounds(cx);
            assert_eq!(p.draft().join_sound, "");
            assert_eq!(p.feedback().as_ref(), "Sounds reset. Apply to save.");
        });
        assert!(matches!(
            events.borrow().last(),
            Some(PreferencesEvent::PreviewSound(Some(cues::Sound {
                file: Some(choice),
                cue: Cue::Ping,
                volume: 65,
                ..
            }))) if choice == r"C:\sounds\ping.wav"
        ));

        // Apply persists Notifications sound settings (not clobbered by Voice).
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| {
                d.sound_volume = 55;
                d.ping_sound = "cue:Mention".into();
                d.call_sound = "cue:Outgoing".into();
            });
            assert!(p.apply(cx));
        });
        store.read_with(cx, |s, _| {
            assert_eq!(s.settings().sound_volume, 55);
            assert_eq!(s.settings().ping_sound, "cue:Mention");
            assert_eq!(s.settings().call_sound, "cue:Outgoing");
        });
    }

    #[gpui::test]
    fn shortcuts_capture_multi_key_backspace_escape_and_conflict(cx: &mut TestAppContext) {
        setup(cx);
        let store = cx.new(|_| Store::demo(Settings::default(), None));
        let (prefs, cx) =
            cx.add_window_view(|window, cx| Preferences::new(store.clone(), window, cx));
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| p.show_page(Page::Shortcuts, window, cx));
        });

        // Escape cancels without changing binding.
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| {
                p.begin_shortcut_capture(Action::Star, window, cx)
            });
            window.draw(cx).clear(cx);
            assert!(prefs.read(cx).capturing_shortcut());
            window.dispatch_keystroke(gpui::Keystroke::parse("escape").expect("esc"), cx);
        });
        cx.run_until_parked();
        prefs.read_with(cx, |p, _| {
            assert!(!p.capturing_shortcut());
            assert_eq!(Action::Star.chord(p.draft()), Action::Star.default_chord());
        });

        // Backspace clears binding to unassigned.
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| {
                p.begin_shortcut_capture(Action::Star, window, cx)
            });
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(gpui::Keystroke::parse("backspace").expect("bs"), cx);
        });
        cx.run_until_parked();
        prefs.read_with(cx, |p, _| {
            assert!(Action::Star.chord(p.draft()).is_empty());
        });

        // Multi-key chord commits after 180 ms window.
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| {
                p.begin_shortcut_capture(Action::Star, window, cx)
            });
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(gpui::Keystroke::parse("ctrl-j").expect("ctrl-j"), cx);
            window.dispatch_keystroke(gpui::Keystroke::parse("ctrl-q").expect("ctrl-q"), cx);
        });
        cx.executor().advance_clock(MULTI_KEY_WINDOW);
        cx.run_until_parked();
        prefs.read_with(cx, |p, _| {
            let expected = Chord::from_keys(
                &[Key::parse("J").unwrap(), Key::parse("Q").unwrap()],
                Mods::CONTROL,
            );
            assert_eq!(Action::Star.chord(p.draft()), expected);
        });

        // Conflicting chord is rejected and previous binding preserved.
        let prev = prefs.read_with(cx, |p, _| Action::Star.chord(p.draft()));
        prefs.update(cx, |p, cx| {
            assert!(!p.set_shortcut(Action::Star, Action::Switch.default_chord(), cx));
            assert_eq!(Action::Star.chord(p.draft()), prev);
            assert!(!p.feedback().is_empty());
        });

        // Reset one and reset all.
        prefs.update(cx, |p, cx| {
            p.reset_shortcut(Action::Star, cx);
            assert_eq!(Action::Star.chord(p.draft()), Action::Star.default_chord());
            p.set_shortcut(Action::Find, Chord::new(Key::F9, Mods::NONE), cx);
            assert!(!p.draft().shortcuts.is_empty());
            p.reset_all_shortcuts(cx);
            assert!(p.draft().shortcuts.is_empty());
        });
    }

    #[gpui::test]
    fn general_messages_privacy_draft(cx: &mut TestAppContext) {
        setup(cx);
        let settings = Settings {
            message_log: true,
            ..Default::default()
        };
        let store = cx.new(|_| Store::demo(settings, None));
        let (prefs, cx) =
            cx.add_window_view(|window, cx| Preferences::new(store.clone(), window, cx));

        // Edit fields across General, Messages, Privacy; verify draft isolation until Apply.
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| {
                d.tab_width = 210;
                d.wheel_speed = 150;
                d.follow = FollowNew::Always;
                d.avatar_size = 40;
                d.emoji_size = 32;
                d.image_width = 480;
                d.ctrl_send = true;
                d.presence = UserStatus::DoNotDisturb;
                d.away_after = 15;
                d.low_data = true;
            });
        });
        store.read_with(cx, |s, _| {
            assert_eq!(s.settings().tab_width, 163);
            assert!(!s.settings().ctrl_send);
        });
        assert!(prefs.update(cx, |p, cx| p.apply(cx)));
        store.read_with(cx, |s, _| {
            let st = s.settings();
            assert_eq!(st.tab_width, 210);
            assert_eq!(st.wheel_speed, 150);
            assert_eq!(st.follow, FollowNew::Always);
            assert_eq!(st.avatar_size, 40);
            assert_eq!(st.emoji_size, 32);
            assert_eq!(st.image_width, 480);
            assert!(st.ctrl_send);
            assert_eq!(st.presence, UserStatus::DoNotDisturb);
            assert_eq!(st.away_after, 15);
            assert!(st.low_data);
        });
    }

    #[gpui::test]
    fn window_opacity_edits_apply_and_restore_defaults(cx: &mut TestAppContext) {
        use aaacord_state::settings::{DefaultOff, WindowOpacity};

        setup(cx);
        let store = cx.new(|_| {
            Store::demo(
                Settings {
                    transparent_backgrounds: DefaultOff(true),
                    ..Default::default()
                },
                None,
            )
        });
        let (prefs, cx) =
            cx.add_window_view(|window, cx| Preferences::new(store.clone(), window, cx));
        // A legacy TransparentBackgrounds flag reads as 82% in the draft.
        prefs.read_with(cx, |p, _| {
            assert_eq!(p.draft().effective_window_opacity(), 82);
            assert_eq!(p.draft().window_opacity, WindowOpacity(100));
        });
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| d.set_window_opacity(55));
            assert_eq!(p.draft().window_opacity, WindowOpacity(55));
            assert!(p.draft().transparent_backgrounds.0);
            assert_eq!(p.draft().effective_window_opacity(), 55);
        });
        // The store keeps the old value until Apply.
        store.read_with(cx, |s, _| {
            assert_eq!(s.settings().window_opacity, WindowOpacity(100));
            assert!(s.settings().transparent_backgrounds.0);
        });
        assert!(prefs.update(cx, |p, cx| p.apply(cx)));
        store.read_with(cx, |s, _| {
            let st = s.settings();
            assert_eq!(st.window_opacity, WindowOpacity(55));
            assert!(st.transparent_backgrounds.0);
            assert_eq!(st.effective_window_opacity(), 55);
            assert!(st.is_window_transparent());
        });
        // Applying 100% clears the legacy TransparentBackgrounds flag.
        prefs.update(cx, |p, cx| p.edit(cx, |d| d.set_window_opacity(100)));
        assert!(prefs.update(cx, |p, cx| p.apply(cx)));
        store.read_with(cx, |s, _| {
            let st = s.settings();
            assert_eq!(st.window_opacity, WindowOpacity(100));
            assert!(!st.transparent_backgrounds.0);
            assert_eq!(st.effective_window_opacity(), 100);
            assert!(!st.is_window_transparent());
        });
        // Restore Defaults returns the opacity to 100%.
        prefs.update(cx, |p, cx| {
            p.edit(cx, |d| d.set_window_opacity(35));
            p.restore_defaults(cx);
        });
        prefs.read_with(cx, |p, _| {
            assert_eq!(p.draft().window_opacity, WindowOpacity(100));
            assert!(!p.draft().transparent_backgrounds.0);
            assert_eq!(p.draft().effective_window_opacity(), 100);
        });
    }
}
