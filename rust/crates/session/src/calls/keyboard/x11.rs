//! `XQueryKeymap` over a connection of our own, with the server's keycode-to-keysym table.

use x11rb::connection::Connection as _;
use x11rb::protocol::Event;
use x11rb::protocol::xproto::ConnectionExt as _;
use x11rb::rust_connection::RustConnection;

/// X keycodes are evdev codes moved up by this under the usual drivers.
const EVDEV_OFFSET: u32 = 8;

#[derive(Default)]
pub(super) struct Keyboard {
    connection: Option<RustConnection>,
    /// Keysyms of each keycode from the lowest; empty when it has to be asked for again.
    table: Vec<Vec<u32>>,
}

impl Keyboard {
    pub fn held(&mut self, keys: &[u16]) -> Vec<u16> {
        self.query(keys).unwrap_or_else(|| {
            // Start over next time.
            *self = Self::default();
            Vec::new()
        })
    }

    fn query(&mut self, keys: &[u16]) -> Option<Vec<u16>> {
        if self.connection.is_none() {
            self.connection = Some(x11rb::connect(None).ok()?.0);
        }
        let connection = self.connection.as_ref()?;
        // Every client hears of a layout or mapping change.
        while let Some(event) = connection.poll_for_event().ok()? {
            if matches!(event, Event::MappingNotify(_)) {
                self.table.clear();
            }
        }
        let lowest = connection.setup().min_keycode;
        if self.table.is_empty() {
            let count = connection.setup().max_keycode - lowest + 1;
            let mapping = connection
                .get_keyboard_mapping(lowest, count)
                .ok()?
                .reply()
                .ok()?;
            let width = usize::from(mapping.keysyms_per_keycode).max(1);
            self.table = mapping.keysyms.chunks(width).map(<[u32]>::to_vec).collect();
        }
        let bits = connection.query_keymap().ok()?.reply().ok()?.keys;
        let pressed = self
            .table
            .iter()
            .enumerate()
            .filter_map(|(index, symbols)| {
                let code = usize::from(lowest) + index;
                let down = bits.get(code / 8)? & (1 << (code % 8)) != 0;
                let evdev = u32::try_from(code).ok()?.checked_sub(EVDEV_OFFSET)?;
                down.then_some((evdev, symbols.as_slice()))
            });
        Some(super::matching(keys, pressed))
    }
}
