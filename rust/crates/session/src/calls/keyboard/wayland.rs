//! A second `wl_keyboard` on the UI toolkit's own connection. The compositor sends it the
//! same keys, with the physical key code the toolkit drops: left from right, number pad from
//! number row. Nothing is read from the socket here; whoever reads it for the toolkit queues
//! our events too, and [`Keyboard::pump`] takes them in.

use std::collections::{HashMap, HashSet};
use std::ffi::c_void;
use wayland_client::backend::Backend;
use wayland_client::protocol::{wl_keyboard, wl_registry, wl_seat};
use wayland_client::{Connection, Dispatch, EventQueue, QueueHandle, WEnum};
use xkbcommon::xkb;

#[derive(Default)]
pub(super) struct Held {
    /// Keys pressed while one of our surfaces had this seat's focus.
    pressed: HashSet<(u32, u32)>,
    /// Each seat's keysyms by evdev code.
    tables: HashMap<u32, HashMap<u32, Vec<u32>>>,
}

impl Held {
    pub fn press(&mut self, seat: u32, code: u32, down: bool) {
        if down {
            self.pressed.insert((seat, code));
        } else {
            self.pressed.remove(&(seat, code));
        }
    }

    /// Focus came or went. Keys held on arrival were pressed elsewhere and do not count.
    pub fn release(&mut self, seat: u32) {
        self.pressed.retain(|&(s, _)| s != seat);
    }

    pub fn map(&mut self, seat: u32, table: HashMap<u32, Vec<u32>>) {
        self.release(seat);
        self.tables.insert(seat, table);
    }

    pub fn held(&self, keys: &[u16]) -> Vec<u16> {
        let pressed = self.pressed.iter().map(|&(seat, code)| {
            let symbols = self.tables.get(&seat).and_then(|table| table.get(&code));
            (code, symbols.map_or(&[][..], Vec::as_slice))
        });
        super::matching(keys, pressed)
    }
}

#[derive(Default)]
struct State {
    held: Held,
    seats: HashMap<u32, (wl_seat::WlSeat, Option<wl_keyboard::WlKeyboard>)>,
}

pub(super) struct Keyboard {
    connection: Connection,
    queue: EventQueue<State>,
    state: State,
}

impl Keyboard {
    /// # Safety
    /// `display` is a live `wl_display` that outlives the value returned.
    pub unsafe fn new(display: *mut c_void) -> Result<Self, String> {
        // SAFETY: the caller's promise. A guest backend never disconnects the display.
        let backend = unsafe { Backend::from_foreign_display(display.cast()) };
        let connection = Connection::from_backend(backend);
        let mut queue = connection.new_event_queue();
        connection.display().get_registry(&queue.handle(), ());
        let mut state = State::default();
        // Globals, then each seat's capabilities, then its keymap.
        for _ in 0..3 {
            queue
                .roundtrip(&mut state)
                .map_err(|error| error.to_string())?;
        }
        Ok(Self {
            connection,
            queue,
            state,
        })
    }

    pub fn pump(&mut self) {
        if self.queue.dispatch_pending(&mut self.state).is_err() {
            self.state.held.pressed.clear();
        }
        let _ = self.connection.flush();
    }

    pub fn held(&mut self, keys: &[u16]) -> Vec<u16> {
        self.pump();
        self.state.held.held(keys)
    }
}

impl Drop for Keyboard {
    fn drop(&mut self) {
        for (_, keyboard) in self.state.seats.values() {
            if let Some(keyboard) = keyboard {
                keyboard.release();
            }
        }
        let _ = self.connection.flush();
    }
}

impl Dispatch<wl_registry::WlRegistry, ()> for State {
    fn event(
        state: &mut Self,
        registry: &wl_registry::WlRegistry,
        event: wl_registry::Event,
        _: &(),
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        match event {
            wl_registry::Event::Global {
                name,
                interface,
                version,
            } if interface == "wl_seat" => {
                // 3 has `release`; nothing later is wanted.
                if version >= 3 {
                    let seat = registry.bind(name, version.min(5), queue, name);
                    state.seats.insert(name, (seat, None));
                }
            }
            wl_registry::Event::GlobalRemove { name } => {
                state.seats.remove(&name);
                state.held.release(name);
            }
            _ => {}
        }
    }
}

impl Dispatch<wl_seat::WlSeat, u32> for State {
    fn event(
        state: &mut Self,
        seat: &wl_seat::WlSeat,
        event: wl_seat::Event,
        &name: &u32,
        _: &Connection,
        queue: &QueueHandle<Self>,
    ) {
        let wl_seat::Event::Capabilities {
            capabilities: WEnum::Value(capabilities),
        } = event
        else {
            return;
        };
        let Some((_, keyboard)) = state.seats.get_mut(&name) else {
            return;
        };
        if capabilities.contains(wl_seat::Capability::Keyboard) {
            keyboard.get_or_insert_with(|| seat.get_keyboard(queue, name));
        } else if let Some(keyboard) = keyboard.take() {
            keyboard.release();
            state.held.release(name);
        }
    }
}

impl Dispatch<wl_keyboard::WlKeyboard, u32> for State {
    fn event(
        state: &mut Self,
        _: &wl_keyboard::WlKeyboard,
        event: wl_keyboard::Event,
        &seat: &u32,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        match event {
            wl_keyboard::Event::Keymap {
                format: WEnum::Value(wl_keyboard::KeymapFormat::XkbV1),
                fd,
                size,
            } => {
                let context = xkb::Context::new(xkb::CONTEXT_NO_FLAGS);
                // SAFETY: the compositor's keymap, mapped privately and only read.
                let keymap = unsafe {
                    xkb::Keymap::new_from_fd(
                        &context,
                        fd,
                        size as usize,
                        xkb::KEYMAP_FORMAT_TEXT_V1,
                        xkb::KEYMAP_COMPILE_NO_FLAGS,
                    )
                };
                let table = keymap.ok().flatten().map(|keymap| table(&keymap));
                state.held.map(seat, table.unwrap_or_default());
            }
            wl_keyboard::Event::Enter { .. } | wl_keyboard::Event::Leave { .. } => {
                state.held.release(seat);
            }
            wl_keyboard::Event::Key {
                key,
                state: WEnum::Value(pressed),
                ..
            } => state
                .held
                .press(seat, key, pressed == wl_keyboard::KeyState::Pressed),
            _ => {}
        }
    }
}

/// Every keysym each key can give, in any layout and level.
pub(super) fn table(keymap: &xkb::Keymap) -> HashMap<u32, Vec<u32>> {
    let mut table = HashMap::new();
    for code in keymap.min_keycode().raw()..=keymap.max_keycode().raw() {
        let key = xkb::Keycode::new(code);
        let mut symbols = Vec::new();
        for layout in 0..keymap.num_layouts_for_key(key) {
            for level in 0..keymap.num_levels_for_key(key, layout) {
                let found = keymap.key_get_syms_by_level(key, layout, level);
                symbols.extend(found.iter().map(|s| s.raw()));
            }
        }
        // XKB codes are evdev codes moved up by eight.
        if let Some(evdev) = code.checked_sub(8) {
            table.insert(evdev, symbols);
        }
    }
    table
}
