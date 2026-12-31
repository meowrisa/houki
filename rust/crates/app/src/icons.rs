//! The app's glyphs: Segoe Fluent/MDL2 code points, plus the vector paths the C# client
//! draws itself (sidebar symbols, audio icons and control chevrons).

use crate::theme::theme;
use gpui::{
    App, AssetSource, Div, Hsla, IntoElement, ParentElement, Pixels, SharedString, Styled, Svg,
    div, svg,
};
use std::borrow::Cow;

/// Segoe Fluent Icons code points used by the client.
pub mod glyph {
    pub const ADD: &str = "\u{e710}";
    pub const ATTACH: &str = "\u{e723}";
    pub const BOOKMARK: &str = "\u{e8a4}";
    pub const CALL: &str = "\u{e717}";
    pub const CANCEL: &str = "\u{e711}";
    pub const CAPTION_CLOSE: &str = "\u{e8bb}";
    pub const CAPTION_MAXIMIZE: &str = "\u{e922}";
    pub const CAPTION_MINIMIZE: &str = "\u{e921}";
    pub const CAPTION_RESTORE: &str = "\u{e923}";
    pub const CHAT: &str = "\u{e8bd}";
    pub const COPY: &str = "\u{e8c8}";
    pub const DELETE: &str = "\u{e74d}";
    pub const DOWNLOAD: &str = "\u{e896}";
    pub const EDIT: &str = "\u{e70f}";
    pub const EMOJI: &str = "\u{e76e}";
    pub const FAVORITE: &str = "\u{e734}";
    pub const FAVORITE_FILLED: &str = "\u{e735}";
    pub const GRID: &str = "\u{f0e2}";
    pub const INFO: &str = "\u{e946}";
    pub const LINK: &str = "\u{e71b}";
    pub const LOCK: &str = "\u{e72e}";
    pub const MEMBERS: &str = "\u{e716}";
    pub const MENU: &str = "\u{e700}";
    pub const MICROPHONE: &str = "\u{e720}";
    pub const MORE: &str = "\u{e712}";
    pub const MUTE: &str = "\u{e74f}";
    pub const OPEN: &str = "\u{e8a7}";
    pub const PIN: &str = "\u{e718}";
    pub const REFRESH: &str = "\u{e72c}";
    pub const UNDO: &str = "\u{e7a7}";
    pub const REPLY: &str = "\u{e97a}";
    pub const SEARCH: &str = "\u{e721}";
    pub const SEND: &str = "\u{e724}";
    pub const SETTINGS: &str = "\u{e713}";
    pub const UP: &str = "\u{e74a}";
    pub const DOWN: &str = "\u{e74b}";
    pub const BACK: &str = "\u{e72b}";
    pub const CHEVRON_RIGHT: &str = "\u{e76c}";
    pub const CHECK: &str = "\u{e73e}";
    pub const SCREEN: &str = "\u{e7f4}";
    pub const CONTACT: &str = "\u{e77b}";
    pub const WINDOW_NEW: &str = "\u{e8a7}";
}

// Linux has no Segoe private-use glyphs. Embed only the Lucide SVGs used by
// Houki, with a single mapping for both the renderer and the asset source.
#[cfg(target_os = "linux")]
macro_rules! linux_symbols {
    ($($code:literal => $icon:ident),* $(,)?) => {
        gpui_kit_assets::icon_assets!(Symbols, [$($icon),*]);
        fn icon_path(code: &str) -> Option<SharedString> {
            use gpui_kit_assets::IconName;
            Some(match code {
                $($code => IconName::$icon.path(),)*
                _ => return None,
            })
        }
    };
}

