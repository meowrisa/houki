//! The Voice & video Preferences page (and the voice sounds of the
//! Notifications page). Content only: the Preferences window supplies the page list and
//! the OK, Cancel and Apply buttons.
//!
//! Changes go to a draft. [`VoicePreferences::apply`] copies this page's settings to the
//! store and hands the engine the new options; [`VoicePreferences::reset`] drops them.

use super::{
    CallCenter, CallCenterEvent, lease, model,
    talk_key::{self, Captured, KeyProbe},
    widgets::{self, probe},
};
use crate::{
    icons::glyph,
    store::Store,
    theme::theme,
    ui::{
        Button, Checkbox, Dropdown, DropdownEvent, Slider,
        form::{self, COLUMN_LABEL, LABEL, TEXT, field},
    },
};
use aaacord_session::calls::contract::CallCmd;
use aaacord_state::{
    Settings,
    settings::{MicMode, VoiceOptions},
    shortcuts::{self, Action, Chord, Key, Mods},
};
use aaacord_types::MAX_VOLUME;
use gpui::{
    App, AppContext as _, Context, ElementId, Entity, FocusHandle, InteractiveElement as _,
    IntoElement, KeyDownEvent, Modifiers, ModifiersChangedEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Task, Window, canvas,
    div, prelude::FluentBuilder as _, px,
};
use std::{rc::Rc, time::Duration};

/// A microphone test stops by itself.
pub const TEST_LIMIT: Duration = Duration::from_secs(60);

const SYSTEM_DEFAULT: &str = "System default";
const UNAVAILABLE: &str = "Saved device unavailable";
const TEST_IDLE: &str = "Use headphones for this local test. Nothing is sent.";
const TEST_RUNNING: &str = "Testing locally · stops after one minute";
const TEST_STOPPED: &str = "Microphone test stopped.";
const TEST_FAILED: &str = "Test failed. Check your devices and mic permissions.";
const REFUSED: &str =
    "Use F2–F24, Ctrl, Shift, Right Alt, Caps Lock, Pause, Scroll Lock, Insert, Num 0, * or /.";

/// Multi-key capture window (180 ms).
pub(crate) const MULTI_KEY_WINDOW: Duration = Duration::from_millis(180);

/// Keybinds shown on the Voice & video page instead of the Shortcuts page.
pub(crate) const VOICE_KEYBINDS: [Action; 2] = [Action::MuteVoice, Action::DeafenVoice];

/// Converts a GPUI key name into the stored [`Key`] code.
pub(crate) fn key_from_gpui(name: &str) -> Option<Key> {
    match name {
        "+" => Some(Key::OEM_PLUS),
        name => Key::from_token(name),
    }
}

/// Converts GPUI modifiers into stored [`Mods`].
pub(crate) fn mods_from_gpui(m: Modifiers) -> Mods {
    Mods::new(m.control, m.shift, m.alt)
}

fn is_modifier_key_name(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "control"
            | "ctrl"
            | "lctrl"
            | "rctrl"
            | "shift"
            | "lshift"
            | "rshift"
            | "alt"
            | "lalt"
            | "ralt"
            | "platform"
            | "super"
            | "meta"
            | "win"
            | "lwin"
            | "rwin"
            | "fn"
    )
}

/// Applies a shortcut binding to `draft`, rolling back on conflict.
/// Removes the override when it matches `action`'s default chord.
pub(crate) fn apply_shortcut(
    draft: &mut Settings,
    action: Action,
    chord: Chord,
) -> Result<(), String> {
    let old = draft.shortcuts.get(action.id()).cloned();
    draft.shortcuts.insert(action.id().into(), chord);
    if let Some(error) = shortcuts::conflict(draft) {
        match old {
            Some(prev) => {
                draft.shortcuts.insert(action.id().into(), prev);
            }
            None => {
                draft.shortcuts.shift_remove(action.id());
            }
        }
        return Err(error);
    }
    if action.chord(draft) == action.default_chord() {
        draft.shortcuts.shift_remove(action.id());
    }
    Ok(())
}

/// What a single key press during shortcut capture produces.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum CaptureStep {
    /// Ignored (for example, a modifier press or unrecognized key).
    Continue,
    /// Capture cancelled without changing the binding.
    Cancel,
    /// Immediately commit the chord (Backspace clears to unassigned).
    Commit(Action, Chord),
    /// Candidate keys updated; schedule a commit after [`MULTI_KEY_WINDOW`].
    Wait(u64),
}

/// Interactive chord recorder shared by Voice keybinds and the Shortcuts page.
#[derive(Default)]
pub(crate) struct ChordCapture {
    action: Option<Action>,
    keys: Vec<Key>,
    mods: Mods,
    generation: u64,
    timer: Option<Task<()>>,
}

impl ChordCapture {
    pub(crate) fn active_action(&self) -> Option<Action> {
        self.action
    }

    pub(crate) fn is_active(&self) -> bool {
        self.action.is_some()
    }

    pub(crate) fn start(&mut self, action: Action) {
        self.action = Some(action);
        self.keys.clear();
        self.mods = Mods::NONE;
        self.generation = self.generation.wrapping_add(1);
        self.timer = None;
    }

