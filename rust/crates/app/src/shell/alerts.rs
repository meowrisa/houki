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
    Context, EventEmitter, FontWeight, ImageSource, InteractiveElement as _, IntoElement,
    MouseButton, ObjectFit, ParentElement as _, Pixels, Render, Role, SharedString, Size,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Window, div, img, px, size,
};
use std::time::{Duration, Instant};

/// Minimum time between taskbar flashes / sound cues for room messages.
pub const NOISE_COOLDOWN: Duration = Duration::from_secs(4);
/// Default lifetime of a floating desktop toast popup.
pub const TOAST_LIFETIME: Duration = Duration::from_secs(5);
/// Maximum character length of a tray balloon body before truncation with `'…'`.
pub const MAX_BALLOON_LEN: usize = 200;
/// Logical width of the in-window toast card.
pub const TOAST_WIDTH: f32 = 340.;
/// Lines of the message the card shows.
const TOAST_BODY_LINES: usize = 2;
/// Side of the avatar slot before the text column.
const TOAST_AVATAR: f32 = 36.;
/// Gap between the rows of the text column.
const TOAST_GAP: f32 = 2.;
/// What the card adds to its lines of text: border, vertical padding and breathing room.
const TOAST_CHROME: f32 = 24.;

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
    /// The author shown as a sender line, when previews are on.
    pub sender: Option<String>,
    /// The message body (or a placeholder) shown on the card.
    pub body: String,
    /// The sender's face address, filled by the shell when previews are on.
    pub face: Option<SharedString>,
    /// The sender's name-color index, filled by the shell when previews are on.
    pub author_color: Option<usize>,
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

    let sender = settings.show_preview.then(|| author.to_owned());
    let body = if settings.show_preview {
        if has_spoiler {
            "Spoiler".to_owned()
        } else {
            flat.clone()
        }
    } else if room_label.is_none() {
        "Test notification".to_owned()
    } else {
        "New message".to_owned()
    };

    let text = if settings.show_preview {
        format!("{author}   {body}")
    } else {
        body.clone()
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
        sender,
        body,
        face: None,
        author_color: None,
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

    /// The card's size, fixed per theme so a card in a corner stays put when the next
    /// message arrives. It fits the context header, sender line, and two-line body.
    pub fn size(theme: &Theme) -> Size<Pixels> {
        let ui = theme.metrics.ui_text;
        let header = (ui - px(1.5)).max(px(10.));
        let line = theme.metrics.line_height(ui);
        let header_line = theme.metrics.line_height(header);
        let text = f32::from(header_line)
            + f32::from(line) * (TOAST_BODY_LINES + 1) as f32
            + 2. * TOAST_GAP;
        let height = (text.max(TOAST_AVATAR) + TOAST_CHROME).ceil();
        size(px(TOAST_WIDTH), px(height))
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
        let header_size = (ui_text - px(1.5)).max(px(10.));
        let header_line = theme.metrics.line_height(header_size);
        let line = theme.metrics.line_height(ui_text);
        let radius = if theme.metrics.round_avatars {
            px(18.)
        } else {
            px(4.)
        };
        let sender_color = self
            .payload
            .author_color
            .map(|index| theme.name_color(index))
            .unwrap_or(c.accent);
        let font = theme.fonts.ui.clone();
        let label = format!("{}: {}", self.payload.title, self.payload.text);

        let avatar = if let Some(image) =
            crate::face::picture(self.payload.face.as_ref(), TOAST_AVATAR, cx)
        {
            img(ImageSource::Render(image))
                .flex_none()
                .size(px(TOAST_AVATAR))
                .rounded(radius)
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        } else if crate::face::loading(self.payload.face.as_ref(), TOAST_AVATAR, cx) {
            div()
                .flex_none()
                .size(px(TOAST_AVATAR))
                .rounded(radius)
                .bg(c.hover)
                .into_any_element()
        } else if let Some(sender) = self.payload.sender.as_deref() {
            let initial: SharedString = sender
                .chars()
                .next()
                .map(|letter| letter.to_uppercase().to_string())
                .unwrap_or_default()
                .into();
            div()
                .flex_none()
                .size(px(TOAST_AVATAR))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius)
                .bg(sender_color)
                .text_color(c.base)
                .font_weight(FontWeight::SEMIBOLD)
                .child(initial)
                .into_any_element()
        } else if let Some(icon) = crate::art::icon(cx, 36) {
            img(ImageSource::Render(icon))
                .flex_none()
                .size(px(TOAST_AVATAR))
                .rounded(radius)
                .object_fit(ObjectFit::Cover)
                .into_any_element()
        } else {
            div()
                .flex_none()
                .size(px(TOAST_AVATAR))
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius)
                .bg(c.hover)
                .text_color(c.faint)
                .child(crate::icons::symbol("\u{ea8f}", px(18.), cx))
                .into_any_element()
        };

        let mut column = div()
            .flex_1()
            .min_w_0()
            .flex()
            .flex_col()
            .justify_center()
            .gap(px(TOAST_GAP))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(header_size)
                    .line_height(header_line)
                    .text_color(c.faint)
                    .child(self.payload.title.clone()),
            );
        if let Some(sender) = &self.payload.sender {
            column = column.child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::BOLD)
                    .text_size(ui_text)
                    .line_height(line)
                    .text_color(sender_color)
                    .child(sender.clone()),
            );
        }
        column = column.child(
            div()
                .w_full()
                .min_w_0()
                .line_clamp(TOAST_BODY_LINES)
                .text_ellipsis()
                .font_weight(FontWeight::NORMAL)
                .text_size(ui_text)
                .line_height(line)
                .text_color(c.ink)
                .child(self.payload.body.clone()),
        );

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
            .font_family(font)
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
                    .items_center()
                    .gap(px(10.))
                    .px(px(12.))
                    .py(px(10.))
                    .child(avatar)
                    .child(column),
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
        assert_eq!(normal.sender.as_deref(), Some("Mika"));
        assert_eq!(normal.body, "line 1 line 2 line 3");
        assert_eq!(normal.face, None);
        assert_eq!(normal.author_color, None);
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
        assert_eq!(spoiler.sender.as_deref(), Some("Mika"));
        assert_eq!(spoiler.body, "Spoiler");
        assert_eq!(spoiler.face, None);
        assert_eq!(spoiler.author_color, None);
        assert_eq!(spoiler.text, "Mika   Spoiler");
        assert_eq!(spoiler.balloon_text, "Mika   Contains a spoiler");
        assert_eq!(spoiler.cue, Cue::Mention);

        let long_body = "x".repeat(250);
        let long = format_alert(&settings, "Studio", Some("#art"), "Mika", &long_body, false);
        assert_eq!(long.sender.as_deref(), Some("Mika"));
        assert_eq!(long.body, long_body);
        assert_eq!(long.balloon_text.chars().count(), MAX_BALLOON_LEN + 1);
        assert!(long.balloon_text.ends_with('…'));

        settings.show_preview = false;
        let hidden_room = format_alert(&settings, "Studio", Some("#art"), "Mika", "hello", false);
        assert_eq!(hidden_room.title, "Houki");
        assert_eq!(hidden_room.sender, None);
        assert_eq!(hidden_room.body, "New message");
        assert_eq!(hidden_room.face, None);
        assert_eq!(hidden_room.author_color, None);
        assert_eq!(hidden_room.text, "New message");
        assert_eq!(hidden_room.balloon_text, "New message");

        let hidden_test = format_alert(&settings, "Studio", None, "Mika", "hello", false);
        assert_eq!(hidden_test.title, "Houki");
        assert_eq!(hidden_test.sender, None);
        assert_eq!(hidden_test.body, "Test notification");
        assert_eq!(hidden_test.face, None);
        assert_eq!(hidden_test.author_color, None);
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