#[cfg(target_os = "linux")]
linux_symbols! {
    "\u{e700}" => Menu,
    "\u{e70d}" => ChevronDown,
    "\u{e70f}" => Pencil,
    "\u{e710}" => Plus,
    "\u{e711}" => X,
    "\u{e712}" => Ellipsis,
    "\u{e713}" => Settings,
    "\u{e716}" => Users,
    "\u{e717}" => Phone,
    "\u{e718}" => Pin,
    "\u{e71b}" => Link,
    "\u{e71f}" => ZoomOut,
    "\u{e720}" => Mic,
    "\u{e721}" => Search,
    "\u{e723}" => Paperclip,
    "\u{e724}" => Send,
    "\u{e72b}" => ArrowLeft,
    "\u{e72c}" => RefreshCw,
    "\u{e72e}" => Lock,
    "\u{e734}" => Star,
    "\u{e735}" => StarFill,
    "\u{e73e}" => Check,
    "\u{e73f}" => Minimize,
    "\u{e740}" => Maximize,
    "\u{e74a}" => ChevronUp,
    "\u{e74b}" => ChevronDown,
    "\u{e74d}" => Trash,
    "\u{e74f}" => VolumeX,
    "\u{e765}" => Keyboard,
    "\u{e767}" => Volume2,
    "\u{e768}" => Play,
    "\u{e769}" => Pause,
    "\u{e76b}" => ChevronLeft,
    "\u{e76c}" => ChevronRight,
    "\u{e76e}" => FaceSlightlySmiling,
    "\u{e774}" => Globe,
    "\u{e77a}" => PinOff,
    "\u{e77b}" => User,
    "\u{e789}" => Megaphone,
    "\u{e790}" => Palette,
    "\u{e7a7}" => Undo,
    "\u{e7b3}" => Eye,
    "\u{e7f4}" => Monitor,
    "\u{e7fc}" => Glasses,
    "\u{e81c}" => FileText,
    "\u{e823}" => Clock,
    "\u{e896}" => Download,
    "\u{e89a}" => Columns2,
    "\u{e8a3}" => ZoomIn,
    "\u{e8a4}" => Bookmark,
    "\u{e8a5}" => FilePen,
    "\u{e8a7}" => ExternalLink,
    "\u{e8a9}" => FolderOpen,
    "\u{e8bb}" => WindowClose,
    "\u{e8bd}" => MessageSquare,
    "\u{e8c8}" => Copy,
    "\u{e8ea}" => Smartphone,
    "\u{e8ee}" => Repeat,
    "\u{e916}" => Timer,
    "\u{e91b}" => Image,
    "\u{e921}" => WindowMinimize,
    "\u{e922}" => WindowMaximize,
    "\u{e923}" => WindowRestore,
    "\u{e943}" => Code,
    "\u{e945}" => Shield,
    "\u{e946}" => Info,
    "\u{e97a}" => Reply,
    "\u{e9a6}" => Scan,
    "\u{e9e9}" => SlidersHorizontal,
    "\u{ea86}" => Puzzle,
    "\u{ea8f}" => Bell,
    "\u{eb51}" => Heart,
    "\u{ebe8}" => Bug,
    "\u{f0e2}" => LayoutGrid,
}