    pub(crate) fn cancel(&mut self) {
        self.action = None;
        self.keys.clear();
        self.mods = Mods::NONE;
        self.generation = self.generation.wrapping_add(1);
        self.timer = None;
    }

    pub(crate) fn set_timer(&mut self, task: Task<()>) {
        self.timer = Some(task);
    }

    pub(crate) fn press(&mut self, key_name: &str, mods: Modifiers) -> CaptureStep {
        let Some(action) = self.action else {
            return CaptureStep::Continue;
        };
        if is_modifier_key_name(key_name) {
            self.mods = mods_from_gpui(mods);
            return CaptureStep::Continue;
        }
        let lower = key_name.to_ascii_lowercase();
        if lower == "escape" {
            self.cancel();
            return CaptureStep::Cancel;
        }
        if lower == "backspace" {
            self.cancel();
            return CaptureStep::Commit(action, Chord::default());
        }
        let Some(key) = key_from_gpui(key_name) else {
            return CaptureStep::Continue;
        };
        if key.is_modifier() {
            self.mods = mods_from_gpui(mods);
            return CaptureStep::Continue;
        }
        self.mods = mods_from_gpui(mods);
        if !self.keys.contains(&key) {
            self.keys.push(key);
        }
        self.generation = self.generation.wrapping_add(1);
        CaptureStep::Wait(self.generation)
    }

    pub(crate) fn commit(&mut self, generation: u64) -> Option<(Action, Result<Chord, String>)> {
        if self.generation != generation {
            return None;
        }
        let action = self.action.take()?;
        let keys: Vec<Key> = self.keys.drain(..).filter(|k| !k.is_modifier()).collect();
        let mods = std::mem::take(&mut self.mods);
        self.timer = None;
        if keys.is_empty() {
            return None;
        }
        if keys.len() > 4 {
            return Some((action, Err("Use up to 4 keys per shortcut.".into())));
        }
        Some((action, Ok(Chord::from_keys(&keys, mods))))
    }
}

/// Copies the two voice-page keybinds (`MuteVoice`, `DeafenVoice`).
pub(crate) fn copy_voice_keybinds(from: &Settings, to: &mut Settings) {
    for action in VOICE_KEYBINDS {
        match from.shortcuts.get(action.id()) {
            Some(chord) => {
                to.shortcuts.insert(action.id().into(), chord.clone());
            }
            None => {
                to.shortcuts.shift_remove(action.id());
            }
        }
    }
}

/// Copies exactly the settings this page owns.
pub fn copy_voice_settings(from: &Settings, to: &mut Settings) {
    to.audio = from.audio.clone();
    to.join_muted = from.join_muted;
    to.join_deafened = from.join_deafened;
    to.voice_tiles = from.voice_tiles;
    to.voice_names = from.voice_names;
    to.open_mixer = from.open_mixer;
    to.mixer_on_top = from.mixer_on_top;
}

type ShortcutSink = Rc<dyn Fn(Action, Option<Chord>, &mut App)>;

struct Lists {
    input: Entity<Dropdown>,
    output: Entity<Dropdown>,
    mode: Entity<Dropdown>,
    key: Entity<Dropdown>,
}

pub struct VoicePreferences {
    store: Entity<Store>,
    center: Entity<CallCenter>,
    draft: Settings,
    lists: Lists,
    listed: bool,
    feedback: SharedString,
    testing: bool,
    /// The engine has confirmed the test in a snapshot.
    heard: bool,
    test_status: SharedString,
    limit: Option<Task<()>>,
    capturing: bool,
    capture: FocusHandle,
    shortcut_capture: ChordCapture,
    shortcut_focus: FocusHandle,
    shortcut_sink: Option<ShortcutSink>,
    probe: KeyProbe,
    metering: bool,
    width: Option<f32>,
    /// Redraws for the desktop's answers, ended with the page.
    #[cfg(target_os = "linux")]
    _desktop: Vec<Task<()>>,
    _events: Vec<Subscription>,
    _choices: Vec<Subscription>,
}

/// Lives while the page is drawn.
struct Shown;

/// Redraws when the desktop answers about the background shortcuts.
#[cfg(target_os = "linux")]
fn watch_background_shortcuts(cx: &mut Context<VoicePreferences>) -> Vec<Task<()>> {
    use aaacord_session::calls::keyboard;
    if !keyboard::is_wayland() {
        return Vec::new();
    }
    keyboard::probe_background();
    vec![
        redraw_on_change(keyboard::background(), cx),
        redraw_on_change(keyboard::voice_background(), cx),
    ]
}

#[cfg(target_os = "linux")]
fn redraw_on_change<T: Send + Sync + 'static>(
    mut state: tokio::sync::watch::Receiver<T>,
    cx: &mut Context<VoicePreferences>,
) -> Task<()> {
    cx.spawn(async move |page, cx| {
        while state.changed().await.is_ok() {
            if page.update(cx, |_, cx| cx.notify()).is_err() {
                break;
            }
        }
    })
}

