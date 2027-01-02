//! Background voice shortcuts. Only matched actions cross into the UI.
use aaacord_state::{
    Settings,
    shortcuts::{Action, Chord, Key, Mods},
};
use std::{collections::HashSet, sync::Mutex};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct VoiceBindings {
    pub mute: Chord,
    pub deafen: Chord,
}

impl VoiceBindings {
    pub fn from_settings(settings: &Settings) -> Self {
        Self {
            mute: Action::MuteVoice.chord(settings),
            deafen: Action::DeafenVoice.chord(settings),
        }
    }

    fn chords(&self) -> [(Action, &Chord); 2] {
        [
            (Action::MuteVoice, &self.mute),
            (Action::DeafenVoice, &self.deafen),
        ]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HotkeySource {
    /// Raw Input and XI2 leave focused shortcuts to the ordinary key handler.
    Passive,
    /// The desktop owns this shortcut even when a Houki window has focus.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    Intercepted,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HotkeyEvent {
    pub action: Action,
    pub source: HotkeySource,
}

pub trait HotkeyBackend {
    fn set_bindings(&mut self, bindings: VoiceBindings);
}

const MODIFIERS: [Key; 8] = [
    Key::LEFT_CTRL,
    Key::RIGHT_CTRL,
    Key::LEFT_SHIFT,
    Key::RIGHT_SHIFT,
    Key::LEFT_ALT,
    Key::RIGHT_ALT,
    Key(70),
    Key(71),
];

pub struct ChordMatcher {
    bindings: VoiceBindings,
    held_keys: HashSet<Key>,
    held_mods: HashSet<Key>,
    fired: Vec<Action>,
}

impl ChordMatcher {
    pub fn new(bindings: VoiceBindings) -> Self {
        Self {
            bindings,
            held_keys: HashSet::new(),
            held_mods: HashSet::new(),
            fired: Vec::new(),
        }
    }

    pub fn set_bindings(&mut self, bindings: VoiceBindings) {
        if self.bindings != bindings {
            self.fired.clear();
            self.bindings = bindings;
        }
    }

    pub(crate) fn refresh(&mut self, shared: &Mutex<VoiceBindings>) {
        if let Ok(current) = shared.lock()
            && *current != self.bindings
        {
            self.set_bindings(current.clone());
        }
    }

    pub fn key_down(&mut self, key: Key) -> Option<Action> {
        if key.is_modifier() {
            self.held_mods.insert(key);
            return None;
        }
        let held = |k| self.held_mods.contains(&k);
        if !self.held_keys.insert(key) || held(Key(70)) || held(Key(71)) {
            return None;
        }
        let mods = Mods::new(
            held(Key::LEFT_CTRL) || held(Key::RIGHT_CTRL),
            held(Key::LEFT_SHIFT) || held(Key::RIGHT_SHIFT),
            held(Key::LEFT_ALT) || held(Key::RIGHT_ALT),
        );
        let mut best = None;
        let mut longest = 0;
        for (action, chord) in self.bindings.chords() {
            if self.fired.contains(&action) {
                continue;
            }
            if chord.is_multi() && mods.contains(chord.mods) {
                let keys = chord.key_list();
                if keys.len() > longest && keys.iter().all(|k| self.held_keys.contains(k)) {
                    best = Some(action);
                    longest = keys.len();
                }
            }
        }
        let action = best.or_else(|| {
            self.bindings
                .chords()
                .into_iter()
                .find_map(|(action, chord)| {
                    if self.fired.contains(&action) || chord.is_multi() || chord.key == Key::NONE {
                        return None;
                    }
                    let alias = mods == Mods::CONTROL
                        && chord.mods == mods
                        && matches!(
                            (key, chord.key),
                            (Key::ADD, Key::OEM_PLUS) | (Key::SUBTRACT, Key::OEM_MINUS)
                        );
                    (*chord == Chord::new(key, mods) || alias).then_some(action)
                })
        })?;
        self.fired.push(action);
        Some(action)
    }

    pub fn key_up(&mut self, key: Key) {
        self.held_mods.remove(&key);
        self.held_keys.remove(&key);
        self.rearm();
    }

    pub fn sync_held(&mut self, is_down: impl Fn(Key) -> bool) {
        self.held_keys.retain(|&k| is_down(k));
        self.held_mods.retain(|&k| is_down(k));
        self.held_mods
            .extend(MODIFIERS.into_iter().filter(|&k| is_down(k)));
        self.rearm();
    }

    fn rearm(&mut self) {
        self.fired.retain(|action| {
            let chord = if *action == Action::MuteVoice {
                &self.bindings.mute
            } else {
                &self.bindings.deafen
            };
            chord.key_list().iter().all(|k| self.held_keys.contains(k))
        });
    }
}

/// Restore modifier sides and keypad positions lost in generic Windows virtual keys.
#[cfg(any(windows, test))]
pub fn normalize_raw_keyboard(
    vkey: u16,
    make_code: u16,
    flags: u16,
    shift_vkey: impl Fn(u16) -> u16,
) -> Option<(Key, bool)> {
    const RI_KEY_BREAK: u16 = 1;
    const RI_KEY_E0: u16 = 2;
    const RI_KEY_E1: u16 = 4;
    const OVERRUN: u16 = 0xFF;
    let e0 = flags & RI_KEY_E0 != 0;
    let vk = match vkey {
        OVERRUN => return None,
        0x10 => {
            if shift_vkey(make_code) == 0xA1 {
                0xA1
            } else {
                0xA0
            }
        }
        0x11 if flags & RI_KEY_E1 != 0 => return None, // Pause prefix
        0x11 => {
            if e0 {
                0xA3
            } else {
                0xA2
            }
        }
        0x12 => {
            if e0 {
                0xA5
            } else {
                0xA4
            }
        }
        _ if e0 => vkey,
        0x2D => 0x60,
        0x23 => 0x61,
        0x28 => 0x62,
        0x22 => 0x63,
        0x25 => 0x64,
        0x0C => 0x65,
        0x27 => 0x66,
        0x24 => 0x67,
        0x26 => 0x68,
        0x21 => 0x69,
        0x2E => 0x6E,
        _ => vkey,
    };
    Key::from_virtual_key(vk).map(|k| (k, flags & RI_KEY_BREAK == 0))
}

pub struct HotkeyController {
    interactive: bool,
    bindings: Option<VoiceBindings>,
    backend: Option<Box<dyn HotkeyBackend>>,
}

impl HotkeyController {
    pub fn new(interactive: bool) -> Self {
        Self {
            interactive,
            bindings: None,
            backend: None,
        }
    }

    /// False outside an interactive shell, and for good once released.
    pub fn is_active(&self) -> bool {
        self.interactive
    }

    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    pub fn configure(
        &mut self,
        settings: &Settings,
        factory: impl FnOnce(VoiceBindings) -> Option<Box<dyn HotkeyBackend>>,
    ) {
        if !self.interactive {
            return;
        }
        let next = VoiceBindings::from_settings(settings);
        if self.bindings.as_ref() == Some(&next) {
            return;
        }
        self.bindings = Some(next.clone());
        if let Some(backend) = self.backend.as_mut() {
            backend.set_bindings(next);
        } else {
            self.backend = factory(next);
        }
    }

    /// Whether a background voice shortcut is dispatched now. A focused window may handle
    /// it locally unless a text box wants the chord; a capturing key field gets nothing.
    pub fn should_dispatch_for(
        event: HotkeyEvent,
        focused: bool,
        capturing: bool,
        blocked_by_typing: bool,
    ) -> bool {
        matches!(event.action, Action::MuteVoice | Action::DeafenVoice)
            && !capturing
            && !(focused && blocked_by_typing)
    }

    /// Final: settings may still change on the way out.
    pub fn release(&mut self) {
        self.interactive = false;
        self.backend = None;
        self.bindings = None;
    }
}

#[cfg(windows)]
pub(crate) use win32::win32_backend;

#[cfg(windows)]
mod win32 {
    use super::*;
    use std::{
        cell::{Cell, RefCell},
        sync::{Arc, Once, mpsc::sync_channel},
        thread::{self, JoinHandle},
        time::{Duration, Instant},
    };
    use tokio::sync::mpsc;
    use windows::{
        Win32::{
            Foundation::{HINSTANCE, HWND, LPARAM, LRESULT, WPARAM},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Input::{
                    GetRawInputData, HRAWINPUT,
                    KeyboardAndMouse::{GetAsyncKeyState, MAPVK_VSC_TO_VK_EX, MapVirtualKeyW},
                    RAWINPUT, RAWINPUTDEVICE, RAWINPUTHEADER, RID_INPUT, RIDEV_INPUTSINK,
                    RIDEV_REMOVE, RIM_TYPEKEYBOARD, RegisterRawInputDevices,
                },
                WindowsAndMessaging::{
                    CREATESTRUCTW, CreateWindowExW, DefWindowProcW, DestroyWindow,
                    DispatchMessageW, GWLP_USERDATA, GetMessageW, GetWindowLongPtrW, HWND_MESSAGE,
                    MSG, PostMessageW, PostQuitMessage, RegisterClassW, SetWindowLongPtrW,
                    WM_CLOSE, WM_DESTROY, WM_INPUT, WM_NCCREATE, WNDCLASSW,
                },
            },
        },
        core::{PCWSTR, w},
    };

    const CLASS: PCWSTR = w!("AaacordHotkeysMessageWindow");
    static REGISTER: Once = Once::new();

    struct State {
        bindings: Arc<Mutex<VoiceBindings>>,
        matcher: RefCell<ChordMatcher>,
        last: Cell<Option<Instant>>,
        registered: Cell<bool>,
        events: mpsc::UnboundedSender<HotkeyEvent>,
    }

    impl State {
        fn input(&self, handle: HRAWINPUT) {
            let mut raw = RAWINPUT::default();
            let mut size = size_of::<RAWINPUT>() as u32;
            // SAFETY: the handle is valid for WM_INPUT. The aligned buffer holds a
            // keyboard record, and the header tag selects the active union member.
            let kb = unsafe {
                let read = GetRawInputData(
                    handle,
                    RID_INPUT,
                    Some((&raw mut raw).cast()),
                    &mut size,
                    size_of::<RAWINPUTHEADER>() as u32,
                );
                if read == u32::MAX || raw.header.dwType != RIM_TYPEKEYBOARD.0 {
                    return;
                }
                raw.data.keyboard
            };
            let Some((key, down)) =
                normalize_raw_keyboard(kb.VKey, kb.MakeCode, kb.Flags, |code| {
                    // SAFETY: a scan code and a documented mapping mode.
                    unsafe { MapVirtualKeyW(u32::from(code), MAPVK_VSC_TO_VK_EX) as u16 }
                })
            else {
                return;
            };
            let now = Instant::now();
            let last = self.last.replace(Some(now));
            let Ok(mut matcher) = self.matcher.try_borrow_mut() else {
                return;
            };
            if !down {
                matcher.key_up(key);
                return;
            }
            if last.is_none_or(|t| now.duration_since(t) > Duration::from_millis(50)) {
                // SAFETY: only mapped virtual keys are queried.
                matcher.sync_held(|k| {
                    k.virtual_key()
                        .is_some_and(|vk| unsafe { GetAsyncKeyState(i32::from(vk)) < 0 })
                });
            }
            matcher.refresh(&self.bindings);
            if let Some(action) = matcher.key_down(key) {
                let _ = self.events.send(HotkeyEvent {
                    action,
                    source: HotkeySource::Passive,
                });
            }
        }
    }

    fn register(target: Option<HWND>) -> windows::core::Result<()> {
        let device = RAWINPUTDEVICE {
            usUsagePage: 1,
            usUsage: 6,
            dwFlags: if target.is_some() {
                RIDEV_INPUTSINK
            } else {
                RIDEV_REMOVE
            },
            hwndTarget: target.unwrap_or_default(),
        };
        // SAFETY: the window belongs to the calling thread, or is null on removal.
        unsafe { RegisterRawInputDevices(&[device], size_of::<RAWINPUTDEVICE>() as u32) }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        // SAFETY: the owning thread keeps State in place through destruction. Only
        // this thread dereferences it. WM_NCCREATE supplies a valid CREATESTRUCTW.
        unsafe {
            match msg {
                WM_NCCREATE => {
                    let create = &*(lparam.0 as *const CREATESTRUCTW);
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, create.lpCreateParams as isize);
                }
                WM_INPUT => {
                    let ptr = GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *const State;
                    if let Some(state) = ptr.as_ref() {
                        state.input(HRAWINPUT(lparam.0 as _));
                    }
                }
                WM_CLOSE => {
                    let _ = DestroyWindow(hwnd);
                    return LRESULT(0);
                }
                WM_DESTROY => {
                    let ptr = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0) as *const State;
                    if ptr
                        .as_ref()
                        .is_some_and(|state| state.registered.replace(false))
                    {
                        let _ = register(None);
                    }
                    PostQuitMessage(0);
                    return LRESULT(0);
                }
                _ => {}
            }
            // DefWindowProc also cleans up foreground WM_INPUT packets.
            DefWindowProcW(hwnd, msg, wparam, lparam)
        }
    }

    fn create(state: &State) -> Option<HWND> {
        // SAFETY: static class name and procedure. The caller keeps state alive
        // until the window is destroyed on this same thread.
        unsafe {
            let instance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
            REGISTER.call_once(|| {
                let _ = RegisterClassW(&WNDCLASSW {
                    lpfnWndProc: Some(wnd_proc),
                    hInstance: instance,
                    lpszClassName: CLASS,
                    ..Default::default()
                });
            });
            let hwnd = CreateWindowExW(
                Default::default(),
                CLASS,
                w!(""),
                Default::default(),
                0,
                0,
                0,
                0,
                Some(HWND_MESSAGE),
                None,
                Some(instance),
                Some(std::ptr::from_ref(state).cast()),
            )
            .ok()?;
            if register(Some(hwnd)).is_err() {
                let _ = DestroyWindow(hwnd);
                return None;
            }
            state.registered.set(true);
            Some(hwnd)
        }
    }

    struct Win32Hotkeys {
        hwnd: HWND,
        thread: Option<JoinHandle<()>>,
        bindings: Arc<Mutex<VoiceBindings>>,
    }

    pub(crate) fn win32_backend(
        bindings: VoiceBindings,
        events: mpsc::UnboundedSender<HotkeyEvent>,
    ) -> Option<Box<dyn HotkeyBackend>> {
        let shared = Arc::new(Mutex::new(bindings.clone()));
        let current = shared.clone();
        let (tx, rx) = sync_channel(1);
        let thread = thread::Builder::new()
            .name("houki-hotkeys".into())
            .spawn(move || {
                let state = State {
                    bindings: current,
                    matcher: RefCell::new(ChordMatcher::new(bindings)),
                    events,
                    last: Cell::new(None),
                    registered: Cell::new(false),
                };
                let Some(hwnd) = create(&state) else {
                    let _ = tx.send(None);
                    return;
                };
                // SAFETY: all dispatch and destruction happen on the creating thread.
                unsafe {
                    if tx.send(Some(hwnd.0 as isize)).is_ok() {
                        let mut msg = MSG::default();
                        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                            DispatchMessageW(&msg);
                        }
                    }
                    if state.registered.get() {
                        let _ = DestroyWindow(hwnd);
                    }
                }
            })
            .ok()?;
        let Some(handle) = rx.recv().ok().flatten() else {
            let _ = thread.join();
            return None;
        };
        Some(Box::new(Win32Hotkeys {
            hwnd: HWND(handle as _),
            thread: Some(thread),
            bindings: shared,
        }))
    }

    impl HotkeyBackend for Win32Hotkeys {
        fn set_bindings(&mut self, bindings: VoiceBindings) {
            if let Ok(mut current) = self.bindings.lock() {
                *current = bindings;
            }
        }
    }

    impl Drop for Win32Hotkeys {
        fn drop(&mut self) {
            // SAFETY: post to the message-only window. Its owner destroys it.
            let posted = unsafe { PostMessageW(Some(self.hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
            // Joining a thread that never heard would hang the exit.
            if posted.is_ok()
                && let Some(thread) = self.thread.take()
            {
                let _ = thread.join();
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{cell::RefCell, rc::Rc};

    const WIN: [Key; 2] = [Key(70), Key(71)];

    fn defaults() -> ChordMatcher {
        ChordMatcher::new(VoiceBindings::from_settings(&Settings::default()))
    }

    fn bound(mute: Chord, deafen: Chord) -> ChordMatcher {
        ChordMatcher::new(VoiceBindings { mute, deafen })
    }

    /// Presses keys that complete no chord.
    fn hold(matcher: &mut ChordMatcher, keys: &[Key]) {
        for &key in keys {
            assert_eq!(matcher.key_down(key), None, "{key:?}");
        }
    }

    #[test]
    fn default_chords_take_either_side_of_each_modifier() {
        for ctrl in [Key::LEFT_CTRL, Key::RIGHT_CTRL] {
            for shift in [Key::LEFT_SHIFT, Key::RIGHT_SHIFT] {
                for (key, action) in [(Key::M, Action::MuteVoice), (Key::D, Action::DeafenVoice)] {
                    let mut matcher = defaults();
                    hold(&mut matcher, &[ctrl, shift]);
                    assert_eq!(matcher.key_down(key), Some(action));
                }
            }
        }
    }

    #[test]
    fn releasing_one_modifier_side_leaves_the_other_held() {
        let mut matcher = defaults();
        hold(
            &mut matcher,
            &[Key::LEFT_CTRL, Key::RIGHT_CTRL, Key::LEFT_SHIFT],
        );
        matcher.key_up(Key::LEFT_CTRL);
        assert_eq!(matcher.key_down(Key::M), Some(Action::MuteVoice));
        matcher.key_up(Key::M);
        matcher.key_up(Key::RIGHT_CTRL);
        assert_eq!(matcher.key_down(Key::M), None);
    }

    #[test]
    fn modifiers_must_match_and_the_windows_key_suppresses() {
        let mut matcher = defaults();
        hold(&mut matcher, &[Key::LEFT_CTRL, Key::M]);
        matcher.key_up(Key::M);
        hold(&mut matcher, &[Key::LEFT_SHIFT, Key::LEFT_ALT, Key::M]);
        matcher.key_up(Key::M);
        matcher.key_up(Key::LEFT_ALT);
        for win in WIN {
            hold(&mut matcher, &[win, Key::M]);
            matcher.key_up(win);
            // Still the same press.
            hold(&mut matcher, &[Key::M]);
            matcher.key_up(Key::M);
            assert_eq!(matcher.key_down(Key::M), Some(Action::MuteVoice));
            matcher.key_up(Key::M);
        }
    }

    #[test]
    fn auto_repeat_fires_once_and_each_new_tap_fires_again() {
        let mut matcher = defaults();
        hold(&mut matcher, &[Key::LEFT_CTRL, Key::LEFT_SHIFT]);
        for _ in 0..2 {
            assert_eq!(matcher.key_down(Key::M), Some(Action::MuteVoice));
            hold(&mut matcher, &[Key::M, Key::M]);
            matcher.key_up(Key::M);
        }
    }

    #[test]
    fn the_longest_chord_of_several_keys_wins_and_rearms_on_release() {
        let mut matcher = bound(
            Chord::from_keys(&[Key::K, Key::M], Mods::CONTROL),
            Chord::from_keys(&[Key::K, Key::L, Key::M], Mods::CONTROL),
        );
        hold(&mut matcher, &[Key::LEFT_CTRL, Key::K, Key::L]);
        for _ in 0..2 {
            assert_eq!(matcher.key_down(Key::M), Some(Action::DeafenVoice));
            hold(&mut matcher, &[Key::M]);
            matcher.key_up(Key::M);
        }
        matcher.key_up(Key::L);
        assert_eq!(matcher.key_down(Key::M), Some(Action::MuteVoice));
    }

    #[test]
    fn control_with_the_number_pad_stands_for_plus_and_minus() {
        let mut matcher = bound(
            Chord::new(Key::OEM_PLUS, Mods::CONTROL),
            Chord::new(Key::OEM_MINUS, Mods::CONTROL),
        );
        hold(&mut matcher, &[Key::LEFT_CTRL]);
        assert_eq!(matcher.key_down(Key::ADD), Some(Action::MuteVoice));
        assert_eq!(matcher.key_down(Key::SUBTRACT), Some(Action::DeafenVoice));
        matcher.key_up(Key::ADD);
        matcher.key_up(Key::SUBTRACT);
        hold(&mut matcher, &[Key::LEFT_SHIFT, Key::ADD, Key::SUBTRACT]);
    }

    #[test]
    fn new_bindings_forget_what_fired() {
        let two = Chord::from_keys(&[Key::K, Key::L], Mods::CONTROL);
        let mut matcher = bound(two.clone(), Chord::default());
        hold(&mut matcher, &[Key::LEFT_CTRL, Key::K]);
        assert_eq!(matcher.key_down(Key::L), Some(Action::MuteVoice));
        matcher.set_bindings(VoiceBindings {
            mute: two,
            deafen: Chord::default(),
        });
        hold(&mut matcher, &[Key::D]);
        matcher.set_bindings(VoiceBindings {
            mute: Chord::new(Key::F9, Mods::CONTROL),
            deafen: Chord::default(),
        });
        assert_eq!(matcher.key_down(Key::F9), Some(Action::MuteVoice));
    }

    #[test]
    fn reading_the_keyboard_drops_stuck_keys_and_finds_held_modifiers() {
        let mut matcher = defaults();
        hold(&mut matcher, &[WIN[0], Key::M]);
        matcher.sync_held(|_| false);
        hold(&mut matcher, &[Key::LEFT_CTRL, Key::LEFT_SHIFT]);
        assert_eq!(matcher.key_down(Key::M), Some(Action::MuteVoice));

        let mut matcher = defaults();
        matcher.sync_held(|key| key == Key::LEFT_CTRL || key == Key::RIGHT_SHIFT);
        assert_eq!(matcher.key_down(Key::M), Some(Action::MuteVoice));
    }

    #[test]
    fn unassigned_chords_never_fire() {
        let mut matcher = bound(Chord::default(), Chord::default());
        hold(
            &mut matcher,
            &[Key::M, Key::D, Key::LEFT_CTRL, Key::LEFT_SHIFT, Key::F9],
        );
    }

    #[test]
    fn raw_input_keeps_modifier_sides_and_the_number_pad() {
        const BREAK: u16 = 1;
        const E0: u16 = 2;
        const E1: u16 = 4;
        let raw = |vkey, make, flags| {
            normalize_raw_keyboard(
                vkey,
                make,
                flags,
                |code| {
                    if code == 0x36 { 0xA1 } else { 0xA0 }
                },
            )
        };
        assert_eq!(raw(0x4D, 0x32, 0), Some((Key::M, true)));
        assert_eq!(raw(0x4D, 0x32, BREAK), Some((Key::M, false)));
        assert_eq!(raw(0xFF, 0x2A, E0), None);
        assert_eq!(raw(0x10, 0x2A, 0), Some((Key::LEFT_SHIFT, true)));
        assert_eq!(raw(0x10, 0x36, BREAK), Some((Key::RIGHT_SHIFT, false)));
        assert_eq!(raw(0x11, 0x1D, 0), Some((Key::LEFT_CTRL, true)));
        assert_eq!(raw(0x11, 0x1D, E0), Some((Key::RIGHT_CTRL, true)));
        assert_eq!(raw(0x12, 0x38, 0), Some((Key::LEFT_ALT, true)));
        assert_eq!(raw(0x12, 0x38, E0 | BREAK), Some((Key::RIGHT_ALT, false)));
        assert_eq!(raw(0x11, 0x1D, E1), None);
        for (navigation, pad) in [
            (0x2D, 0x60),
            (0x23, 0x61),
            (0x28, 0x62),
            (0x22, 0x63),
            (0x25, 0x64),
            (0x0C, 0x65),
            (0x27, 0x66),
            (0x24, 0x67),
            (0x26, 0x68),
            (0x21, 0x69),
            (0x2E, 0x6E),
        ] {
            let key = |vk| Key::from_virtual_key(vk).map(|key| (key, true));
            assert_eq!(raw(navigation, 0, 0), key(pad), "{navigation:#x}");
            assert_eq!(raw(navigation, 0, E0), key(navigation), "{navigation:#x}");
        }
    }

    #[derive(Default)]
    struct Log {
        made: Vec<VoiceBindings>,
        set: Vec<VoiceBindings>,
        dropped: usize,
    }

    struct Fake(Rc<RefCell<Log>>);

    impl HotkeyBackend for Fake {
        fn set_bindings(&mut self, bindings: VoiceBindings) {
            self.0.borrow_mut().set.push(bindings);
        }
    }

    impl Drop for Fake {
        fn drop(&mut self) {
            self.0.borrow_mut().dropped += 1;
        }
    }

    fn configure(controller: &mut HotkeyController, settings: &Settings, log: &Rc<RefCell<Log>>) {
        controller.configure(settings, |bindings| {
            log.borrow_mut().made.push(bindings);
            Some(Box::new(Fake(log.clone())))
        });
    }

    #[test]
    fn a_shell_that_is_not_interactive_never_listens() {
        HotkeyController::new(false).configure(&Settings::default(), |_| {
            panic!("no keyboard outside an interactive shell")
        });
    }

    #[test]
    fn the_listener_is_made_once_and_told_only_of_new_bindings() {
        let log = Rc::new(RefCell::new(Log::default()));
        let mut controller = HotkeyController::new(true);
        let mut settings = Settings::default();
        configure(&mut controller, &settings, &log);
        configure(&mut controller, &settings, &log);
        settings.join_muted = !settings.join_muted;
        configure(&mut controller, &settings, &log);
        assert_eq!(log.borrow().made.len(), 1);
        assert!(log.borrow().set.is_empty());

        let chord = Chord::new(Key::F9, Mods::NONE);
        settings
            .shortcuts
            .insert(Action::MuteVoice.id().into(), chord.clone());
        configure(&mut controller, &settings, &log);
        assert_eq!(log.borrow().made.len(), 1);
        assert_eq!(log.borrow().set.len(), 1);
        assert_eq!(log.borrow().set[0].mute, chord);
    }

    #[test]
    fn nothing_listens_again_once_released() {
        let log = Rc::new(RefCell::new(Log::default()));
        let mut controller = HotkeyController::new(true);
        let mut settings = Settings::default();
        configure(&mut controller, &settings, &log);
        controller.release();
        assert!(!controller.is_active());
        assert_eq!(log.borrow().dropped, 1);

        // Neither the same bindings nor new ones bring a listener back.
        configure(&mut controller, &settings, &log);
        settings.shortcuts.insert(
            Action::MuteVoice.id().into(),
            Chord::new(Key::F9, Mods::NONE),
        );
        configure(&mut controller, &settings, &log);
        assert_eq!(log.borrow().made.len(), 1);
        assert!(log.borrow().set.is_empty());
    }

    #[test]
    fn a_listener_that_could_not_start_is_tried_again_on_a_new_binding() {
        let mut controller = HotkeyController::new(true);
        let mut settings = Settings::default();
        controller.configure(&settings, |_| None);
        settings.shortcuts.insert(
            Action::MuteVoice.id().into(),
            Chord::new(Key::F9, Mods::NONE),
        );
        let log = Rc::new(RefCell::new(Log::default()));
        configure(&mut controller, &settings, &log);
        assert_eq!(log.borrow().made.len(), 1);
    }

    #[test]
    fn focused_voice_shortcuts_dispatch_unless_a_text_box_needs_them() {
        use HotkeySource::{Intercepted, Passive};
        for action in [Action::MuteVoice, Action::DeafenVoice] {
            for (source, focused, capturing, typing, wanted) in [
                (Passive, true, false, false, true),
                (Passive, true, false, true, false),
                (Passive, false, false, true, true),
                (Passive, true, true, false, false),
                (Intercepted, true, false, false, true),
                (Intercepted, true, false, true, false),
                (Intercepted, false, false, true, true),
                (Intercepted, false, true, false, false),
                (Intercepted, true, true, false, false),
            ] {
                let event = HotkeyEvent { action, source };
                assert_eq!(
                    HotkeyController::should_dispatch_for(event, focused, capturing, typing),
                    wanted,
                    "{event:?} {focused} {capturing} {typing}"
                );
            }
        }
        let other = HotkeyEvent {
            action: Action::ShareScreen,
            source: Passive,
        };
        assert!(!HotkeyController::should_dispatch_for(
            other, false, false, false
        ));
    }

    #[test]
    fn the_controller_reports_whether_it_has_a_backend() {
        let log = Rc::new(RefCell::new(Log::default()));
        let mut controller = HotkeyController::new(true);
        assert!(!controller.has_backend());
        configure(&mut controller, &Settings::default(), &log);
        assert!(controller.has_backend());
        controller.release();
        assert!(!controller.has_backend());
    }
}