/// A symbol glyph at `size`, centred in its own line box.
pub fn symbol(code: &'static str, size: Pixels, cx: &App) -> Div {
    #[cfg(target_os = "linux")]
    if let Some(path) = icon_path(code) {
        return div()
            .flex_none()
            .size(size)
            // `svg()` ignores an inherited color, and callers color the symbol from outside.
            .child(
                gpui::canvas(
                    |_, _, _| (),
                    move |bounds, _, window, cx| {
                        let color = window.text_style().color;
                        let at = gpui::TransformationMatrix::default();
                        let _ = window.paint_svg(bounds, path, None, at, color, cx);
                    },
                )
                .size(size),
            );
    }
    div()
        .font_family(theme(cx).fonts.symbols.clone())
        .text_size(size)
        .line_height(size)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .child(code)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Vector {
    Hash,
    Voice,
    Dm,
    Server,
    User,
    Friends,
    Inbox,
    Star,
    ChevronRight,
    ChevronDown,
    DropdownArrow,
    SubmenuArrow,
    MenuCheck,
    Check,
    Microphone,
    MicrophoneOff,
    Headphones,
    HeadphonesOff,
}

const MIC: &str =
    "M7,5 A3,3 0 0 1 13,5 V10 A3,3 0 0 1 7,10 Z M4,10 A6,6 0 0 0 16,10 M10,16 V19 M7,19 H13";
const PHONES: &str =
    "M2,12 V10 A8,8 0 0 1 18,10 V12 M2,12 H6 V18 H4 Q2,18 2,16 Z M18,12 H14 V18 H16 Q18,18 18,16 Z";
const SLASH: &str = " M1,1 L19,19";

impl Vector {
    pub const ALL: [Vector; 18] = [
        Vector::Hash,
        Vector::Voice,
        Vector::Dm,
        Vector::Server,
        Vector::User,
        Vector::Friends,
        Vector::Inbox,
        Vector::Star,
        Vector::ChevronRight,
        Vector::ChevronDown,
        Vector::DropdownArrow,
        Vector::SubmenuArrow,
        Vector::MenuCheck,
        Vector::Check,
        Vector::Microphone,
        Vector::MicrophoneOff,
        Vector::Headphones,
        Vector::HeadphonesOff,
    ];

    fn name(self) -> &'static str {
        match self {
            Vector::Hash => "hash",
            Vector::Voice => "voice",
            Vector::Dm => "dm",
            Vector::Server => "server",
            Vector::User => "user",
            Vector::Friends => "friends",
            Vector::Inbox => "inbox",
            Vector::Star => "star",
            Vector::ChevronRight => "chevron-right",
            Vector::ChevronDown => "chevron-down",
            Vector::DropdownArrow => "dropdown-arrow",
            Vector::SubmenuArrow => "submenu-arrow",
            Vector::MenuCheck => "menu-check",
            Vector::Check => "check",
            Vector::Microphone => "microphone",
            Vector::MicrophoneOff => "microphone-off",
            Vector::Headphones => "headphones",
            Vector::HeadphonesOff => "headphones-off",
        }
    }

    pub fn path(self) -> SharedString {
        format!("aaacord/{}.svg", self.name()).into()
    }

    /// View box width and height, stroke width, path data and whether it is filled.
    fn shape(self) -> (u32, u32, f32, String, bool) {
        let stroked = |w, h, stroke, data: &str| (w, h, stroke, data.to_string(), false);
        match self {
            Vector::Hash => stroked(16, 16, 1.2, "M6.5,3 L4.5,13 M11.5,3 L9.5,13 M3.5,6 H13.5 M2.5,10 H12.5"),
            Vector::Voice => stroked(16, 16, 1.2, "M1.5,6 H4.5 L8,2.5 V13.5 L4.5,10 H1.5 Z M10.5,5.5 Q13,8 10.5,10.5 M12.5,3 Q17,8 12.5,13"),
            Vector::Dm => stroked(16, 16, 1.2, "M4,2 H12 Q14.5,2 14.5,4.5 V9 Q14.5,11.5 12,11.5 H7 L3,14 V11.3 Q1.5,10.8 1.5,9 V4.5 Q1.5,2 4,2 Z M4.5,5.5 H11.5 M4.5,8.25 H9"),
            Vector::Server => stroked(16, 16, 1.2, "M1.5,8 A6.5,6.5 0 1 1 14.5,8 A6.5,6.5 0 1 1 1.5,8 Z M8,1.5 C4,5 4,11 8,14.5 C12,11 12,5 8,1.5 Z M1.5,8 H14.5"),
            Vector::User => stroked(16, 16, 1.2, "M5,5 A3,3 0 1 1 11,5 A3,3 0 1 1 5,5 Z M2.5,14 Q3,9.5 8,9.5 Q13,9.5 13.5,14 Z"),
            Vector::Friends => stroked(16, 16, 1.2, "M5,4 A2.5,2.5 0 1 1 10,4 A2.5,2.5 0 1 1 5,4 Z M2,13 Q2.5,8.5 7.5,8.5 Q12.5,8.5 13,13 Z M11,4.5 A2,2 0 1 1 15,4.5 A2,2 0 1 1 11,4.5 Z M12.5,8.7 Q15,9 15.5,12.5 H13.5"),
            Vector::Inbox => stroked(16, 16, 1.2, "M2,3 H14 V11 H10 L8,13 L6,11 H2 Z M4.5,6 H11.5 M4.5,8.5 H9.5"),
            Vector::Star => (16, 16, 1.0, "M8,1.25 L10.1,5.65 15,6.3 11.4,9.75 12.25,14.5 8,12.2 3.75,14.5 4.6,9.75 1,6.3 5.9,5.65 Z".into(), true),
            Vector::ChevronRight => stroked(12, 12, 1.35, "M4,2 L8,6 4,10"),
            Vector::ChevronDown => stroked(12, 12, 1.35, "M2,4 L6,8 10,4"),
            Vector::DropdownArrow => stroked(10, 6, 1.4, "M1,1 L5,5 L9,1"),
            Vector::SubmenuArrow => stroked(6, 10, 1.3, "M1,1 L5,5 L1,9"),
            Vector::MenuCheck => stroked(11, 9, 1.6, "M1,5 L4,8 L10,1"),
            Vector::Check => stroked(12, 12, 1.6, "M2.2,6.2 L4.8,8.8 L9.8,3.2"),
            Vector::Microphone => stroked(20, 20, 1.8, MIC),
            Vector::MicrophoneOff => (20, 20, 1.8, format!("{MIC}{SLASH}"), false),
            Vector::Headphones => stroked(20, 20, 1.8, PHONES),
            Vector::HeadphonesOff => (20, 20, 1.8, format!("{PHONES}{SLASH}"), false),
        }
    }

    fn document(self) -> String {
        let (w, h, stroke, data, filled) = self.shape();
        let fill = if filled { "black" } else { "none" };
        format!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" width="{w}" height="{h}" viewBox="0 0 {w} {h}"><path d="{data}" fill="{fill}" stroke="black" stroke-width="{stroke}" stroke-linecap="round" stroke-linejoin="round"/></svg>"#
        )
    }
}