impl VoicePreferences {
    /// Builds the page from the current settings and asks the engine for its devices.
    pub fn new(store: Entity<Store>, center: Entity<CallCenter>, cx: &mut Context<Self>) -> Self {
        let draft = store.read(cx).settings().clone();
        let events = vec![cx.subscribe(&center, |this, _, event, cx| this.hear(event, cx))];
        cx.on_release(|page, cx| {
            if page.testing {
                let applied = page.store.read(cx).settings().audio.clone();
                page.center.update(cx, |c, _| {
                    c.send(CallCmd::TestMicrophone(false));
                    c.send(CallCmd::Options(applied));
                });
            }
        })
        .detach();
        let capture = cx.focus_handle();
        let shortcut_focus = cx.focus_handle();
        let listed = {
            let devices = center.read(cx).devices();
            !devices.inputs.is_empty() || !devices.outputs.is_empty()
        };
        let empty = |cx: &mut Context<Self>| {
            cx.new(|cx| Dropdown::new("", Vec::<SharedString>::new(), 0, cx))
        };
        let lists = Lists {
            input: empty(cx),
            output: empty(cx),
            mode: empty(cx),
            key: empty(cx),
        };
        let mut this = Self {
            store,
            center,
            draft,
            lists,
            listed,
            feedback: SharedString::default(),
            testing: false,
            heard: false,
            test_status: TEST_IDLE.into(),
            limit: None,
            capturing: false,
            capture,
            shortcut_capture: ChordCapture::default(),
            shortcut_focus,
            shortcut_sink: None,
            probe: talk_key::physical(),
            metering: false,
            width: None,
            #[cfg(target_os = "linux")]
            _desktop: Vec::new(),
            _events: events,
            _choices: Vec::new(),
        };
        this.build(cx);
        this.center.update(cx, |c, _| c.send(CallCmd::ListDevices));
        #[cfg(target_os = "linux")]
        {
            this._desktop = watch_background_shortcuts(cx);
        }
        this
    }

    pub fn draft(&self) -> &Settings {
        &self.draft
    }

    /// The line for the window's footer: why Apply was refused, or what happened.
    pub fn feedback(&self) -> &SharedString {
        &self.feedback
    }

    pub fn testing(&self) -> bool {
        self.testing
    }

    pub fn capturing(&self) -> bool {
        self.capturing || self.shortcut_capture.is_active()
    }

    /// Registers a callback invoked whenever `MuteVoice` or `DeafenVoice` changes here.
    pub(crate) fn set_shortcut_sink(
        &mut self,
        sink: impl Fn(Action, Option<Chord>, &mut App) + 'static,
    ) {
        self.shortcut_sink = Some(Rc::new(sink));
    }

    /// Keeps shortcut conflict context in sync with the host Preferences draft.
    pub(crate) fn sync_shortcuts(&mut self, source: &Settings, cx: &mut Context<Self>) {
        self.draft.shortcuts = source.shortcuts.clone();
        cx.notify();
    }

    pub fn begin_shortcut_capture(
        &mut self,
        action: Action,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !VOICE_KEYBINDS.contains(&action) {
            return;
        }
        self.capturing = false;
        self.shortcut_capture.start(action);
        self.feedback = "Press a shortcut. Backspace clears it. Esc cancels.".into();
        window.focus(&self.shortcut_focus, cx);
        cx.notify();
    }

    pub fn set_keybind(&mut self, action: Action, chord: Chord, cx: &mut Context<Self>) -> bool {
        if !VOICE_KEYBINDS.contains(&action) {
            return false;
        }
        match apply_shortcut(&mut self.draft, action, chord) {
            Ok(()) => {
                let stored = self.draft.shortcuts.get(action.id()).cloned();
                if let Some(sink) = self.shortcut_sink.clone() {
                    cx.defer(move |cx| sink(action, stored, cx));
                }
                self.feedback = "Apply to save".into();
                cx.notify();
                true
            }
            Err(error) => {
                self.feedback = error.into();
                cx.notify();
                false
            }
        }
    }

    pub fn reset_keybind(&mut self, action: Action, cx: &mut Context<Self>) {
        self.shortcut_capture.cancel();
        self.set_keybind(action, action.default_chord(), cx);
    }

    pub fn test_status(&self) -> &SharedString {
        &self.test_status
    }

    /// Replaces how physical keys are read. For tests.
    pub fn set_key_probe(&mut self, probe: KeyProbe) {
        self.probe = probe;
    }

