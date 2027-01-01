//! Desktop notification toast, balloon, taskbar flash, and alert throttling.
//! Handles formatting, throttling, and compact floating toast display.

use crate::theme::{Theme, theme};
use aaacord_state::{
    Layout, Settings,
    alerts::{self as state_alerts, AlertContext},
    settings::Alerts,
    workspace::Room,
};
use aaacord_types::{Id, Post};
use aaacord_voice::cues::Cue;
use gpui::{
    Context, EventEmitter, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Pixels, Render, Role, Size, StatefulInteractiveElement as _, Styled as _,
    Window, div, px, size,
};
use std::time::{Duration, Instant};

/// Minimum time between taskbar flashes / sound cues for room messages.
pub const NOISE_COOLDOWN: Duration = Duration::from_secs(4);
/// Default lifetime of a floating desktop toast popup.
pub const TOAST_LIFETIME: Duration = Duration::from_secs(5);
/// Maximum character length of a tray balloon body before truncation with `'…'`.
pub const MAX_BALLOON_LEN: usize = 200;
/// Logical width of the floating toast card.
pub const TOAST_WIDTH: f32 = 325.;
/// Lines of the message the card shows.
const TOAST_BODY_LINES: usize = 2;
/// What the card adds to its lines of text: border, padding and the gap under the title.
const TOAST_CHROME: f32 = 23.;

/// The setting for the system's own notifications.
pub const DESKTOP_NOTIFICATION: &str = if cfg!(target_os = "linux") {
    "Desktop notification"
} else {
    "Windows notification"
};

/// Formatted alert content ready for toast, tray balloon, and sound cue dispatch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AlertPayload {
    pub title: String,
    pub text: String,
    pub balloon_text: String,
    pub cue: Cue,
    pub room_id: Option<Id>,
}

/// Formats an alert title and body with spoiler and mention handling.
pub fn format_alert(
    settings: &Settings,
    group: &str,
    room_label: Option<&str>,
    author: &str,
    raw_text: &str,
    mention: bool,
) -> AlertPayload {
    let title = match room_label {
        Some(label) if settings.show_preview => format!("{group}   /   {label}"),
        _ => "Houki".to_owned(),
    };
    let has_spoiler = raw_text.contains("||");
    let flat = raw_text.replace("\r\n", " ").replace(['\r', '\n'], " ");

    let text = if settings.show_preview {
        format!("{author}   {}", if has_spoiler { "Spoiler" } else { &flat })
    } else if room_label.is_none() {
        "Test notification".to_owned()
    } else {
        "New message".to_owned()
    };

    let mut balloon_text = if settings.show_preview {
        format!(
            "{author}   {}",
            if has_spoiler {
                "Contains a spoiler"
            } else {
                &flat
            }
        )
    } else if room_label.is_none() {
        "Test notification".to_owned()
    } else {
        "New message".to_owned()
    };

    if balloon_text.chars().count() > MAX_BALLOON_LEN {
        let mut truncated: String = balloon_text.chars().take(MAX_BALLOON_LEN).collect();
        truncated.push('…');
        balloon_text = truncated;
    }

    AlertPayload {
        title,
        text,
        balloon_text,
        cue: if mention { Cue::Mention } else { Cue::Ping },
        room_id: None,
    }
}

/// Planned alert side effects returned by [`AlertManager::plan_alert`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AlertActions {
    pub flash: bool,
    pub play_cue: Option<Cue>,
    pub balloon: Option<(String, String)>,
    pub toast: bool,
}

/// Decides which desktop alert side effects should run, respecting interactivity and cooldowns.
pub struct AlertManager {
    interactive: bool,
    last_noise: Option<Instant>,
}

impl AlertManager {
    pub fn new(interactive: bool) -> Self {
        Self {
            interactive,
            last_noise: None,
        }
    }

    pub fn interactive(&self) -> bool {
        self.interactive
    }

    pub fn reset(&mut self) {
        self.last_noise = None;
    }

