//! The compositor owns Wayland shortcuts. On X11, XI2 delivers passive key events
//! without grabbing the shortcut away from the foreground application.
use crate::shell::hotkeys::{
    ChordMatcher, HotkeyBackend, HotkeyEvent, HotkeySource, VoiceBindings,
};
use aaacord_session::calls::keyboard::{self, VoiceShortcuts};
use aaacord_state::shortcuts::Key;
use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};
use tokio::sync::mpsc;
use x11rb::{
    connection::Connection as _,
    protocol::{
        Event,
        xinput::{self, ConnectionExt as _, XIEventMask},
        xkb::{self, ConnectionExt as _},
        xproto::{
            AtomEnum, ClientMessageEvent, ConnectionExt as _, CreateWindowAux, EventMask, Window,
            WindowClass,
        },
    },
    rust_connection::RustConnection,
};

pub fn backend(
    bindings: VoiceBindings,
    events: mpsc::UnboundedSender<HotkeyEvent>,
) -> Option<Box<dyn HotkeyBackend>> {
    if keyboard::is_wayland() {
        let mut backend = WaylandBackend;
        backend.set_bindings(bindings);
        Some(Box::new(backend))
    } else if keyboard::is_x11() {
        Some(Box::new(X11Backend::new(bindings, events)?))
    } else {
        None
    }
}

struct WaylandBackend;

impl HotkeyBackend for WaylandBackend {
    fn set_bindings(&mut self, bindings: VoiceBindings) {
        keyboard::set_voice_shortcuts(VoiceShortcuts {
            mute: Some(bindings.mute),
            deafen: Some(bindings.deafen),
        });
    }
}

impl Drop for WaylandBackend {
    fn drop(&mut self) {
        keyboard::release_shortcuts();
    }
}

/// The first level of the active group names the key, as it does in a focused window. A symbol
/// outside ASCII, such as a Cyrillic letter, falls back to the key's US position.
/// The usual evdev layout gives F13-F24 media symbols, so prefer their positions.
pub(crate) fn x11_keycode_to_key(evdev: Option<u32>, syms: &[u32]) -> Option<Key> {
    if let Some(code @ 183..=194) = evdev {
        return Some(Key(Key::F1.0 + 12 + (code - 183) as i32));
    }
    let sym = *syms.first().filter(|&&sym| sym != 0)?;
    Some(match sym {
        0x41..=0x5A => Key(Key::A.0 + (sym - 0x41) as i32),
        0xfe03 | 0xff7e => Key::RIGHT_ALT, // AltGr, Mode_switch
        0xffe7 => Key::LEFT_ALT,           // Meta
        0xffe8 => Key::RIGHT_ALT,
        0xff6b => Key::PAUSE, // Break
        0xff8d => Key::ENTER,
        0xff9e => Key::NUM_PAD_0, // KP_Insert
        0xff9c => Key(75),        // KP_End
        0xff99 => Key(76),        // KP_Down
        0xff9b => Key(77),        // KP_Page_Down
        0xff96 => Key(78),        // KP_Left
        0xff9d => Key(79),        // KP_Begin
        0xff98 => Key(80),        // KP_Right
        0xff95 => Key(81),        // KP_Home
        0xff97 => Key(82),        // KP_Up
        0xff9a => Key(83),        // KP_Page_Up
        0xff9f => Key(88),        // KP_Delete
        _ => match keyboard::key_for_keysym(sym) {
            Some(key) => key,
            None if (0x20..=0x7e).contains(&sym) => return None,
            None => us_position(evdev?)?,
        },
    })
}

/// The letter and punctuation positions GPUI falls back to, by evdev code.
fn us_position(evdev: u32) -> Option<Key> {
    let (first, syms): (u32, &[u8]) = match evdev {
        16..=27 => (16, b"qwertyuiop[]"),
        30..=41 => (30, b"asdfghjkl;'`"),
        43..=53 => (43, b"\\zxcvbnm,./"),
        _ => return None,
    };
    keyboard::key_for_keysym(u32::from(syms[(evdev - first) as usize]))
}