    /// Changes the draft, as the controls do.
    pub fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        change(&mut self.draft);
        self.draft.audio.normalize();
        self.feedback = SharedString::default();
        cx.notify();
    }

    pub fn dirty(&self, cx: &gpui::App) -> bool {
        let live = self.store.read(cx).settings();
        let mut next = live.clone();
        copy_voice_settings(&self.draft, &mut next);
        copy_voice_keybinds(&self.draft, &mut next);
        &next != live
    }

    /// `base` with what this page owns over it.
    fn over(&self, base: &Settings) -> Settings {
        let mut next = base.clone();
        copy_voice_settings(&self.draft, &mut next);
        copy_voice_keybinds(&self.draft, &mut next);
        next
    }

    /// Why this page cannot be applied over `base`, if it cannot. Saves nothing.
    pub(crate) fn problem(
        &mut self,
        base: &Settings,
        cx: &mut Context<Self>,
    ) -> Option<SharedString> {
        let conflict = shortcuts::conflict(&self.over(base))?;
        self.feedback = conflict.into();
        cx.notify();
        Some(self.feedback.clone())
    }

    /// Writes this page's settings. `false`, with [`Self::feedback`] set, when the talk key
    /// clashes with a shortcut.
    pub fn apply(&mut self, cx: &mut Context<Self>) -> bool {
        self.shortcut_capture.cancel();
        let live = self.store.read(cx).settings().clone();
        if self.problem(&live, cx).is_some() {
            return false;
        }
        let next = self.over(&live);
        let changed = next.audio != live.audio;
        let draft = self.draft.clone();
        self.store.update(cx, |store, cx| {
            store.configure(cx, |live| {
                copy_voice_settings(&draft, live);
                copy_voice_keybinds(&draft, live);
            });
        });
        self.draft = self.store.read(cx).settings().clone();
        if changed {
            let audio = self.draft.audio.clone();
            self.center
                .update(cx, |c, _| c.send(CallCmd::Options(audio)));
        }
        self.build(cx);
        self.feedback = "Preferences applied".into();
        cx.notify();
        true
    }

    /// Cancel: forget the draft and stop anything the page started.
    pub fn reset(&mut self, cx: &mut Context<Self>) {
        self.stop_test(cx);
        self.capturing = false;
        self.shortcut_capture.cancel();
        self.draft = self.store.read(cx).settings().clone();
        self.feedback = SharedString::default();
        self.build(cx);
    }

    pub fn restore_defaults(&mut self, cx: &mut Context<Self>) {
        self.shortcut_capture.cancel();
        let defaults = Settings::default();
        copy_voice_settings(&defaults, &mut self.draft);
        copy_voice_keybinds(&defaults, &mut self.draft);
        self.build(cx);
        self.feedback = "Defaults ready. Apply to confirm.".into();
    }

    fn hear(&mut self, event: &CallCenterEvent, cx: &mut Context<Self>) {
        match event {
            CallCenterEvent::Devices => {
                self.listed = true;
                self.build(cx);
            }
            CallCenterEvent::Changed => {
                let running = self.center.read(cx).snapshot().testing_microphone;
                if self.testing && running {
                    self.heard = true;
                } else if self.testing && self.heard {
                    self.stop_test(cx);
                }
                cx.notify();
            }
            CallCenterEvent::Levels if self.metering => cx.notify(),
            CallCenterEvent::Failed(_) if self.testing => {
                self.stop_test(cx);
                self.test_status = TEST_FAILED.into();
                cx.notify();
            }
            _ => {}
        }
    }

    pub fn toggle_test(&mut self, cx: &mut Context<Self>) {
        if self.testing {
            self.stop_test(cx);
        } else {
            self.start_test(cx);
        }
    }

    fn start_test(&mut self, cx: &mut Context<Self>) {
        let center = self.center.read(cx);
        if !center.available() || center.snapshot().call.is_some() {
            return;
        }
        // The engine tests its current options: hand it the drafted devices and levels,
        // always open, and give the applied ones back when the test ends.
        let options = VoiceOptions {
            mode: MicMode::Open,
            ..self.draft.audio.clone()
        };
        let sent = self.center.update(cx, |c, _| {
            c.send(CallCmd::Options(options)) && c.send(CallCmd::TestMicrophone(true))
        });
        if !sent {
            return;
        }
        self.testing = true;
        self.heard = false;
        self.test_status = TEST_RUNNING.into();
        self.limit = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TEST_LIMIT).await;
            let _ = this.update(cx, |this, cx| this.stop_test(cx));
        }));
        cx.notify();
    }

    pub fn stop_test(&mut self, cx: &mut Context<Self>) {
        if !self.testing {
            return;
        }
        self.testing = false;
        self.limit = None;
        self.test_status = TEST_STOPPED.into();
        let applied = self.store.read(cx).settings().audio.clone();
        self.center.update(cx, |c, _| {
            c.send(CallCmd::TestMicrophone(false));
            c.send(CallCmd::Options(applied));
        });
        cx.notify();
    }

    pub fn begin_capture(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.shortcut_capture.cancel();
        self.capturing = true;
        self.feedback = SharedString::default();
        window.focus(&self.capture, cx);
        cx.notify();
    }

    fn take(&mut self, captured: Captured, cx: &mut Context<Self>) {
        match captured {
            Captured::Ignore => return,
            Captured::Cancel => self.capturing = false,
            Captured::Refused => self.feedback = REFUSED.into(),
            Captured::Key(key) => {
                self.capturing = false;
                self.set_talk_key(key, cx);
            }
        }
        cx.notify();
    }

    pub fn set_talk_key(&mut self, key: Key, cx: &mut Context<Self>) {
        if !VoiceOptions::allowed_key(key) {
            self.feedback = REFUSED.into();
            cx.notify();
            return;
        }
        self.edit(cx, |d| d.audio.talk_key = key);
        self.build(cx);
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.shortcut_capture.is_active() {
            cx.stop_propagation();
            window.prevent_default();
            if event.is_held {
                return;
            }
            match self
                .shortcut_capture
                .press(&event.keystroke.key, event.keystroke.modifiers)
            {
                CaptureStep::Continue => {}
                CaptureStep::Cancel => {
                    self.feedback = SharedString::default();
                    cx.notify();
                }
                CaptureStep::Commit(action, chord) => {
                    self.set_keybind(action, chord, cx);
                }
                CaptureStep::Wait(generation) => {
                    let task = cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(MULTI_KEY_WINDOW).await;
                        let _ = this.update(cx, |this, cx| {
                            if let Some((action, result)) = this.shortcut_capture.commit(generation)
                            {
                                match result {
                                    Ok(chord) => {
                                        this.set_keybind(action, chord, cx);
                                    }
                                    Err(err) => {
                                        this.feedback = err.into();
                                        cx.notify();
                                    }
                                }
                            }
                        });
                    });
                    self.shortcut_capture.set_timer(task);
                }
            }
            return;
        }
        if !self.capturing {
            return;
        }
        cx.stop_propagation();
        if !event.is_held {
            let held = (self.probe)();
            self.take(talk_key::judge(Some(&event.keystroke.key), &held), cx);
        }
    }

    fn modifiers(&mut self, _: &ModifiersChangedEvent, _: &mut Window, cx: &mut Context<Self>) {
        if self.capturing {
            let held = (self.probe)();
            self.take(talk_key::judge(None, &held), cx);
        }
    }

    /// Makes the lists show the draft and the known devices.
    fn build(&mut self, cx: &mut Context<Self>) {
        let devices = self.center.read(cx).devices().clone();
        let available = self.center.read(cx).available();
        let listed = self.listed;
        let endpoint = |name: &'static str,
                        known: &[(String, String)],
                        chosen: &str,
                        cx: &mut Context<Self>| {
            let mut ids = vec![String::new()];
            let mut labels = vec![SYSTEM_DEFAULT.to_string()];
            for (id, label) in known {
                ids.push(id.clone());
                labels.push(label.clone());
            }
            let at = ids.iter().position(|id| id == chosen).unwrap_or_else(|| {
                ids.push(chosen.to_string());
                labels.push(if listed {
                    UNAVAILABLE.into()
                } else {
                    "Saved device".into()
                });
                ids.len() - 1
            });
            let list = cx.new(|cx| {
                Dropdown::new(name, labels, at, cx)
                    .width(px(407.))
                    .fill()
                    .compact()
                    .disabled(!available)
            });
            (list, ids)
        };
        let (input, inputs) = endpoint("Microphone", &devices.inputs, &self.draft.audio.input, cx);
        let (output, outputs) = endpoint("Output", &devices.outputs, &self.draft.audio.output, cx);
        let at = match self.draft.audio.mode {
            MicMode::PushToTalk => 0,
            MicMode::VoiceActivity => 1,
            MicMode::Open => 2,
        };
        let mode = cx.new(|cx| {
            Dropdown::new("Input mode", super::mixer::MODES, at, cx)
                .width(px(407.))
                .fill()
                .compact()
        });
        let keys = talk_key::choices();
        let at = keys
            .iter()
            .position(|&k| k == self.draft.audio.talk_key)
            .unwrap_or(0);
        let names: Vec<String> = keys.iter().map(|k| k.name().into_owned()).collect();
        let key = cx.new(|cx| {
            Dropdown::new("Talk key", names, at, cx)
                .width(px(180.))
                .fill()
                .compact()
        });
        let choices = vec![
            cx.subscribe(&input, move |this, _, event: &DropdownEvent, cx| {
                if let Some(id) = inputs.get(event.0) {
                    this.edit(cx, |d| d.audio.input = id.clone());
                }
            }),
            cx.subscribe(&output, move |this, _, event: &DropdownEvent, cx| {
                if let Some(id) = outputs.get(event.0) {
                    this.edit(cx, |d| d.audio.output = id.clone());
                }
            }),
            cx.subscribe(&mode, |this, _, event: &DropdownEvent, cx| {
                let mode = super::mixer::mode_at(event.0);
                this.capturing = false;
                this.edit(cx, |d| d.audio.mode = mode);
            }),
            cx.subscribe(&key, move |this, _, event: &DropdownEvent, cx| {
                if let Some(&key) = keys.get(event.0) {
                    this.edit(cx, |d| d.audio.talk_key = key);
                }
            }),
        ];
        self.lists = Lists {
            input,
            output,
            mode,
            key,
        };
        self._choices = choices;
        cx.notify();
    }

    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        set: impl Fn(&mut Settings, bool) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let this = cx.entity().downgrade();
        probe(
            id,
            Checkbox::new(id, label, on)
                .compact()
                .on_change(move |on, _, cx| {
                    let _ = this.update(cx, |this, cx| this.edit(cx, |draft| set(draft, on)));
                }),
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn slider(
        &self,
        id: &'static str,
        name: &'static str,
        value: i32,
        (min, max): (i32, i32),
        step: i32,
        suffix: &'static str,
        width: f32,
        disabled: bool,
        set: impl Fn(&mut Settings, i32) + 'static,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let this = cx.entity().downgrade();
        let slider = probe(
            id,
            Slider::new(id, name, value as f32, min as f32..=max as f32)
                .step(step as f32)
                .width(form::slider_width(width))
                .disabled(disabled)
                .on_change(move |value, _, cx| {
                    let _ = this.update(cx, |this, cx| {
                        this.edit(cx, |draft| set(draft, value.round() as i32));
                    });
                }),
        );
        form::slider_row(slider, format!("{value}{suffix}"))
    }
}

