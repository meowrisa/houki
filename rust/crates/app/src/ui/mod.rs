//! Custom widgets. Every control has
//! hover, pressed, disabled and keyboard-focus states and an AccessKit role and name.
//!
//! Keyboard focus moves with Tab and Shift+Tab, which `gpui_component::Root` binds, so a
//! window using these controls needs that root.

mod button;
mod dialog;
mod dropdown;
pub(crate) mod form;
mod indicators;
mod menu;
mod popover;
mod rows;
mod scrollbar;
mod slider;
mod splitter;
mod text_field;
mod toggle;

#[cfg(test)]
mod tests;

pub use button::{Button, ButtonKind};
pub use dialog::{Dialog, DialogButton, DialogEvent, open_url_dialog};
pub use dropdown::{Dropdown, DropdownEvent};
pub use indicators::{Avatar, Presence, badge, progress, separator, vertical_separator};
pub use menu::{
    MenuBar, MenuEntry, MenuEvent, MenuIcon, MenuItem, MenuModel, MenuOutcome, MenuProvider,
    MenuQuickButton, MenuView, context_menu_layer, open_context_menu,
};
pub use popover::{popover, tooltip};
pub use rows::{DisclosureRow, Tab, disclosure_row, tab};
pub use scrollbar::{ScrollSource, Scrollbar};
pub use slider::{Slider, step_value};
pub use splitter::Splitter;
pub use text_field::{compact_text_field, text_area, text_field};
pub use toggle::{Checkbox, Switch};

use gpui::{App, KeyBinding, KeyDownEvent, Window, actions};

actions!(aaacord, [TabForward, TabBackward]);

/// Registers the key bindings the widgets rely on. Call after `gpui_component::init`.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("tab", TabForward, Some("AaDialog")),
        KeyBinding::new("shift-tab", TabBackward, Some("AaDialog")),
    ]);
}

/// Shared handler type for simple "activated" callbacks.
pub type Activate = std::rc::Rc<dyn Fn(&mut Window, &mut App)>;

/// Whether a key press activates a focused control, as a click would.
pub(crate) fn is_activation_key(event: &KeyDownEvent) -> bool {
    !event.keystroke.modifiers.modified()
        && matches!(event.keystroke.key.as_str(), "enter" | "space")
}