/// The first level of a key in an XKB group, brought into the groups the key has.
fn group_base(group_info: u8, width: u8, syms: &[u32], group: u8) -> Option<u32> {
    let count = group_info & 0x0F;
    if count == 0 {
        return None;
    }
    let group = match group_info & 0xC0 {
        _ if group < count => group,
        0x40 => count - 1, // clamp
        0x80 => Some((group_info >> 4) & 3)
            .filter(|&to| to < count)
            .unwrap_or(0), // redirect
        _ => group % count,
    };
    syms.get(usize::from(group) * usize::from(width)).copied()
}

/// One table of keys by keycode for each of XKB's four groups.
type Keymaps = [Vec<Option<Key>>; 4];

fn keymaps(conn: &RustConnection) -> Option<Keymaps> {
    let map = conn
        .xkb_get_map(
            xkb::ID::USE_CORE_KBD.into(),
            xkb::MapPart::KEY_SYMS,
            0u16.into(),
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0u16.into(),
            0,
            0,
            0,
            0,
            0,
            0,
        )
        .ok()?
        .reply()
        .ok()?;
    let first = usize::from(map.first_key_sym);
    let keys = map.map.syms_rtrn?;
    Some(std::array::from_fn(|group| {
        let mut table = vec![None; first];
        table.extend(keys.iter().enumerate().map(|(i, key)| {
            let sym = group_base(key.group_info, key.width, &key.syms, group as u8)?;
            x11_keycode_to_key(((first + i) as u32).checked_sub(8), &[sym])
        }));
        table
    }))
}

fn group(conn: &RustConnection) -> Option<usize> {
    let state = conn
        .xkb_get_state(xkb::ID::USE_CORE_KBD.into())
        .ok()?
        .reply()
        .ok()?;
    Some(usize::from(u8::from(state.group) & 3))
}

/// Reads the keyboard. `pressed` keeps what a held key was when it went down, in any group.
fn sync(
    conn: &RustConnection,
    table: &[Option<Key>],
    pressed: &HashMap<usize, Key>,
    matcher: &mut ChordMatcher,
) -> Option<()> {
    let bits = conn.query_keymap().ok()?.reply().ok()?.keys;
    matcher.sync_held(|key| {
        (0..bits.len() * 8).any(|code| {
            bits[code / 8] & (1 << (code % 8)) != 0
                && pressed
                    .get(&code)
                    .copied()
                    .or_else(|| table.get(code).copied().flatten())
                    == Some(key)
        })
    });
    Some(())
}

struct X11Backend {
    conn: Arc<RustConnection>,
    wake_window: Window,
    stop: Arc<AtomicBool>,
    bindings: Arc<Mutex<VoiceBindings>>,
    worker: Option<JoinHandle<()>>,
}