    /// Delegates alert filtering to [`aaacord_state::alerts::should_alert`].
    pub fn should_alert(
        settings: &Settings,
        layout: &Layout,
        room: &Room,
        message: &Post,
        context: AlertContext<'_>,
    ) -> bool {
        state_alerts::should_alert(settings, layout, room, message, context)
    }

    /// Plans alert outputs for an incoming or test notification.
    ///
    /// Strictly returns all-disabled actions when `!self.interactive` so offscreen UI harnesses
    /// and tests never flash, play sound, show a balloon, or open a toast popup.
    pub fn plan_alert(
        &mut self,
        settings: &Settings,
        room_is_some: bool,
        payload: &AlertPayload,
        now: Instant,
    ) -> AlertActions {
        if settings.notify_none || settings.notify == Alerts::Off || !self.interactive {
            return AlertActions::default();
        }

        let allow_noise = !room_is_some
            || self
                .last_noise
                .is_none_or(|last| now.saturating_duration_since(last) > NOISE_COOLDOWN);

        let mut flash = false;
        let mut play_cue = None;
        if allow_noise {
            flash = settings.flash;
            play_cue = settings.notify_sound.then_some(payload.cue);
            self.last_noise = Some(now);
        }

        let balloon = settings
            .tray_notify
            .then(|| (payload.title.clone(), payload.balloon_text.clone()));
        let toast = settings.popup;

        AlertActions {
            flash,
            play_cue,
            balloon,
            toast,
        }
    }
}

/// User interaction events emitted by [`ToastView`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ToastEvent {
    Open(Option<Id>),
    Dismiss,
}

/// Compact themed floating toast card.
pub struct ToastView {
    payload: AlertPayload,
}

impl EventEmitter<ToastEvent> for ToastView {}

impl ToastView {
    pub fn new(payload: AlertPayload) -> Self {
        Self { payload }
    }

    /// The card's size, which is its window's. It is the same for every message, so a
    /// window in a bottom corner stays where it is when the next one arrives.
    pub fn size(theme: &Theme) -> Size<Pixels> {
        let line = theme.metrics.line_height(theme.metrics.ui_text);
        let height = f32::from(line) * (TOAST_BODY_LINES + 1) as f32 + TOAST_CHROME;
        size(px(TOAST_WIDTH), px(height.ceil()))
    }

    pub fn payload(&self) -> &AlertPayload {
        &self.payload
    }

    pub fn set_payload(&mut self, payload: AlertPayload, cx: &mut Context<Self>) {
        self.payload = payload;
        cx.notify();
    }
}