impl Render for VoicePreferences {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).settings_colors();
        let draft = self.draft.clone();
        let audio = draft.audio.clone();
        let store = self.store.read(cx);
        let center = self.center.read(cx);
        let reason = model::unavailable_reason(store, center);
        let available = reason.is_none();
        let in_call = center.snapshot().call.is_some();
        let level = center.levels().microphone;
        let devices = center.devices();
        let listed = self.listed;
        let missing = |chosen: &str, known: &[(String, String)]| {
            available && listed && !chosen.is_empty() && known.iter().all(|(id, _)| id != chosen)
        };
        let missing_input = missing(&audio.input, &devices.inputs);
        let missing_output = missing(&audio.output, &devices.outputs);

        let shown = cx.entity().downgrade();
        window.use_keyed_state(ElementId::Name("aaacord-voice-page".into()), cx, |_, cx| {
            cx.on_release(move |_: &mut Shown, cx| {
                let _ = shown.update(cx, |page, cx| {
                    page.stop_test(cx);
                    page.capturing = false;
                });
            })
            .detach();
            Shown
        });
        // The threshold meter is live during a test, and in a call that uses it.
        self.metering =
            available && (self.testing || in_call && audio.mode == MicMode::VoiceActivity);
        lease::hold(&self.center, self.metering, None, window, cx);
        if self.capturing && !self.capture.is_focused(window) {
            self.capturing = false;
        }

        let width = self
            .width
            .unwrap_or_else(|| f32::from(window.viewport_size().width));
        let content = width - 2. * form::PAGE_PAD;
        let wide = form::inner_width(content) - LABEL;
        let column = form::column_inner_width(content) - COLUMN_LABEL;

        let group = |title: &'static str, body: gpui::Div| form::group(title, body, &c);
        let warning = |text: &'static str| {
            div()
                .id(text)
                .role(Role::Status)
                .aria_label(text)
                .pl(px(LABEL))
                .text_size(px(12.))
                .text_color(c.danger)
                .child(text)
        };

        let devices_group = group(
            "Devices",
            div()
                .child(field("Microphone", LABEL, self.lists.input.clone()))
                .when(missing_input, |g| {
                    g.child(warning(
                        "Saved microphone unavailable. Reconnect it or choose another.",
                    ))
                })
                .child(field("Output", LABEL, self.lists.output.clone()))
                .when(missing_output, |g| {
                    g.child(warning(
                        "Saved playback device unavailable. Reconnect it or choose another.",
                    ))
                })
                .child(field(
                    "Microphone gain",
                    LABEL,
                    self.slider(
                        "voice-gain",
                        "Microphone gain",
                        audio.gain,
                        (0, 200),
                        1,
                        "%",
                        wide,
                        false,
                        |s, v| s.audio.gain = v,
                        cx,
                    ),
                ))
                .child(field(
                    "Output volume",
                    LABEL,
                    self.slider(
                        "voice-output",
                        "Output volume",
                        audio.volume,
                        (0, MAX_VOLUME),
                        1,
                        "%",
                        wide,
                        false,
                        |s, v| s.audio.volume = v,
                        cx,
                    ),
                )),
        );

        let capture_label = if self.capturing {
            "Press a key…"
        } else {
            "Change…"
        };
        let talk = div()
            .child(field(
                "Talk key",
                LABEL,
                div()
                    .flex()
                    .flex_1()
                    .items_center()
                    .gap(px(6.))
                    .child(div().flex_1().min_w_0().child(self.lists.key.clone()))
                    .child(
                        div()
                            .id("talk-capture")
                            .track_focus(&self.capture)
                            .child(probe(
                                "voice-capture",
                                Button::new("voice-capture", capture_label)
                                    .compact()
                                    .toggled(self.capturing)
                                    .tooltip("Press your talk key. Esc cancels.")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.begin_capture(window, cx)
                                    })),
                            )),
                    ),
            ))
            .child(self.check(
                "voice-background",
                "Push to talk in the background",
                audio.background_ptt,
                |s, on| s.audio.background_ptt = on,
                cx,
            ))
            .when_some(
                talk_key::background_note(audio.background_ptt),
                |g, note| g.child(div().text_color(c.faint).child(note)),
            );
        let activity = div()
            .child(field(
                "Activation threshold",
                LABEL,
                self.slider(
                    "voice-threshold",
                    "Activation threshold",
                    audio.threshold,
                    (0, 60),
                    1,
                    "%",
                    wide,
                    false,
                    |s, v| s.audio.threshold = v,
                    cx,
                ),
            ))
            .child(field(
                "Input level",
                LABEL,
                div()
                    .relative()
                    .w(form::slider_width(wide))
                    .child(widgets::meter(
                        "voice-threshold-level",
                        "Input level and activation threshold",
                        level,
                        5.,
                        if level >= audio.threshold as u32 {
                            c.good
                        } else {
                            c.faint
                        },
                        cx,
                    ))
                    .child(
                        div()
                            .absolute()
                            .top(px(-2.))
                            .left(form::slider_width(wide) * (audio.threshold as f32 / 100.))
                            .w(px(2.))
                            .h(px(9.))
                            .bg(c.ink),
                    ),
            ));
        let microphone = group(
            "Microphone",
            div()
                .child(field("Input mode", LABEL, self.lists.mode.clone()))
                .when(audio.mode == MicMode::PushToTalk, |g| g.child(talk))
                .when(audio.mode == MicMode::VoiceActivity, |g| g.child(activity)),
        );

        let noise_on = audio.noise_reduction > 0;
        let test_blocked = if in_call {
            Some("Leave voice before testing.")
        } else {
            reason
        };
        let test_label = if self.testing {
            "Stop microphone test"
        } else {
            "Test microphone"
        };
        let test_text: SharedString = match test_blocked {
            Some(text) if !self.testing => text.into(),
            _ => self.test_status.clone(),
        };
        let processing = group(
            "Voice processing",
            div()
                .child(field(
                    "Noise reduction strength",
                    COLUMN_LABEL,
                    self.slider(
                        "voice-strength",
                        "Noise reduction strength",
                        if noise_on { audio.noise_reduction } else { 100 },
                        (1, 100),
                        1,
                        "%",
                        column,
                        !noise_on,
                        |s, v| s.audio.noise_reduction = v,
                        cx,
                    ),
                ))
                .child(self.check(
                    "voice-noise",
                    "RNNoise noise reduction",
                    noise_on,
                    |s, on| s.audio.noise_reduction = if on { 100 } else { 0 },
                    cx,
                ))
                .child(field(
                    "Opus voice quality",
                    COLUMN_LABEL,
                    self.slider(
                        "voice-bitrate",
                        "Opus voice quality",
                        audio.bitrate_kbps,
                        (16, 128),
                        1,
                        " kbps",
                        column,
                        false,
                        |s, v| s.audio.bitrate_kbps = v,
                        cx,
                    ),
                ))
                .child(field(
                    "Gate release",
                    COLUMN_LABEL,
                    self.slider(
                        "voice-release",
                        "Gate release",
                        audio.release_ms,
                        (0, 1000),
                        20,
                        " ms",
                        column,
                        false,
                        |s, v| s.audio.release_ms = v,
                        cx,
                    ),
                ))
                .child(
                    div()
                        .id("voice-test-status")
                        .role(Role::Status)
                        .aria_label(test_text.clone())
                        .mt(px(4.))
                        .mb(px(2.))
                        .text_color(c.faint)
                        .child(test_text),
                )
                .child(div().mt(px(2.)).mb(px(6.)).child(widgets::meter(
                    "voice-test-level",
                    "Microphone test level",
                    if self.testing { level } else { 0 },
                    5.,
                    c.accent,
                    cx,
                )))
                .child(
                    div().flex().pl(px(6.)).child(probe(
                        "voice-test",
                        Button::new("voice-test", test_label)
                            .compact()
                            .height(px(28.))
                            .disabled(!self.testing && test_blocked.is_some())
                            .on_click(cx.listener(|this, _, _, cx| this.toggle_test(cx))),
                    )),
                ),
        );

        let channels = group(
            "Voice channels",
            div()
                .child(self.check(
                    "voice-join-muted",
                    "Join muted",
                    draft.join_muted || draft.join_deafened,
                    |s, on| {
                        s.join_muted = on;
                        if !on {
                            s.join_deafened = false;
                        }
                    },
                    cx,
                ))
                .child(self.check(
                    "voice-join-deafened",
                    "Join deafened",
                    draft.join_deafened,
                    |s, on| {
                        s.join_deafened = on;
                        s.join_muted |= on;
                    },
                    cx,
                ))
                .child(self.check(
                    "voice-tiles",
                    "Show voice tiles",
                    draft.voice_tiles,
                    |s, on| s.voice_tiles = on,
                    cx,
                ))
                .child(self.check(
                    "voice-names",
                    "Show participants in sidebar",
                    draft.voice_names,
                    |s, on| s.voice_names = on,
                    cx,
                ))
                .child(self.check(
                    "voice-open-mixer",
                    "Open mixer on join",
                    draft.open_mixer,
                    |s, on| s.open_mixer = on,
                    cx,
                ))
                .children((!crate::frame::is_wayland(cx)).then(|| {
                    self.check(
                        "voice-pin-mixer",
                        "Pin voice mixer",
                        draft.mixer_on_top,
                        |s, on| s.mixer_on_top = on,
                        cx,
                    )
                })),
        );

        let mut keybinds_body = div();
        for action in VOICE_KEYBINDS {
            let current = action.chord(&draft);
            let recording = self.shortcut_capture.active_action() == Some(action);
            let mut hint =
                SharedString::from("Click to set a shortcut. Backspace clears it. Esc cancels.");
            let label = if recording {
                SharedString::from("Press…")
            } else {
                let text = current.to_string();
                if text.is_empty() {
                    SharedString::from("Unassigned")
                } else {
                    hint = format!("{text}\n{hint}").into();
                    SharedString::from(text)
                }
            };
            let is_default = current == action.default_chord();
            let id_key: &'static str = match action {
                Action::MuteVoice => "voice-keybind-mute",
                _ => "voice-keybind-deafen",
            };
            let id_reset: &'static str = match action {
                Action::MuteVoice => "voice-keybind-mute-reset",
                _ => "voice-keybind-deafen-reset",
            };
            keybinds_body = keybinds_body.child(
                div()
                    .flex()
                    .items_center()
                    .py(px(1.))
                    .gap(px(6.))
                    // In a narrow column the label gives way first, down to its longest
                    // word, and only then the button.
                    .child(
                        div()
                            .w(px(105.))
                            .min_w(px(68.))
                            .flex_shrink(1000.)
                            .child(action.label()),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_grow(1.)
                            .flex_shrink(1.)
                            .min_w_0()
                            .track_focus(&self.shortcut_focus)
                            .child(
                                probe(
                                    id_key,
                                    Button::new(id_key, label)
                                        .compact()
                                        .shrinks()
                                        .min_width(px(80.))
                                        .toggled(recording)
                                        .tooltip(hint)
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.begin_shortcut_capture(action, window, cx);
                                        })),
                                )
                                .flex_shrink(1.)
                                .min_w_0(),
                            ),
                    )
                    .child(probe(
                        id_reset,
                        Button::glyph(id_reset, glyph::UNDO, "Reset to default")
                            .compact()
                            .width(px(24.))
                            .height(px(24.))
                            .glyph_size(px(12.))
                            .disabled(is_default)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.reset_keybind(action, cx);
                            })),
                    )),
            );
        }
        let note = talk_key::keybinds_note(
            &Action::MuteVoice.chord(&draft),
            &Action::DeafenVoice.chord(&draft),
        );
        keybinds_body = keybinds_body.when_some(note, |body, note| {
            body.child(div().text_color(c.faint).child(note))
        });
        let keybinds = group("Keybinds", keybinds_body).debug_selector(|| "voice-keybinds".into());

        let entity = cx.entity();
        let known = self.width;
        let measure = canvas(
            move |bounds, _, cx| {
                let width = f32::from(bounds.size.width);
                if known.is_none_or(|k| (k - width).abs() > 0.5) {
                    cx.defer(move |cx| {
                        entity.update(cx, |this, cx| {
                            this.width = Some(width);
                            cx.notify();
                        });
                    });
                }
            },
            |_, _, _, _| {},
        )
        .h_0()
        .w_full();

        div()
            .id("voice-preferences")
            .role(Role::Group)
            .aria_label("Voice and video preferences")
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .overflow_y_scroll()
            .text_color(c.ink)
            .text_size(TEXT)
            .line_height(form::LINE)
            .capture_key_down(cx.listener(Self::key_down))
            .on_modifiers_changed(cx.listener(Self::modifiers))
            .child(measure)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .px(px(form::PAGE_PAD))
                    .pt(px(6.))
                    .pb(px(12.))
                    .gap(px(6.))
                    .children(reason.map(|text| widgets::reason(text, cx)))
                    .child(devices_group)
                    .child(microphone)
                    .child(form::columns(
                        processing,
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(6.))
                            .child(channels)
                            .child(keybinds),
                    )),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_voice_settings_does_not_overwrite_notification_sounds() {
        let from = Settings {
            join_muted: true,
            voice_tiles: false,
            sound_volume: 12,
            join_sound: "cue:Ping".into(),
            leave_sound: "cue:Leave".into(),
            disconnect_sound: "cue:Disconnect".into(),
            call_sound: "cue:Outgoing".into(),
            voice_sounds: false,
            ring_sounds: false,
            join_sound_enabled: false,
            leave_sound_enabled: false,
            disconnect_sounds: false,
            call_sound_enabled: false,
            ..Default::default()
        };
        let mut to = Settings {
            sound_volume: 88,
            sound_pack: aaacord_state::settings::SoundPack::Wood,
            join_sound: "cue:Mention".into(),
            voice_sounds: true,
            ring_sounds: true,
            join_sound_enabled: true,
            ..Default::default()
        };
        copy_voice_settings(&from, &mut to);
        assert!(to.join_muted);
        assert!(!to.voice_tiles);
        assert_eq!(to.sound_volume, 88);
        assert_eq!(to.sound_pack, aaacord_state::settings::SoundPack::Wood);
        assert_eq!(to.join_sound, "cue:Mention");
        assert!(to.voice_sounds);
        assert!(to.ring_sounds);
        assert!(to.join_sound_enabled);
    }

    #[test]
    fn chord_capture_rejects_more_than_four_keys() {
        let mut capture = ChordCapture::default();
        capture.start(Action::Star);
        let mut generation = 0;
        for name in ["a", "b", "c", "d", "e"] {
            if let CaptureStep::Wait(g) = capture.press(name, Modifiers::control()) {
                generation = g;
            }
        }
        let (_, result) = capture.commit(generation).expect("commit result");
        assert!(result.is_err());
    }
}