impl X11Backend {
    fn new(bindings: VoiceBindings, events: mpsc::UnboundedSender<HotkeyEvent>) -> Option<Self> {
        let (conn, screen) = x11rb::connect(None).ok()?;
        // From 2.1, raw events arrive even while another client, such as a game, grabs the keyboard.
        if conn
            .xinput_xi_query_version(2, 1)
            .ok()?
            .reply()
            .ok()?
            .major_version
            < 2
        {
            return None;
        }
        if !conn.xkb_use_extension(1, 0).ok()?.reply().ok()?.supported {
            return None;
        }
        // An XKB client hears of a new keymap through XKB, not the core MappingNotify.
        let changes = xkb::EventType::MAP_NOTIFY | xkb::EventType::NEW_KEYBOARD_NOTIFY;
        conn.xkb_select_events(
            xkb::ID::USE_CORE_KBD.into(),
            0u16.into(),
            changes,
            xkb::MapPart::KEY_SYMS,
            xkb::MapPart::KEY_SYMS,
            &xkb::SelectEventsAux::new(),
        )
        .ok()?
        .check()
        .ok()?;
        let root = conn.setup().roots[screen].root;
        let wake_window = conn.generate_id().ok()?;
        conn.create_window(
            0,
            wake_window,
            root,
            0,
            0,
            1,
            1,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new(),
        )
        .ok()?
        .check()
        .ok()?;
        conn.xinput_xi_select_events(
            root,
            &[xinput::EventMask {
                deviceid: 1, // XIAllMasterDevices
                mask: vec![XIEventMask::RAW_KEY_PRESS | XIEventMask::RAW_KEY_RELEASE],
            }],
        )
        .ok()?
        .check()
        .ok()?;
        let mut tables = Some(keymaps(&conn)?);
        let mut matcher = ChordMatcher::new(bindings.clone());
        sync(
            &conn,
            &tables.as_ref()?[group(&conn)?],
            &HashMap::new(),
            &mut matcher,
        )?;
        let mut backend = Self {
            conn: Arc::new(conn),
            wake_window,
            stop: Arc::new(AtomicBool::new(false)),
            bindings: Arc::new(Mutex::new(bindings)),
            worker: None,
        };
        let conn = backend.conn.clone();
        let stop = backend.stop.clone();
        let shared = backend.bindings.clone();
        backend.worker = Some(
            thread::Builder::new()
                .name("houki-hotkeys".into())
                .spawn(move || {
                    let mut last_event = Instant::now();
                    // An event read ahead while looking for an auto-repeat.
                    let mut pending = None;
                    let mut pressed = HashMap::new();
                    loop {
                        let event = match pending.take() {
                            Some(event) => event,
                            None => match conn.wait_for_event() {
                                Ok(event) => event,
                                Err(_) => break,
                            },
                        };
                        if stop.load(Ordering::Acquire) {
                            break;
                        }
                        let (code, down) = match event {
                            Event::MappingNotify(_)
                            | Event::XkbMapNotify(_)
                            | Event::XkbNewKeyboardNotify(_) => {
                                tables = None;
                                continue;
                            }
                            Event::XinputRawKeyPress(ev) => {
                                if u32::from(ev.flags)
                                    & u32::from(xinput::KeyEventFlags::KEY_REPEAT)
                                    != 0
                                {
                                    continue;
                                }
                                (ev.detail, true)
                            }
                            Event::XinputRawKeyRelease(ev) => {
                                // Some servers repeat a held key as a release and a press at the
                                // same instant, already queued together.
                                match conn.poll_for_event() {
                                    Ok(Some(Event::XinputRawKeyPress(next)))
                                        if next.detail == ev.detail && next.time == ev.time =>
                                    {
                                        continue;
                                    }
                                    Ok(next) => pending = next,
                                    Err(_) => break,
                                }
                                (ev.detail, false)
                            }
                            _ => continue,
                        };
                        if tables.is_none() {
                            tables = keymaps(&conn);
                        }
                        let Some(tables) = tables.as_ref() else { break };
                        let code = code as usize;
                        // A release names the key its press did, whatever the group is now.
                        let known = if down { None } else { pressed.remove(&code) };
                        let key = match known {
                            Some(key) => key,
                            None => {
                                let Some(group) = group(&conn) else { break };
                                let Some(&Some(key)) = tables[group].get(code) else {
                                    continue;
                                };
                                if down {
                                    pressed.insert(code, key);
                                }
                                key
                            }
                        };
                        let now = Instant::now();
                        if down {
                            if now.duration_since(last_event) > Duration::from_millis(50)
                                && let Some(group) = group(&conn)
                            {
                                let _ = sync(&conn, &tables[group], &pressed, &mut matcher);
                            }
                            matcher.refresh(&shared);
                            if let Some(action) = matcher.key_down(key) {
                                let _ = events.send(HotkeyEvent {
                                    action,
                                    source: HotkeySource::Passive,
                                });
                            }
                        } else {
                            matcher.key_up(key);
                        }
                        last_event = now;
                    }
                })
                .ok()?,
        );
        Some(backend)
    }
}

impl HotkeyBackend for X11Backend {
    fn set_bindings(&mut self, bindings: VoiceBindings) {
        if let Ok(mut current) = self.bindings.lock() {
            *current = bindings;
        }
    }
}

