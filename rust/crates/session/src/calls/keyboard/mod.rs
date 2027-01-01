//! Push to talk's keyboard on Linux, which has no single way to ask whether a key is held.
//! X11 answers for the whole display. A Wayland compositor only tells an app about keys
//! pressed in its own windows; anything beyond that goes through the GlobalShortcuts portal.
//!
//! Keys are the Windows virtual keys the settings map to. Whatever cannot be told reads as
//! released, so a fault closes the microphone.

mod portal;
mod wayland;
mod x11;

pub use portal::{
    Background, VoiceBackground, VoiceShortcuts, background, probe_background, release_shortcuts,
    set_background, set_voice_shortcuts, subscribe_voice_actions, voice_background,
};

use std::ffi::c_void;
use std::sync::{Mutex, MutexGuard, PoisonError};

enum Source {
    X11(Box<x11::Keyboard>),
    Wayland(Box<wayland::Keyboard>),
}

static SOURCE: Mutex<Option<Source>> = Mutex::new(None);

fn source() -> MutexGuard<'static, Option<Source>> {
    SOURCE.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Reads the X server named by `DISPLAY`. Connects on first use.
pub fn use_x11() {
    *source() = Some(Source::X11(Box::default()));
}

/// Listens to the keys sent to this process's own Wayland surfaces.
///
/// # Safety
/// `display` is a live `wl_display` that stays connected until [`stop`].
pub unsafe fn use_wayland(display: *mut c_void) -> Result<(), String> {
    // SAFETY: the caller's promise.
    let keyboard = unsafe { wayland::Keyboard::new(display) }?;
    *source() = Some(Source::Wayland(Box::new(keyboard)));
    Ok(())
}

/// Lets go of the display. Every key reads as released afterwards.
pub fn stop() {
    release_shortcuts();
    *source() = None;
}

pub fn is_x11() -> bool {
    matches!(*source(), Some(Source::X11(_)))
}

/// Whether the compositor keeps other apps' keys from us.
pub fn is_wayland() -> bool {
    matches!(*source(), Some(Source::Wayland(_)))
}

/// Which of `keys` are held, as far as this process can see them, in the order given.
pub fn held(keys: &[u16]) -> Vec<u16> {
    match source().as_mut() {
        Some(Source::X11(keyboard)) => keyboard.held(keys),
        Some(Source::Wayland(keyboard)) => keyboard.held(keys),
        None => Vec::new(),
    }
}

/// Whether `key` is held here, or the desktop reports the background shortcut held.
pub fn down(key: u16) -> bool {
    !held(&[key]).is_empty() || portal::held()
}

/// Takes in what has arrived. Call as key events come in, so nothing piles up unread.
pub fn pump() {
    if let Some(Source::Wayland(keyboard)) = source().as_mut() {
        keyboard.pump();
    }
}

const F13: u16 = 0x7C;
const F24: u16 = 0x87;
/// The evdev code of F13; the rest follow.
const EVDEV_F13: u32 = 183;

/// Reverse the same XKB names used for the portal when building the X11 keymap.
pub fn key_for_keysym(symbol: u32) -> Option<aaacord_state::shortcuts::Key> {
    use aaacord_state::shortcuts::Key;
    use std::{collections::HashMap, sync::LazyLock};
    use xkbcommon::xkb;
    static KEYS: LazyLock<HashMap<u32, Key>> = LazyLock::new(|| {
        (0..=0xFF)
            .filter_map(|vk| {
                let key = Key::from_virtual_key(vk)?;
                let name = portal::trigger(vk)?;
                let sym = xkb::keysym_from_name(&name, xkb::KEYSYM_NO_FLAGS).raw();
                (sym != 0).then_some((sym, key))
            })
            .collect()
    });
    KEYS.get(&symbol).copied()
}

/// The keysyms that mean a virtual key.
fn keysyms(key: u16) -> &'static [u32] {
    const F: [u32; 24] = {
        let mut f = [0; 24];
        let mut i = 0;
        while i < 24 {
            f[i] = 0xffbe + i as u32;
            i += 1;
        }
        f
    };
    match key {
        0x70..=F24 => std::slice::from_ref(&F[usize::from(key - 0x70)]),
        0xA0 => &[0xffe1],
        0xA1 => &[0xffe2],
        0xA2 => &[0xffe3],
        0xA3 => &[0xffe4],
        // Right Alt is ISO_Level3_Shift (AltGr) on many layouts.
        0xA5 => &[0xffea, 0xfe03],
        0x14 => &[0xffe5],
        0x13 => &[0xff13, 0xff6b],
        0x91 => &[0xff14],
        0x2D => &[0xff63],
        // The number pad by either face, so NumLock does not matter.
        0x60 => &[0xffb0, 0xff9e],
        0x6A => &[0xffaa],
        0x6F => &[0xffaf],
        _ => &[],
    }
}

/// Whether the physical key with this evdev code and these keysyms is `key`.
fn is_key(key: u16, evdev: u32, symbols: &[u32]) -> bool {
    keysyms(key).iter().any(|k| symbols.contains(k))
        // The usual keymap gives F13 and up media keysyms, so go by position too.
        || (F13..=F24).contains(&key) && evdev == EVDEV_F13 + u32::from(key - F13)
}

/// Of `keys`, those one of the pressed physical keys stands for.
fn matching<'a>(keys: &[u16], pressed: impl Iterator<Item = (u32, &'a [u32])> + Clone) -> Vec<u16> {
    keys.iter()
        .copied()
        .filter(|&key| {
            pressed
                .clone()
                .any(|(evdev, symbols)| is_key(key, evdev, symbols))
        })
        .collect()
}

#[cfg(test)]
mod tests;