impl Render for ToastView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        let ui_text = theme.metrics.ui_text;
        let line = theme.metrics.line_height(ui_text);
        let label = format!("{}: {}", self.payload.title, self.payload.text);

        div()
            .id("toast-card")
            .role(Role::Alert)
            .aria_label(label)
            .flex()
            .size_full()
            .overflow_hidden()
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .cursor_pointer()
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.emit(ToastEvent::Open(this.payload.room_id.clone()));
                }),
            )
            .on_mouse_up(
                MouseButton::Right,
                cx.listener(|_, _, _, cx| {
                    cx.emit(ToastEvent::Dismiss);
                }),
            )
            .child(div().w(px(3.)).flex_none().bg(c.accent))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .justify_center()
                    .gap(px(3.))
                    .px(px(12.))
                    .font_family(theme.fonts.ui.clone())
                    .text_size(ui_text)
                    .line_height(line)
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.accent)
                            .child(self.payload.title.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .line_clamp(TOAST_BODY_LINES)
                            .text_ellipsis()
                            .text_color(c.ink)
                            .child(self.payload.text.clone()),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_alert_handles_preview_spoilers_newlines_and_truncation() {
        let mut settings = Settings {
            show_preview: true,
            ..Default::default()
        };

        let normal = format_alert(
            &settings,
            "Studio",
            Some("#art"),
            "Mika",
            "line 1\r\nline 2\nline 3",
            false,
        );
        assert_eq!(normal.title, "Studio   /   #art");
        assert_eq!(normal.text, "Mika   line 1 line 2 line 3");
        assert_eq!(normal.balloon_text, "Mika   line 1 line 2 line 3");
        assert_eq!(normal.cue, Cue::Ping);

        let spoiler = format_alert(
            &settings,
            "Studio",
            Some("#art"),
            "Mika",
            "secret ||plot twist||",
            true,
        );
        assert_eq!(spoiler.text, "Mika   Spoiler");
        assert_eq!(spoiler.balloon_text, "Mika   Contains a spoiler");
        assert_eq!(spoiler.cue, Cue::Mention);

        let long_body = "x".repeat(250);
        let long = format_alert(&settings, "Studio", Some("#art"), "Mika", &long_body, false);
        assert_eq!(long.balloon_text.chars().count(), MAX_BALLOON_LEN + 1);
        assert!(long.balloon_text.ends_with('…'));

        settings.show_preview = false;
        let hidden_room = format_alert(&settings, "Studio", Some("#art"), "Mika", "hello", false);
        assert_eq!(hidden_room.title, "Houki");
        assert_eq!(hidden_room.text, "New message");
        assert_eq!(hidden_room.balloon_text, "New message");

        let hidden_test = format_alert(&settings, "Studio", None, "Mika", "hello", false);
        assert_eq!(hidden_test.title, "Houki");
        assert_eq!(hidden_test.text, "Test notification");
        assert_eq!(hidden_test.balloon_text, "Test notification");
    }

    #[test]
    fn non_interactive_suppresses_all_alert_outputs() {
        let settings = Settings {
            flash: true,
            popup: true,
            tray_notify: true,
            notify_sound: true,
            ..Default::default()
        };
        let payload = format_alert(&settings, "Studio", Some("#art"), "Mika", "ping", true);
        let mut manager = AlertManager::new(false);
        let planned = manager.plan_alert(&settings, true, &payload, Instant::now());
        assert_eq!(planned, AlertActions::default());
    }

    #[test]
    fn throttle_test_bypass_and_suppression_flags() {
        let mut settings = Settings {
            flash: true,
            popup: true,
            tray_notify: true,
            notify_sound: true,
            show_preview: true,
            ..Default::default()
        };
        let payload = format_alert(&settings, "Studio", Some("#art"), "Mika", "ping", true);
        let mut manager = AlertManager::new(true);
        let t0 = Instant::now();

        // First room alert fires everything.
        let first = manager.plan_alert(&settings, true, &payload, t0);
        assert!(first.flash);
        assert_eq!(first.play_cue, Some(Cue::Mention));
        assert!(first.balloon.is_some());
        assert!(first.toast);

        // Within 4 s cooldown: flash and cue are throttled, balloon and toast remain.
        let second = manager.plan_alert(&settings, true, &payload, t0 + Duration::from_secs(4));
        assert!(!second.flash);
        assert_eq!(second.play_cue, None);
        assert!(second.balloon.is_some());
        assert!(second.toast);

        // Test notification (`room_is_some == false`) bypasses cooldown.
        let test_alert =
            manager.plan_alert(&settings, false, &payload, t0 + Duration::from_secs(2));
        assert!(test_alert.flash);
        assert_eq!(test_alert.play_cue, Some(Cue::Mention));

        // After > 4 s cooldown: noise resumes.
        let third = manager.plan_alert(&settings, true, &payload, t0 + Duration::from_secs(7));
        assert!(third.flash);
        assert_eq!(third.play_cue, Some(Cue::Mention));

        // NotifyNone suppresses everything.
        settings.notify_none = true;
        assert_eq!(
            manager.plan_alert(&settings, false, &payload, t0 + Duration::from_secs(20)),
            AlertActions::default()
        );

        // Alerts::Off suppresses everything.
        settings.notify_none = false;
        settings.notify = Alerts::Off;
        assert_eq!(
            manager.plan_alert(&settings, false, &payload, t0 + Duration::from_secs(20)),
            AlertActions::default()
        );
    }
}