impl Drop for X11Backend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        let wake = ClientMessageEvent::new(32, self.wake_window, AtomEnum::INTEGER, [0u32; 5]);
        let _ = self
            .conn
            .send_event(false, self.wake_window, EventMask::NO_EVENT, wake);
        let _ = self.conn.flush();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
        let _ = self.conn.destroy_window(self.wake_window);
        let _ = self.conn.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn map_x11_keys_by_base_symbol_and_extended_function_position() {
        for i in 0..26 {
            for base in [0x41, 0x61] {
                assert_eq!(
                    x11_keycode_to_key(None, &[base + i]),
                    Some(Key(44 + i as i32))
                );
            }
        }
        for i in 0..10 {
            assert_eq!(
                x11_keycode_to_key(None, &[0x30 + i]),
                Some(Key(34 + i as i32))
            );
        }
        for i in 0..24 {
            assert_eq!(
                x11_keycode_to_key(None, &[0xffbe + i]),
                Some(Key(90 + i as i32))
            );
            if i >= 12 {
                assert_eq!(
                    x11_keycode_to_key(Some(171 + i), &[0x1008ff81]),
                    Some(Key(90 + i as i32))
                );
            }
        }
        for (sym, key) in [
            (0xffe1, 116),
            (0xffe2, 117),
            (0xffe3, 118),
            (0xffe4, 119),
            (0xffe9, 120),
            (0xffea, 121),
            (0xfe03, 121),
            (0xffeb, 70),
            (0xffec, 71),
            (0xff51, 23),
            (0xff52, 24),
            (0xff53, 25),
            (0xff54, 26),
            (0xff55, 19),
            (0xff56, 20),
            (0xff50, 22),
            (0xff57, 21),
            (0xff63, 31),
            (0xffff, 32),
            (0x1008ff12, 129),
        ] {
            assert_eq!(x11_keycode_to_key(None, &[sym]), Some(Key(key)));
        }
        assert_eq!(x11_keycode_to_key(None, &[]), None);
        assert_eq!(x11_keycode_to_key(None, &[0, 0x3b]), None);
        for (sym, key) in [
            (59, 140),
            (61, 141),
            (44, 142),
            (45, 143),
            (46, 144),
            (47, 145),
            (96, 146),
            (91, 149),
            (92, 150),
            (93, 151),
            (39, 152),
        ] {
            assert_eq!(x11_keycode_to_key(None, &[sym, 0x2d]), Some(Key(key)));
        }
        assert_eq!(x11_keycode_to_key(None, &[0x31, 0x3d]), Some(Key::D1));
    }

    #[test]
    fn a_symbol_outside_ascii_takes_the_us_position() {
        // Cyrillic soft sign and ve on M and D, and e acute, which GPUI has no position for.
        assert_eq!(x11_keycode_to_key(Some(50), &[0x6d8]), Some(Key::M));
        assert_eq!(x11_keycode_to_key(Some(32), &[0x6d7]), Some(Key::D));
        assert_eq!(x11_keycode_to_key(Some(3), &[0xe9]), None);
        assert_eq!(x11_keycode_to_key(None, &[0x6d8]), None);
        // A mapped symbol wins over the position, and an ASCII one is never replaced.
        assert_eq!(x11_keycode_to_key(Some(39), &[0x6d]), Some(Key::M));
        assert_eq!(x11_keycode_to_key(Some(50), &[0x2c]), Some(Key::OEM_COMMA));
        assert_eq!(x11_keycode_to_key(Some(50), &[0x26]), None);
        assert_eq!(x11_keycode_to_key(Some(50), &[0]), None);
        for (codes, syms) in [
            (16..=27, "qwertyuiop[]"),
            (30..=41, "asdfghjkl;'`"),
            (43..=53, "\\zxcvbnm,./"),
        ] {
            for (code, sym) in codes.zip(syms.chars()) {
                assert_eq!(us_position(code), keyboard::key_for_keysym(sym.into()));
                assert!(us_position(code).is_some(), "{sym}");
            }
        }
    }

    #[test]
    fn the_active_group_chooses_the_symbol() {
        let syms = [1, 2, 3, 4, 5, 6];
        for (group, sym) in [(0, 1), (1, 3), (2, 5), (3, 1)] {
            assert_eq!(group_base(3, 2, &syms, group), Some(sym), "wrap {group}");
        }
        assert_eq!(group_base(0x43, 2, &syms, 3), Some(5), "clamp");
        assert_eq!(
            group_base(0x80 | 0x10 | 3, 2, &syms, 3),
            Some(3),
            "redirect"
        );
        assert_eq!(
            group_base(0x80 | 0x30 | 3, 2, &syms, 3),
            Some(1),
            "bad redirect"
        );
        assert_eq!(group_base(1, 2, &[7, 8], 3), Some(7), "one group");
        assert_eq!(group_base(0, 0, &[], 0), None, "no symbols");
    }

    /// The XI2 listener against a private Xvfb, with keys made by `xdotool`. Run with `DISPLAY`
    /// pointing at it and `AAACORD_ALLOW_REAL_CAPTURE=1`.
    #[test]
    #[ignore = "needs a private Xvfb and xdotool"]
    fn real_x11_hotkeys() {
        use aaacord_state::shortcuts::{Action, Chord, Mods};
        use x11rb::protocol::xproto::{GrabMode, GrabStatus, InputFocus};

        assert_eq!(
            std::env::var("AAACORD_ALLOW_REAL_CAPTURE").as_deref(),
            Ok("1"),
            "only against a private X server"
        );
        let run = |program: &str, args: &[&str]| {
            let status = std::process::Command::new(program).args(args).status();
            assert!(status.unwrap().success(), "{program} {args:?}");
        };
        // By keycode: given a name, `xdotool` presses other modifiers along with it.
        const CTRL: &str = "37";
        const SHIFT: &str = "50";
        const M: &str = "58";
        const D: &str = "40";
        const F9: &str = "75";
        const US_Y: &str = "29";
        let key = |direction: &str, code: &str| run("xdotool", &[direction, code]);
        let press = |codes: &[&str]| {
            for &code in codes {
                key("keydown", code);
            }
        };
        let release = |codes: &[&str]| {
            for &code in codes.iter().rev() {
                key("keyup", code);
            }
        };
        let tap = |codes: &[&str]| {
            press(codes);
            release(codes);
        };
        run("setxkbmap", &["us"]);

        let bindings = VoiceBindings {
            mute: Chord::new(Key::M, Mods::CONTROL | Mods::SHIFT),
            deafen: Chord::new(Key::D, Mods::CONTROL | Mods::SHIFT),
        };
        assert_eq!(
            VoiceBindings::from_settings(&Default::default()),
            bindings,
            "default bindings"
        );
        let (events, mut received) = mpsc::unbounded_channel();
        let mut backend = X11Backend::new(bindings.clone(), events).expect("XI2 listener");

        // Everything heard until 400 ms pass after the first event, or 2 s pass with none.
        let mut heard = || {
            let mut actions = Vec::new();
            let mut deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                match received.try_recv() {
                    Ok(event) => {
                        assert_eq!(event.source, HotkeySource::Passive);
                        if actions.is_empty() {
                            deadline = Instant::now() + Duration::from_millis(400);
                        }
                        actions.push(event.action);
                        assert!(actions.len() < 20, "flood: {actions:?}");
                    }
                    Err(_) => thread::sleep(Duration::from_millis(5)),
                }
            }
            actions
        };
        let mute = [Action::MuteVoice];
        let deafen = [Action::DeafenVoice];

        for (code, expected) in [(M, mute), (D, deafen)] {
            for tapped in 1..=2 {
                tap(&[CTRL, SHIFT, code]);
                assert_eq!(heard(), expected, "{expected:?} tap {tapped}");
            }
            // The modifiers stay down between two taps of the key.
            press(&[CTRL, SHIFT]);
            for tapped in 1..=2 {
                tap(&[code]);
                assert_eq!(
                    heard(),
                    expected,
                    "{expected:?} held modifiers, tap {tapped}"
                );
            }
            release(&[CTRL, SHIFT]);
        }
        eprintln!("PASS chords: one event per tap");

        tap(&[M]);
        assert_eq!(heard(), [], "M alone");
        tap(&[CTRL, M]);
        assert_eq!(heard(), [], "Ctrl+M");
        eprintln!("PASS M and Ctrl+M: nothing");

        // Another client with focus and an active keyboard grab, as a game has.
        let (game, screen) = x11rb::connect(None).unwrap();
        let root = game.setup().roots[screen].root;
        let window = game.generate_id().unwrap();
        game.create_window(
            0,
            window,
            root,
            0,
            0,
            100,
            100,
            0,
            WindowClass::INPUT_ONLY,
            0,
            &CreateWindowAux::new().event_mask(EventMask::KEY_PRESS | EventMask::KEY_RELEASE),
        )
        .unwrap()
        .check()
        .unwrap();
        game.map_window(window).unwrap().check().unwrap();
        game.set_input_focus(InputFocus::PARENT, window, x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        let grab = game
            .grab_keyboard(
                false,
                window,
                x11rb::CURRENT_TIME,
                GrabMode::ASYNC,
                GrabMode::ASYNC,
            )
            .unwrap()
            .reply()
            .unwrap();
        assert_eq!(grab.status, GrabStatus::SUCCESS);
        assert_eq!(
            game.get_input_focus().unwrap().reply().unwrap().focus,
            window
        );
        // Key presses the game saw since the last call.
        let game_presses = || {
            game.get_input_focus().unwrap().reply().unwrap();
            let mut presses = 0;
            while let Some(event) = game.poll_for_event().unwrap() {
                presses += usize::from(matches!(event, Event::KeyPress(_)));
            }
            presses
        };
        game_presses();
        for (code, expected) in [(M, mute), (D, deafen)] {
            tap(&[CTRL, SHIFT, code]);
            assert_eq!(heard(), expected, "{expected:?} under a grab");
            assert_eq!(game_presses(), 3, "the game still gets the keys");
        }
        eprintln!("PASS focus and XGrabKeyboard elsewhere: heard, and the grabber gets the keys");

        press(&[CTRL, SHIFT, M]);
        thread::sleep(Duration::from_millis(1600));
        assert_eq!(heard(), mute, "held with auto-repeat");
        let repeated = game_presses();
        assert!(repeated > 10, "the server did not auto-repeat: {repeated}");
        release(&[CTRL, SHIFT, M]);
        assert_eq!(heard(), [], "release after auto-repeat");
        eprintln!(
            "PASS auto-repeat: one event for {} repeated presses",
            repeated - 3
        );
        game.ungrab_keyboard(x11rb::CURRENT_TIME)
            .unwrap()
            .check()
            .unwrap();
        game.destroy_window(window).unwrap().check().unwrap();

        backend.set_bindings(VoiceBindings {
            mute: Chord::new(Key::F9, Mods::NONE),
            ..bindings.clone()
        });
        tap(&[F9]);
        assert_eq!(heard(), mute, "F9 after rebinding");
        tap(&[CTRL, SHIFT, M]);
        assert_eq!(heard(), [], "old chord after rebinding");
        tap(&[CTRL, SHIFT, D]);
        assert_eq!(heard(), deafen, "the other binding is kept");
        backend.set_bindings(bindings.clone());
        tap(&[CTRL, SHIFT, M]);
        assert_eq!(heard(), mute, "bound back");
        tap(&[F9]);
        assert_eq!(heard(), [], "F9 after binding back");
        eprintln!("PASS set_bindings: new chord works, old one stops");

        run("setxkbmap", &["de"]);
        for (code, expected) in [(M, mute), (D, deafen)] {
            tap(&[CTRL, SHIFT, code]);
            assert_eq!(heard(), expected, "{expected:?} with de");
        }
        // M and D do not move between us and de; Y and Z do, so this needs the new keymap.
        backend.set_bindings(VoiceBindings {
            mute: Chord::new(Key(Key::A.0 + 25), Mods::CONTROL),
            ..bindings.clone()
        });
        tap(&[CTRL, US_Y]);
        assert_eq!(heard(), mute, "Ctrl+Z on the de layout");
        backend.set_bindings(bindings.clone());
        eprintln!("PASS setxkbmap de: chords work and the new keymap is read");

        // The group is changed the way a desktop's layout switcher changes it.
        game.xkb_use_extension(1, 0).unwrap().reply().unwrap();
        let lock_group = |group: xkb::Group| {
            game.xkb_latch_lock_state(
                xkb::ID::USE_CORE_KBD.into(),
                0u16.into(),
                0u16.into(),
                true,
                group,
                0u16.into(),
                false,
                0,
            )
            .unwrap()
            .check()
            .unwrap();
            let state = game.xkb_get_state(xkb::ID::USE_CORE_KBD.into()).unwrap();
            assert_eq!(state.reply().unwrap().group, group);
        };
        let chords_work = |heard: &mut dyn FnMut() -> Vec<Action>, layout: &str| {
            for (code, expected) in [(M, mute), (D, deafen)] {
                tap(&[CTRL, SHIFT, code]);
                assert_eq!(heard(), expected, "{expected:?} with {layout}");
            }
        };

        run("setxkbmap", &["ru"]);
        chords_work(&mut heard, "ru");
        run("setxkbmap", &["ru,us"]);
        chords_work(&mut heard, "ru,us with ru active");
        run("setxkbmap", &["us,ru"]);
        chords_work(&mut heard, "us,ru with us active");
        lock_group(xkb::Group::M2);
        chords_work(&mut heard, "us,ru with ru active");
        lock_group(xkb::Group::M1);
        eprintln!("PASS ru: chords work by position");

        // French has m where US has a semicolon, and a comma where US has m.
        const FR_M: &str = "47";
        run("setxkbmap", &["us,fr"]);
        for _ in 0..2 {
            lock_group(xkb::Group::M1);
            tap(&[CTRL, SHIFT, FR_M]);
            assert_eq!(heard(), [], "semicolon in us");
            tap(&[CTRL, SHIFT, M]);
            assert_eq!(heard(), mute, "m in us");
            lock_group(xkb::Group::M2);
            tap(&[CTRL, SHIFT, M]);
            assert_eq!(heard(), [], "comma in fr");
            tap(&[CTRL, SHIFT, FR_M]);
            assert_eq!(heard(), mute, "m in fr");
        }
        // The layout changes while the chord's key is down: its release still counts.
        press(&[CTRL, SHIFT, FR_M]);
        assert_eq!(heard(), mute, "fr m held");
        lock_group(xkb::Group::M1);
        release(&[CTRL, SHIFT, FR_M]);
        tap(&[CTRL, SHIFT, M]);
        assert_eq!(heard(), mute, "us m after a switch while held");
        eprintln!("PASS us,fr: the active group names the keys, switched while connected");

        run("setxkbmap", &["us"]);
        chords_work(&mut heard, "us again");

        let (done, dropped) = std::sync::mpsc::channel();
        let started = Instant::now();
        thread::spawn(move || {
            drop(backend);
            let _ = done.send(());
        });
        dropped
            .recv_timeout(Duration::from_secs(5))
            .expect("drop did not return");
        eprintln!("PASS drop returned in {:?}", started.elapsed());
        assert_eq!(
            received.try_recv(),
            Err(mpsc::error::TryRecvError::Disconnected),
            "the worker is gone"
        );
    }

    #[test]
    fn numpad_navigation_faces_are_independent_of_numlock() {
        for (i, off) in [
            0xff9e, 0xff9c, 0xff99, 0xff9b, 0xff96, 0xff9d, 0xff98, 0xff95, 0xff97, 0xff9a,
        ]
        .into_iter()
        .enumerate()
        {
            let on = 0xffb0 + i as u32;
            for symbols in [&[off, on], &[on, off]] {
                assert_eq!(x11_keycode_to_key(None, symbols), Some(Key(74 + i as i32)));
            }
        }
        for (sym, key) in [
            (0xff9f, 88),
            (0xffae, 88),
            (0xffaf, 89),
            (0xffaa, 84),
            (0xffab, 85),
            (0xffad, 87),
        ] {
            assert_eq!(x11_keycode_to_key(None, &[sym]), Some(Key(key)));
        }
    }
}
