//! The UI foundation of the native client: theme, widgets, window frame, rich text and the
//! message list. It takes plain view data and knows nothing about accounts or the network.

pub mod art;
pub mod calls;
pub mod chat_list;
pub mod composer;
pub mod demo;
pub mod face;
pub mod frame;
pub mod gallery;
pub mod icons;
pub mod live;
pub mod media;
pub mod members;
pub mod message_log_store;
pub mod messages;
pub(crate) mod motion;
pub mod platform;
pub mod rich_text;
pub mod shell;
pub mod signin;
pub mod social;
pub mod store;
pub mod theme;
pub mod tools;
pub mod ui;
pub mod updater;
pub mod video;

use gpui::{App, TextRenderingMode};

/// Registers theme, widgets and key bindings. Call once before opening a window; the
/// application must have been given [`icons::Assets`].
pub fn init(cx: &mut App, palette: theme::Palette, light: bool) {
    // `gpui-component` checks for its default code font by also resolving a family that does
    // not exist, and DirectWrite spends about 45 ms on that miss. Naming another code font
    // before it initialises skips the check; nothing of ours reads that setting.
    let mut toolkit = gpui_component::Theme::default();
    toolkit.font_family = theme::Fonts::default().ui;
    toolkit.mono_font_family = if cfg!(windows) {
        "Cascadia Mono"
    } else {
        "monospace"
    }
    .into();
    // Stop the focused caret blink timer after 5 s idle (caret stays visible) so an idle
    // window does not burn CPU waking every 500 ms.
    toolkit.cursor_blink =
        gpui_component::input::CursorBlink::blinking(std::time::Duration::from_millis(500))
            .with_idle_timeout(std::time::Duration::from_secs(5));
    cx.set_global(toolkit);
    gpui_component::init(cx);
    theme::install(cx, palette, light);
    ui::init(cx);
    frame::init(cx);
    chat_list::init(cx);
    // Greyscale antialiasing avoids ClearType color fringing on tinted rows.
    cx.set_text_rendering_mode(TextRenderingMode::Grayscale);
}