/// A vector icon drawn `width` x `height` and tinted with `color`.
pub fn vector(icon: Vector, width: Pixels, height: Pixels, color: Hsla) -> Svg {
    svg()
        .path(icon.path())
        .w(width)
        .h(height)
        .flex_none()
        .text_color(color)
}

/// The 17 px mute and deafen icons; `off` draws the slash in the danger color.
pub fn audio(icon: Vector, off: bool, size: Pixels, cx: &App) -> impl IntoElement {
    let colors = theme(cx).colors;
    let shape = match (icon, off) {
        (Vector::Microphone | Vector::MicrophoneOff, false) => Vector::Microphone,
        (Vector::Microphone | Vector::MicrophoneOff, true) => Vector::MicrophoneOff,
        (_, false) => Vector::Headphones,
        (_, true) => Vector::HeadphonesOff,
    };
    vector(
        shape,
        size,
        size,
        if off { colors.danger } else { colors.ink },
    )
}

/// Serves the vector icons to GPUI's `svg` element.
pub struct Assets;

impl AssetSource for Assets {
    fn load(&self, path: &str) -> gpui::Result<Option<Cow<'static, [u8]>>> {
        #[cfg(target_os = "linux")]
        if path.starts_with("icons/") {
            return Symbols.load(path);
        }
        Ok(Vector::ALL
            .iter()
            .find(|icon| icon.path().as_ref() == path)
            .map(|icon| Cow::Owned(icon.document().into_bytes())))
    }

    fn list(&self, path: &str) -> gpui::Result<Vec<SharedString>> {
        #[cfg(target_os = "linux")]
        if path.starts_with("icons/") {
            return Symbols.list(path);
        }
        Ok(Vector::ALL
            .iter()
            .map(|icon| icon.path())
            .filter(|asset| asset.starts_with(path))
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_vector_has_a_loadable_document() {
        for icon in Vector::ALL {
            let loaded = Assets.load(&icon.path()).unwrap().unwrap();
            assert!(loaded.starts_with(b"<svg"), "{icon:?}");
        }
        assert!(Assets.load("aaacord/missing.svg").unwrap().is_none());
    }
}
