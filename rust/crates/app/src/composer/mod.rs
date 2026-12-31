//! The message box of one room.
//!
//! The draft, reply, edit, uploads and silent flag live in [`Room`]; this view
//! only edits them through the [`Store`] and redraws for events about its room.

mod commands;
mod complete;
pub mod logic;
mod picker;
mod send;
mod uploads;

#[cfg(test)]
mod tests;

pub use picker::{Category, EmojiPicker, PickerEvent, Step, emoji_art, record_usage};
pub use send::{DemoSink, SendRequest, SendSink};

use crate::{
    calls::{CallCenter, CallCenterEvent, MemoEvent, MemoPanel, model as call_model},
    icons::glyph,
    live::models as live_models,
    store::{MessageChange, Store, StoreEvent},
    theme::theme,
    tools::{
        GifPicker, GifPickerEvent, GifPickerModel, PickerTab, StickerPicker, StickerPickerEvent,
        StickerPickerModel,
    },
    ui::{
        Button, Checkbox, MenuEntry, MenuEvent, MenuItem, MenuView, context_menu_layer,
        open_context_menu,
    },
};
use aaacord_state::{Room, workspace::Upload};
use aaacord_types::Id;
use gpui::{
    Anchor, AnyElement, App, AppContext as _, Bounds, ClipboardEntry, ClipboardItem, Context,
    Entity, EventEmitter, ExternalPaths, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, ParentElement as _,
    PathPromptOptions, Pixels, Render, SharedString, StatefulInteractiveElement as _, Styled as _,
    Subscription, Task, Window, anchored, canvas, deferred, div, point,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{
    Enter, Escape, IndentInline, InputEvent, MoveDown, MoveUp, OutdentInline, Textarea,
    TextareaState,
};
use std::{cell::Cell, collections::HashMap, path::PathBuf, rc::Rc};

/// Rows the box grows to before it scrolls (138 px cap).
const MAX_ROWS: usize = 7;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ComposerEvent {
    /// Something the status bar should say (`Tell` in C#).
    Notice(SharedString),
}

/// The attachment options popover.
struct Options {
    index: usize,
    name: SharedString,
    spoiler: bool,
    description: Entity<TextareaState>,
}

/// What a redraw depends on beyond the room's draft state.
#[derive(Clone, Default, PartialEq)]
struct Seen {
    placeholder: String,
    send: bool,
    attach: bool,
    disabled: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct InviteOption {
    app_id: Option<Id>,
    label: SharedString,
}

fn invite_options(own: &[aaacord_types::activity::OwnActivity]) -> Vec<InviteOption> {
    let mut out = Vec::new();
    let mut has_spotify = false;
    for activity in own {
        if activity.joinable()
            && let Some(app_id) = activity.app_id.clone()
        {
            if out
                .iter()
                .any(|opt: &InviteOption| opt.app_id.as_ref() == Some(&app_id))
            {
                continue;
            }
            let label: SharedString = if activity.name.is_empty() {
                "Game".into()
            } else {
                activity.name.to_string().into()
            };
            out.push(InviteOption {
                app_id: Some(app_id),
                label,
            });
        } else if activity.is_spotify() && !has_spotify {
            has_spotify = true;
            let label: SharedString = if activity.name.is_empty() {
                "Spotify".into()
            } else {
                activity.name.to_string().into()
            };
            out.push(InviteOption {
                app_id: None,
                label,
            });
        }
    }
    out
}

enum ActivePicker {
    Emoji(Entity<EmojiPicker>),
    Gifs(Entity<GifPicker>),
    Stickers(Entity<StickerPicker>),
}

impl ActivePicker {
    fn menu_open(&self, cx: &App) -> bool {
        match self {
            ActivePicker::Emoji(p) => p.read(cx).menu_open(),
            ActivePicker::Gifs(_) | ActivePicker::Stickers(_) => false,
        }
    }

    fn render_view(&self) -> AnyElement {
        match self {
            ActivePicker::Emoji(p) => p.clone().into_any_element(),
            ActivePicker::Gifs(p) => p.clone().into_any_element(),
            ActivePicker::Stickers(p) => p.clone().into_any_element(),
        }
    }
}

pub struct Composer {
    store: Entity<Store>,
    room: Id,
    input: Entity<TextareaState>,
    sink: Rc<dyn SendSink>,
    suggestions: Option<complete::Suggestions>,
    /// The text, caret and selection the suggestions were built for.
    watched: Option<(SharedString, usize, bool)>,
    picker: Option<(ActivePicker, Subscription)>,
    picker_button: Rc<Cell<Bounds<Pixels>>>,
    calls: Option<Entity<CallCenter>>,
    memo: Option<(Entity<MemoPanel>, Subscription)>,
    memo_button: Rc<Cell<Bounds<Pixels>>>,
    invite_menu: Option<(Entity<MenuView>, Subscription)>,
    invite_button: Rc<Cell<Bounds<Pixels>>>,
    seen_invites: Vec<InviteOption>,
    _call_sub: Option<Subscription>,
    commands: commands::Commands,
    options: Option<Options>,
    notice: Option<SharedString>,
    /// Enter has sent and not yet been released; repeats are ignored.
    enter_held: bool,
    seen: Seen,
    staging: Vec<Task<()>>,
    _subscriptions: Vec<Subscription>,
}

impl EventEmitter<ComposerEvent> for Composer {}

impl Focusable for Composer {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.input.read(cx).focus_handle(cx)
    }
}

impl Composer {
    pub fn new(
        store: Entity<Store>,
        room: Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let draft = store
            .read(cx)
            .room(&room)
            .map(|r| r.draft.clone())
            .unwrap_or_default();
        let input = cx.new(|cx| {
            let mut state = TextareaState::new(window, cx)
                .auto_grow(1, MAX_ROWS)
                .default_value(draft.clone());
            state.set_selected_range(draft.len()..draft.len(), cx);
            state
        });
        let typed =
            cx.subscribe_in(
                &input,
                window,
                |this, _, event: &InputEvent, window, cx| match event {
                    InputEvent::Change => this.text_changed(window, cx),
                    InputEvent::Focus => this.enter_held = false,
                    InputEvent::Blur => {
                        this.close_suggestions(cx);
                        this.close_popup(cx);
                    }
                    InputEvent::PressEnter { .. } => {}
                },
            );
        let moved = cx.observe_in(&input, window, |this, _, window, cx| {
            this.refresh_suggestions(false, window, cx);
        });
        let changed = cx.subscribe_in(&store, window, |this, _, event, window, cx| {
            this.store_changed(event, window, cx);
        });
        let seen_invites = invite_options(&store.read(cx).live().own_activities);
        let mut composer = Self {
            store,
            room,
            input,
            sink: Rc::new(DemoSink),
            suggestions: None,
            watched: None,
            picker: None,
            picker_button: Rc::default(),
            calls: None,
            memo: None,
            memo_button: Rc::default(),
            invite_menu: None,
            invite_button: Rc::default(),
            seen_invites,
            _call_sub: None,
            commands: commands::Commands::default(),
            options: None,
            notice: None,
            enter_held: false,
            seen: Seen::default(),
            staging: Vec::new(),
            _subscriptions: vec![typed, moved, changed],
        };
        composer.refresh_state(window, cx);
        composer
    }

    /// Replaces where messages go. The live client passes its paced queue.
    pub fn set_sink(&mut self, sink: Rc<dyn SendSink>) {
        self.sink = sink;
    }

    /// Attaches the shared call center so the Memo button can open a [`MemoPanel`].
    pub fn set_calls(&mut self, center: Entity<CallCenter>, cx: &mut Context<Self>) {
        let sub = cx.subscribe(&center, |this, _, event, cx| {
            if matches!(event, CallCenterEvent::Changed) {
                if this.memo.is_some()
                    && this
                        .calls
                        .as_ref()
                        .is_some_and(|c| c.read(cx).snapshot().call.is_some())
                {
                    this.memo = None;
                }
                cx.notify();
            }
        });
        self.calls = Some(center);
        self._call_sub = Some(sub);
        cx.notify();
    }

    /// Opens or closes the voice memo popover for this room.
    pub fn toggle_memo(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.memo.take().is_some() {
            self.focus(window, cx);
            cx.notify();
            return;
        }
        let Some(center) = self.calls.clone() else {
            self.tell("Voice memos are unavailable right now.", cx);
            return;
        };
        if let Some(reason) = self.memo_blocked(cx) {
            self.tell(reason, cx);
            return;
        }
        self.picker = None;
        self.suggestions = None;
        let panel = cx.new(|cx| MemoPanel::new(self.store.clone(), center, self.room.clone(), cx));
        let sub =
            cx.subscribe_in(
                &panel,
                window,
                |this, _, event: &MemoEvent, window, cx| match event {
                    MemoEvent::Attached => {
                        this.tell("Voice memo attached. Press Send when ready.", cx);
                    }
                    MemoEvent::Close => {
                        this.memo = None;
                        this.focus(window, cx);
                        cx.notify();
                    }
                },
            );
        self.memo = Some((panel, sub));
        cx.notify();
    }

    fn memo_blocked(&self, cx: &App) -> Option<&'static str> {
        let room = self.state(cx)?;
        if !Self::editable(room)
            || !room.channel.access.memo
            || room.sending
            || room.edit.is_some()
            || !room.draft.is_empty()
            || !room.uploads.is_empty()
            || room.sticker.is_some()
        {
            return Some("Clear the draft and attachments before recording a memo.");
        }
        let center = self.calls.as_ref()?;
        let center = center.read(cx);
        call_model::unavailable_reason(self.store.read(cx), center).or_else(|| {
            center
                .snapshot()
                .call
                .is_some()
                .then_some("Leave voice before recording a separate memo.")
        })
    }

    #[cfg(test)]
    pub(crate) fn memo_panel(&self) -> Option<Entity<MemoPanel>> {
        self.memo.as_ref().map(|(p, _)| p.clone())
    }

    pub fn room_id(&self) -> &Id {
        &self.room
    }

    #[cfg(test)]
    pub(crate) fn emoji_picker(&self) -> Option<Entity<EmojiPicker>> {
        match &self.picker {
            Some((ActivePicker::Emoji(p), _)) => Some(p.clone()),
            _ => None,
        }
    }

    /// Puts the caret in the message box.
    pub fn focus(&self, window: &mut Window, cx: &mut App) {
        let handle = self.input.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
    }

    fn state<'a>(&self, cx: &'a App) -> Option<&'a Room> {
        self.store.read(cx).workspace().room(&self.room)
    }

    /// Changes the room and reports a composer change.
    fn edit_room(&self, cx: &mut Context<Self>, change: impl FnOnce(&mut Room)) {
        let id = self.room.clone();
        self.store.update(cx, |store, cx| {
            store.edit([StoreEvent::Composer(id.clone())], cx, |space, _| {
                if let Some(room) = space.room_mut(&id) {
                    change(room);
                }
            });
        });
    }

    fn tell(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        self.notice = Some(text.clone());
        cx.emit(ComposerEvent::Notice(text));
        cx.notify();
    }

    /// Whether typing is possible now.
    fn editable(room: &Room) -> bool {
        room.channel.access.send && (room.edit.is_none() || !room.sending) && !room.memo_staged()
    }

    /// Brings the placeholder and disabled state up to date. Returns whether
    /// anything visible changed.
    fn refresh_state(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let next = match self.state(cx) {
            Some(room) => Seen {
                placeholder: match self.staged(cx) {
                    Some(staged) if room.channel.access.send => staged.placeholder(),
                    _ => logic::placeholder(Some(room)),
                },
                send: room.channel.access.send,
                attach: room.channel.access.attach,
                disabled: !Self::editable(room),
            },
            None => Seen {
                placeholder: logic::placeholder(None),
                disabled: true,
                ..Seen::default()
            },
        };
        if next == self.seen {
            return false;
        }
        let (placeholder, disabled) = (next.placeholder.clone(), next.disabled);
        self.input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
            input.set_disabled(disabled, cx);
        });
        self.seen = next;
        true
    }

    fn store_changed(&mut self, event: &StoreEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event {
            StoreEvent::Composer(room) if *room == self.room => {
                self.sync_from_room(window, cx);
                self.refresh_state(window, cx);
                cx.notify();
            }
            StoreEvent::Messages { room, change } if *room == self.room => {
                if matches!(
                    change,
                    MessageChange::Removed(_) | MessageChange::Updated(_)
                ) {
                    self.drop_deleted_targets(cx);
                }
            }
            StoreEvent::Settings => {
                self.refresh_state(window, cx);
                cx.notify();
            }
            StoreEvent::Tabs | StoreEvent::Sidebar => {
                if self.refresh_state(window, cx) {
                    cx.notify();
                }
            }
            StoreEvent::Typing(room) if *room == self.room => {
                cx.notify();
            }
            StoreEvent::CommandsReady
            | StoreEvent::CommandChoices
            | StoreEvent::CommandModal(_)
            | StoreEvent::ModalSent { .. } => self.command_news(event, window, cx),
            StoreEvent::GifsReady => {
                if let Some((ActivePicker::Gifs(picker), _)) = &self.picker {
                    let store = self.store.read(cx);
                    let favorites = live_models::load_gif_favorites(store.settings());
                    let known = store.live().synced_gifs.clone();
                    let answer = store.live().gif_answer.clone();
                    picker.update(cx, |picker, cx| {
                        picker.set_favorites(favorites, known, cx);
                        if let Some((query, result)) = answer {
                            picker.loaded(&query, result, cx);
                        }
                    });
                }
            }
            StoreEvent::Accounts => {
                let is_demo = self.store.read(cx).workspace().is_demo();
                self.sink = if is_demo {
                    Rc::new(DemoSink)
                } else {
                    Rc::new(crate::live::LiveSink)
                };
                self.refresh_state(window, cx);
                cx.notify();
            }
            StoreEvent::Social => {
                let next = invite_options(&self.store.read(cx).live().own_activities);
                if next != self.seen_invites {
                    self.seen_invites = next;
                    if self.seen_invites.len() <= 1 {
                        self.invite_menu = None;
                    }
                    cx.notify();
                }
            }
            _ => {}
        }
    }

    /// Loads the room's draft into the box when something else changed it.
    fn sync_from_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some((draft, editing)) = self.state(cx).map(|r| (r.draft.clone(), r.edit.is_some()))
        else {
            return;
        };
        if self.filling_command() {
            // The box holds an option, unless something else now needs it.
            if editing || !draft.is_empty() {
                self.drop_command(window, cx);
            }
            return;
        }
        if *self.input.read(cx).value() == *draft {
            return;
        }
        self.input.update(cx, |input, cx| {
            let end = draft.len();
            input.set_value(draft, window, cx);
            input.set_selected_range(end..end, cx);
        });
    }

    /// Forgets a reply or edit whose message has been deleted.
    fn drop_deleted_targets(&mut self, cx: &mut Context<Self>) {
        let Some(room) = self.state(cx) else {
            return;
        };
        let gone = |post: &Option<std::sync::Arc<aaacord_types::Post>>| {
            post.as_ref()
                .is_some_and(|post| room.message(&post.id).is_none_or(|current| current.deleted))
        };
        let (reply, edit) = (gone(&room.reply), gone(&room.edit));
        if reply || edit {
            self.edit_room(cx, |room| {
                if reply {
                    room.reply = None;
                    room.send_nonce = None;
                }
                if edit {
                    room.finish_edit();
                }
            });
        }
    }

    fn text_changed(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.filling_command() {
            return;
        }
        let text = self.input.read(cx).value();
        let Some(draft) = self.state(cx).map(|r| r.draft.clone()) else {
            return;
        };
        if *text == *draft {
            return;
        }
        if let Some((cut, caret)) = logic::limit_change(&draft, &text) {
            self.input.update(cx, |input, cx| {
                input.set_value(cut.clone(), window, cx);
                input.set_selected_range(caret..caret, cx);
            });
            self.tell("This message is too long.", cx);
            self.save_draft(cut, cx);
            return;
        }
        self.notice = None;
        self.save_draft(text.to_string(), cx);
        let focused = self.input.focus_handle(cx).is_focused(window);
        let room_id = self.room.clone();
        self.store.update(cx, |store, cx| {
            store.live_report_typing(&room_id, focused, cx);
        });
    }

    fn save_draft(&mut self, text: String, cx: &mut Context<Self>) {
        self.edit_room(cx, |room| {
            room.draft = text;
            room.send_nonce = None;
        });
    }

    // Suggestions.

    fn close_suggestions(&mut self, cx: &mut Context<Self>) {
        if self.suggestions.take().is_some() {
            cx.notify();
        }
    }

    /// Rebuilds the list when the text or caret moved, or when `force`d.
    fn refresh_suggestions(&mut self, force: bool, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let key = (
            input.value(),
            input.cursor(),
            !input.selected_range().is_empty(),
        );
        if !force && self.watched.as_ref() == Some(&key) {
            return;
        }
        let composing = input.is_composing();
        let focused = self.input.focus_handle(cx).is_focused(window);
        self.watched = Some(key.clone());
        self.update_commands(window, cx);
        let found = (focused && !composing && !self.seen.disabled && !self.filling_command())
            .then(|| {
                let store = self.store.read(cx);
                complete::suggest(store, &self.room, &key.0, key.1, key.2)
            })
            .flatten();
        let Some((completion, candidates)) = found else {
            self.close_suggestions(cx);
            return;
        };
        let unchanged = self.suggestions.as_ref().is_some_and(|open| {
            open.completion.start == completion.start && open.candidates == candidates
        });
        match self.suggestions.as_mut().filter(|_| unchanged) {
            Some(open) => open.completion = completion,
            None => {
                self.suggestions = Some(complete::Suggestions {
                    completion,
                    candidates,
                    index: 0,
                    scroll: Default::default(),
                });
            }
        }
        // The caret moves when the box is next laid out.
        cx.on_next_frame(window, |_, _, cx| cx.notify());
        cx.notify();
    }

    fn choose_suggestion(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(open) = self.suggestions.take() else {
            return;
        };
        let Some(candidate) = open.candidates.get(index) else {
            return;
        };
        let text = self.input.read(cx).value();
        let insert = candidate.insert_text(chrono::Utc::now().timestamp());
        let applied = aaacord_content::compose::apply_completion(
            &text,
            &open.completion,
            &insert,
            logic::MAX_LENGTH,
        );
        let Some((result, caret)) = applied else {
            self.tell("This message is too long.", cx);
            return;
        };
        self.input.update(cx, |input, cx| {
            let replacement = &result[open.completion.start..caret];
            input.set_selected_range(open.completion.start..open.completion.end, cx);
            input.replace(replacement.to_owned(), window, cx);
            input.set_selected_range(caret..caret, cx);
        });
        self.text_changed(window, cx);
        if candidate.kind == aaacord_content::compose::CandidateKind::Emoji {
            self.store.update(cx, |store, cx| {
                store.configure(cx, |s| record_usage(&mut s.emoji_usage, &insert));
            });
        }
        self.watched = None;
        cx.notify();
    }

    // Sending and editing.

    /// Sends the draft, or saves the edit.
    pub fn submit(&mut self, cx: &mut Context<Self>) {
        if self.filling_command() {
            return;
        }
        let text = self.input.read(cx).value().to_string();
        if self.state(cx).is_some_and(|r| r.draft != text) {
            self.save_draft(text.clone(), cx);
        }
        let Some(room) = self.state(cx) else {
            return;
        };
        if !logic::can_submit(room) {
            return;
        }
        self.notice = None;
        self.suggestions = None;
        let request = match room.edit.clone() {
            Some(message) => SendRequest::Edit {
                room: self.room.clone(),
                message,
                text,
            },
            None => {
                // The live sink creates and reuses the nonce.
                self.edit_room(cx, |room| {
                    let nonce = room.send_nonce.take();
                    room.queue_draft(nonce);
                });
                SendRequest::Queued {
                    room: self.room.clone(),
                }
            }
        };
        let (sink, store) = (self.sink.clone(), self.store.clone());
        sink.submit(&store, request, cx);
    }

    /// Starts editing the newest own message. Returns whether there was one.
    fn edit_last(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(room) = self.state(cx) else {
            return false;
        };
        let me = self.store.read(cx).workspace().id().clone();
        if room.edit.is_some() || room.sending || !room.channel.access.send {
            return false;
        }
        if room.memo_staged() || room.sticker.is_some() || self.filling_command() {
            return false;
        }
        let Some(post) = logic::last_own(room, &me).cloned() else {
            return false;
        };
        self.edit_room(cx, |room| room.begin_edit(post));
        self.sync_from_room(window, cx);
        self.focus(window, cx);
        true
    }

    /// Cancels the edit, or else the reply.
    pub fn cancel_banner(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let Some(room) = self.state(cx) else {
            return false;
        };
        if room.sending || (room.edit.is_none() && room.reply.is_none()) {
            return false;
        }
        self.edit_room(cx, |room| {
            if room.edit.is_some() {
                room.finish_edit();
            } else {
                room.reply = None;
                room.send_nonce = None;
            }
        });
        self.sync_from_room(window, cx);
        self.focus(window, cx);
        true
    }

    fn toggle_silent(&mut self, cx: &mut Context<Self>) {
        let Some(room) = self.state(cx) else { return };
        if !room.channel.access.send || room.edit.is_some() {
            return;
        }
        let silent = !room.silent;
        self.edit_room(cx, |room| {
            room.silent = silent;
            room.send_nonce = None;
        });
        self.tell(
            if silent {
                "Silent message   ·   No notification will be sent."
            } else {
                "Notifications restored."
            },
            cx,
        );
    }

    // Keys. Each returns whether the key was used.

    fn enter(
        &mut self,
        ctrl: bool,
        shift: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let input = self.input.read(cx);
        if input.is_composing() {
            return false;
        }
        let (text, caret) = (input.value(), input.cursor());
        if let Some(open) = self.suggestions.as_ref().filter(|_| !ctrl && !shift) {
            let index = open.index;
            self.choose_suggestion(index, window, cx);
            return true;
        }
        if self.enter_held {
            return true;
        }
        if self.filling_command() {
            self.enter_held = true;
            self.commit_command(window, cx);
            return true;
        }
        if !ctrl && !shift && self.pick_selected(cx) {
            self.enter_held = true;
            return true;
        }
        let settings = self.store.read(cx).settings();
        let sends = logic::enter_sends(
            ctrl,
            shift,
            settings.ctrl_send,
            settings.newline_in_code,
            &text,
            caret,
        );
        if sends {
            self.enter_held = true;
            self.submit(cx);
        }
        sends
    }

    fn up(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if let Some(open) = &mut self.suggestions {
            open.step(false);
            cx.notify();
            return true;
        }
        if self.step_popup(false, cx) {
            return true;
        }
        self.input.read(cx).value().is_empty() && self.edit_last(window, cx)
    }

    fn down(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(open) = &mut self.suggestions else {
            return self.step_popup(true, cx);
        };
        open.step(true);
        cx.notify();
        true
    }

    fn tab(&mut self, back: bool, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(open) = self.suggestions.as_ref().filter(|_| !back) {
            let index = open.index;
            self.choose_suggestion(index, window, cx);
        } else if !back && self.tab_command(window, cx) {
            // Used by the command.
        } else if back {
            window.focus_prev(cx);
        } else {
            window.focus_next(cx);
        }
    }

    fn escape(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.suggestions.take().is_some() {
            cx.notify();
            return true;
        }
        if self.close_popup(cx) {
            return true;
        }
        if self.picker.take().is_some() {
            cx.notify();
            return true;
        }
        if self.drop_command(window, cx) {
            return true;
        }
        if self.memo.take().is_some() {
            cx.notify();
            return true;
        }
        if self.invite_menu.take().is_some() {
            cx.notify();
            return true;
        }
        self.cancel_banner(window, cx)
    }

    /// Invites the current room to the only active activity, or opens a menu when several apply.
    pub fn toggle_invite(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.invite_menu.take().is_some() {
            cx.notify();
            return;
        }
        if !self.state(cx).is_some_and(|r| r.channel.access.send) {
            return;
        }
        let options = invite_options(&self.store.read(cx).live().own_activities);
        self.seen_invites = options.clone();
        match options.len() {
            0 => {}
            1 => self.send_invite(options[0].app_id.clone(), cx),
            _ => {
                let entries: Vec<MenuEntry> = options
                    .iter()
                    .enumerate()
                    .map(|(index, opt)| {
                        MenuItem::new(
                            format!("invite:{index}"),
                            format!("Invite to {}", opt.label),
                        )
                        .into()
                    })
                    .collect();
                let anchor = self.invite_button.get();
                let pos = point(anchor.left(), anchor.top() - px(4.));
                let menu = open_context_menu(entries, pos, window, cx);
                let sub = cx.subscribe(&menu, move |this, _, event: &MenuEvent, cx| {
                    this.invite_menu = None;
                    if let MenuEvent::Activate(id) = event
                        && let Some(index) = id
                            .strip_prefix("invite:")
                            .and_then(|s| s.parse::<usize>().ok())
                        && let Some(opt) = options.get(index)
                    {
                        this.send_invite(opt.app_id.clone(), cx);
                    }
                    cx.notify();
                });
                self.picker = None;
                self.memo = None;
                self.invite_menu = Some((menu, sub));
                cx.notify();
            }
        }
    }

    fn send_invite(&mut self, app_id: Option<Id>, cx: &mut Context<Self>) {
        if !self.state(cx).is_some_and(|r| r.channel.access.send) {
            return;
        }
        let is_demo_or_offline = {
            let store = self.store.read(cx);
            store.workspace().is_demo() || store.is_offline()
        };
        if is_demo_or_offline {
            self.tell("Activity invites require a live Discord account.", cx);
            return;
        }
        let room_id = self.room.clone();
        let sent = self.store.update(cx, |store, cx| {
            store.live_invite_to_activity(room_id, app_id, cx)
        });
        if sent {
            self.tell("Invite sent.", cx);
        }
    }

    #[cfg(test)]
    pub(crate) fn invite_button_visible(&self, cx: &App) -> bool {
        self.state(cx).is_some_and(|r| {
            !self.seen_invites.is_empty() && r.channel.access.send && r.edit.is_none()
        })
    }

    #[cfg(test)]
    pub(crate) fn invite_menu_open(&self) -> bool {
        self.invite_menu.is_some()
    }

    // Attachments.

    /// Asks for files with the system picker.
    pub fn attach(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.state(cx).is_some_and(uploads::can_attach) {
            self.tell(uploads::UNAVAILABLE, cx);
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: true,
            prompt: Some("Attach files".into()),
        });
        let task = cx.spawn_in(window, async move |this, cx| {
            let Ok(Ok(Some(paths))) = paths.await else {
                return;
            };
            let _ = this.update_in(cx, |this, window, cx| this.stage_paths(paths, window, cx));
        });
        self.staging.push(task);
    }

    /// Checks the files off the UI thread, then stages them.
    pub fn stage_paths(
        &mut self,
        paths: Vec<PathBuf>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if !self.state(cx).is_some_and(uploads::accepts) {
            self.tell(
                "Attachments are unavailable while editing or with a sticker staged.",
                cx,
            );
            return;
        }
        let checked = cx
            .background_executor()
            .spawn(async move { uploads::check_files(paths) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let files = checked.await;
            let _ = this.update_in(cx, |this, window, cx| this.stage(files, window, cx));
        });
        self.staging.push(task);
    }

    /// Adds checked files; `None` means one of them was refused.
    fn stage(&mut self, files: Option<Vec<Upload>>, window: &mut Window, cx: &mut Context<Self>) {
        let Some(files) = files else {
            self.tell(uploads::REFUSED, cx);
            return;
        };
        let anonymise = self.store.read(cx).settings().anonymise_uploads;
        let mut staged = Ok(0);
        self.edit_room(cx, |room| {
            staged = uploads::stage(room, files, anonymise).map(|()| room.uploads.len());
        });
        let total = match staged {
            Ok(total) => total,
            Err(problem) => return self.tell(problem, cx),
        };
        self.focus(window, cx);
        self.tell(
            format!("{total} attached   ·   Local demo. Files stay on this PC."),
            cx,
        );
    }

    /// Handles a paste before the text box does. Copied files and pictures are
    /// staged; text is left to the box.
    fn paste(&mut self, item: &ClipboardItem, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if !self.state(cx).is_some_and(uploads::can_attach) {
            return false;
        }
        let paths: Vec<PathBuf> = item
            .entries()
            .iter()
            .filter_map(|entry| match entry {
                ClipboardEntry::ExternalPaths(paths) => Some(paths.paths().to_vec()),
                _ => None,
            })
            .flatten()
            .collect();
        if !paths.is_empty() {
            self.stage_paths(paths, window, cx);
            return true;
        }
        if item.text().is_some_and(|text| !text.is_empty()) {
            return false;
        }
        let Some(picture) = item.entries().iter().find_map(|entry| match entry {
            ClipboardEntry::Image(picture) => Some(picture.clone()),
            _ => None,
        }) else {
            return false;
        };
        let encoded = cx
            .background_executor()
            .spawn(async move { uploads::from_clipboard(&picture) });
        let task = cx.spawn_in(window, async move |this, cx| {
            let upload = encoded.await;
            let _ = this.update_in(cx, |this, window, cx| match upload {
                Some(upload) => this.stage(Some(vec![upload]), window, cx),
                None => this.tell(uploads::BAD_CLIPBOARD, cx),
            });
        });
        self.staging.push(task);
        true
    }

    fn remove_upload(&mut self, index: usize, cx: &mut Context<Self>) {
        self.options = None;
        self.edit_room(cx, |room| {
            if index < room.uploads.len() {
                room.uploads.remove(index);
                room.send_nonce = None;
            }
        });
    }

    fn open_options(&mut self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let Some(upload) = self.state(cx).and_then(|r| r.uploads.get(index)) else {
            return;
        };
        if upload.is_memo() {
            return;
        }
        let (name, spoiler, description) = (
            SharedString::from(upload.file_name()),
            upload.spoiler,
            upload.description.to_string(),
        );
        let description = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 6)
                .default_value(description)
        });
        let handle = description.read(cx).focus_handle(cx);
        window.focus(&handle, cx);
        self.options = Some(Options {
            index,
            name,
            spoiler,
            description,
        });
        cx.notify();
    }

    fn close_options(&mut self, save: bool, window: &mut Window, cx: &mut Context<Self>) {
        let Some(options) = self.options.take() else {
            return;
        };
        if save {
            // The description is at most 1024 UTF-16 units.
            let typed = options.description.read(cx).value();
            let mut units = 0;
            let description: String = typed
                .chars()
                .take_while(|c| {
                    units += c.len_utf16();
                    units <= 1024
                })
                .collect();
            self.edit_room(cx, |room| {
                if let Some(upload) = room.uploads.get_mut(options.index) {
                    upload.spoiler = options.spoiler;
                    upload.description = description.into();
                    room.send_nonce = None;
                }
            });
        }
        self.focus(window, cx);
        cx.notify();
    }

    // Emoji picker.

    pub fn toggle_picker(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.picker.take().is_some() {
            self.focus(window, cx);
            cx.notify();
            return;
        }
        self.open_picker_tab(PickerTab::Emoji, window, cx);
    }

    pub fn open_picker_tab(&mut self, tab: PickerTab, window: &mut Window, cx: &mut Context<Self>) {
        let Some(room) = self.state(cx) else { return };
        if !Self::editable(room) {
            self.tell("Read only", cx);
            return;
        }
        let group = room.group_id.clone();
        self.suggestions = None;
        self.memo = None;
        match tab {
            PickerTab::Emoji => {
                let store = self.store.clone();
                let picker = cx.new(|cx| EmojiPicker::new(store, Some(group), window, cx));
                let events = cx.subscribe_in(&picker, window, |this, _, event, window, cx| {
                    match event {
                        PickerEvent::Chosen(token) => {
                            this.picker = None;
                            this.insert(token, window, cx);
                        }
                        PickerEvent::SwitchTab(target) => {
                            this.open_picker_tab(*target, window, cx);
                        }
                        PickerEvent::Dismissed => {
                            this.picker = None;
                            this.focus(window, cx);
                        }
                    }
                    cx.notify();
                });
                let handle = picker.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                self.picker = Some((ActivePicker::Emoji(picker), events));
            }
            PickerTab::Gifs => {
                let store = self.store.read(cx);
                let favorites = live_models::load_gif_favorites(store.settings());
                let remote = !store.workspace().is_demo();
                let model = GifPickerModel {
                    trending: store.live().gifs.clone(),
                    remote,
                    known: store.live().synced_gifs.clone(),
                    favorites,
                    recent_searches: Vec::new(),
                    initial_tab: crate::tools::GifTab::Trending,
                };
                let picker = cx.new(|cx| GifPicker::new(model, window, cx));
                let events = cx.subscribe_in(
                    &picker,
                    window,
                    |this, _, event: &GifPickerEvent, window, cx| {
                        match event {
                            GifPickerEvent::Selected(item) => {
                                this.picker = None;
                                if !item.url.is_empty() {
                                    this.insert(&item.url, window, cx);
                                }
                            }
                            GifPickerEvent::FavoriteToggled { id, favorite } => {
                                let (id, favorite) = (id.clone(), *favorite);
                                this.store.update(cx, |store, cx| {
                                    store.configure(cx, |settings| {
                                        live_models::save_gif_favorite(settings, &id, favorite);
                                    });
                                });
                            }
                            GifPickerEvent::Request(query) => {
                                let query = query.clone();
                                this.store
                                    .update(cx, |store, cx| store.live_load_gifs(query, cx));
                            }
                            GifPickerEvent::SwitchTab(target) => {
                                this.open_picker_tab(*target, window, cx);
                            }
                            GifPickerEvent::Dismissed => {
                                this.picker = None;
                                this.focus(window, cx);
                            }
                        }
                        cx.notify();
                    },
                );
                let handle = picker.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                if remote {
                    // Now that its requests are heard.
                    picker.update(cx, |picker, cx| picker.refresh(cx));
                    self.store
                        .update(cx, |store, cx| store.live_sync_favorite_gifs(cx));
                }
                self.picker = Some((ActivePicker::Gifs(picker), events));
            }
            PickerTab::Stickers => {
                let favorites = live_models::load_sticker_favorites(self.store.read(cx).settings());
                let model = StickerPickerModel {
                    packs: Vec::new(),
                    custom: Vec::new(),
                    favorites,
                };
                let picker = cx.new(|cx| StickerPicker::new(model, window, cx));
                let events = cx.subscribe_in(
                    &picker,
                    window,
                    |this, _, event: &StickerPickerEvent, window, cx| {
                        match event {
                            StickerPickerEvent::Selected(sticker) => {
                                this.picker = None;
                                let sticker = sticker.clone();
                                this.edit_room(cx, |room| {
                                    room.sticker = Some(sticker);
                                    room.send_nonce = None;
                                });
                                this.focus(window, cx);
                            }
                            StickerPickerEvent::FavoriteToggled { key, favorite } => {
                                let (key, favorite) = (key.clone(), *favorite);
                                this.store.update(cx, |store, cx| {
                                    store.configure(cx, |settings| {
                                        live_models::save_sticker_favorite(
                                            settings, &key, favorite,
                                        );
                                    });
                                });
                            }
                            StickerPickerEvent::SwitchTab(target) => {
                                this.open_picker_tab(*target, window, cx);
                            }
                            StickerPickerEvent::Dismissed => {
                                this.picker = None;
                                this.focus(window, cx);
                            }
                        }
                        cx.notify();
                    },
                );
                let handle = picker.read(cx).focus_handle(cx);
                window.focus(&handle, cx);
                self.picker = Some((ActivePicker::Stickers(picker), events));
            }
        }
        cx.notify();
    }

    /// Puts `text` at the caret, replacing a selection (`InsertComposerText`).
    pub fn insert(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.seen.disabled {
            self.tell("Read only", cx);
            return;
        }
        let input = self.input.read(cx);
        let selected = input.selected_range();
        let value = input.value();
        let dropped = value.get(selected).map(logic::length).unwrap_or(0);
        if logic::length(&value) - dropped + logic::length(text) > logic::MAX_LENGTH {
            self.tell("This message is too long.", cx);
            return;
        }
        let text = text.to_owned();
        self.input
            .update(cx, |input, cx| input.replace(text, window, cx));
        self.text_changed(window, cx);
        self.focus(window, cx);
    }

    // Drawing.

    fn chip(&self, id: impl Into<gpui::ElementId>, cx: &App) -> gpui::Stateful<gpui::Div> {
        let c = theme(cx).colors;
        div()
            .id(id)
            .flex()
            .items_center()
            .m(px(2.))
            .min_h(px(27.))
            .max_w(px(305.))
            .bg(c.bar)
            .text_size(px(12.))
    }

    fn chip_text(text: impl Into<SharedString>) -> gpui::Div {
        div()
            .px(px(5.))
            .min_w_0()
            .whitespace_nowrap()
            .overflow_hidden()
            .text_ellipsis()
            .child(text.into())
    }

    fn file_strip(&self, room: &Room, cx: &mut Context<Self>) -> Option<AnyElement> {
        if room.edit.is_some() || room.uploads.is_empty() && room.sticker.is_none() && !room.silent
        {
            return None;
        }
        let c = theme(cx).colors;
        let mut chips = Vec::new();
        for (index, upload) in room.uploads.iter().enumerate() {
            let name = upload.file_name();
            chips.push(
                self.chip(("upload", index), cx)
                    .child(
                        div()
                            .id(("upload-options", index))
                            .role(gpui::Role::Button)
                            .aria_label(format!("Attachment options · {name}"))
                            .min_w_0()
                            .py(px(5.))
                            .hover(move |style| style.bg(c.hover))
                            .tooltip(crate::ui::tooltip(format!("Attachment options · {name}")))
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.open_options(index, window, cx)
                            }))
                            .child(Self::chip_text(uploads::chip_label(upload))),
                    )
                    .child(
                        Button::glyph(
                            ("remove-upload", index),
                            glyph::CANCEL,
                            format!("Remove {name}"),
                        )
                        .glyph_size(px(10.))
                        .width(px(24.))
                        .height(px(27.))
                        .on_click(cx.listener(move |this, _, _, cx| this.remove_upload(index, cx))),
                    )
                    .into_any_element(),
            );
        }
        if let Some(sticker) = &room.sticker {
            chips.push(
                self.chip("sticker", cx)
                    .child(Self::chip_text(format!("Sticker   ·   {}", sticker.name)))
                    .child(
                        Button::glyph(
                            "remove-sticker",
                            glyph::CANCEL,
                            format!("Remove {}", sticker.name),
                        )
                        .glyph_size(px(10.))
                        .width(px(24.))
                        .height(px(27.))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.edit_room(cx, |room| {
                                room.sticker = None;
                                room.send_nonce = None;
                            })
                        })),
                    )
                    .into_any_element(),
            );
        }
        if room.silent {
            chips.push(
                self.chip("silent", cx)
                    .child(Self::chip_text("Silent   ·   No notification"))
                    .child(
                        Button::glyph("remove-silent", glyph::CANCEL, "Cancel silent message")
                            .glyph_size(px(10.))
                            .width(px(24.))
                            .height(px(27.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.edit_room(cx, |room| {
                                    room.silent = false;
                                    room.send_nonce = None;
                                })
                            })),
                    )
                    .into_any_element(),
            );
        }
        Some(
            div()
                .id("attachments")
                .flex()
                .flex_wrap()
                .max_h(px(104.))
                .overflow_y_scroll()
                .px(px(6.))
                .pt(px(4.))
                .children(chips)
                .into_any_element(),
        )
    }

    fn banner(&self, room: &Room, cx: &mut Context<Self>) -> Option<AnyElement> {
        let text = logic::banner(room)?;
        let c = theme(cx).colors;
        Some(
            div()
                .flex()
                .items_center()
                .h(px(27.))
                .bg(c.selection)
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .px(px(10.))
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(text),
                )
                .child(
                    Button::glyph("cancel-reply", glyph::CANCEL, "Cancel reply")
                        .glyph_size(px(10.))
                        .width(px(30.))
                        .height(px(27.))
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.cancel_banner(window, cx);
                        })),
                )
                .into_any_element(),
        )
    }

    fn options_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let options = self.options.as_ref()?;
        let theme = theme(cx).clone();
        let c = theme.colors;
        let entity = cx.entity();
        let spoiler = options.spoiler;
        Some(
            deferred(
                anchored()
                    .anchor(Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(4.))
                    .child(
                        div()
                            .id("attachment-options")
                            .role(gpui::Role::Dialog)
                            .aria_label("Attachment")
                            .w(px(300.))
                            .p(px(10.))
                            .bg(c.bar)
                            .border_1()
                            .border_color(c.line)
                            .rounded(px(6.))
                            .occlude()
                            .text_size(px(12.))
                            .text_color(c.ink)
                            .font_family(theme.fonts.ui.clone())
                            .on_mouse_down_out(cx.listener(|this, _, window, cx| {
                                this.close_options(false, window, cx)
                            }))
                            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                                cx.stop_propagation();
                                this.close_options(false, window, cx);
                            }))
                            .child(
                                div()
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .mb(px(6.))
                                    .child(options.name.clone()),
                            )
                            .child(
                                Checkbox::new("spoiler", "Mark as spoiler", spoiler).on_change(
                                    move |on, _, cx| {
                                        entity.update(cx, |this, cx| {
                                            if let Some(options) = &mut this.options {
                                                options.spoiler = on;
                                                cx.notify();
                                            }
                                        })
                                    },
                                ),
                            )
                            .child(
                                div()
                                    .mt(px(6.))
                                    .mb(px(3.))
                                    .text_color(c.faint)
                                    .child("Description for screen readers"),
                            )
                            .child(
                                div()
                                    .bg(c.base)
                                    .border_1()
                                    .border_color(c.line)
                                    .rounded(px(2.))
                                    .max_h(px(130.))
                                    .child(
                                        Textarea::new(&options.description)
                                            .appearance(false)
                                            .aria_label("Description for screen readers")
                                            .text_size(px(12.))
                                            .text_color(c.ink),
                                    ),
                            )
                            .child(div().flex().justify_end().mt(px(8.)).child(
                                Button::new("attachment-done", "Done").primary().on_click(
                                    cx.listener(|this, _, window, cx| {
                                        this.close_options(true, window, cx)
                                    }),
                                ),
                            )),
                    ),
            )
            .with_priority(2)
            .into_any_element(),
        )
    }

    fn suggestion_popover(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let open = self.suggestions.as_ref()?;
        let (caret, _) = self.input.read(cx).cursor_layout()?;
        let store = self.store.read(cx);
        let icons: HashMap<Id, String> = store
            .room(&self.room)
            .and_then(|room| store.workspace().group(&room.group_id))
            .map(|group| {
                group
                    .roles
                    .iter()
                    .filter(|role| !role.unicode_emoji.is_empty())
                    .map(|role| (role.id.clone(), role.unicode_emoji.to_string()))
                    .collect()
            })
            .unwrap_or_default();
        let entity = cx.entity();
        let choose = Rc::new(move |index, window: &mut Window, cx: &mut App| {
            entity.update(cx, |this, cx| this.choose_suggestion(index, window, cx));
        });
        let list = complete::list(open, &icons, choose, cx);
        Some(
            deferred(
                anchored()
                    .position(point(caret.origin.x - px(12.), caret.origin.y - px(12.)))
                    .anchor(Anchor::BottomLeft)
                    .snap_to_window_with_margin(px(4.))
                    .child(list),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn picker_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (picker, _) = self.picker.as_ref()?;
        let button = self.picker_button.clone();
        let anchor = self.picker_button.get();
        let view = picker.render_view();
        Some(
            deferred(
                anchored()
                    .position(point(anchor.right(), anchor.top() - px(10.)))
                    .anchor(Anchor::BottomRight)
                    .snap_to_window_with_margin(px(4.))
                    .child(
                        div()
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &gpui::MouseDownEvent, _, cx| {
                                    let on_button = button.get().contains(&event.position);
                                    let menu =
                                        this.picker.as_ref().is_some_and(|(p, _)| p.menu_open(cx));
                                    if !on_button && !menu {
                                        this.picker = None;
                                        cx.notify();
                                    }
                                },
                            ))
                            .child(view),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn memo_popover(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let (panel, _) = self.memo.as_ref()?;
        let button = self.memo_button.clone();
        let anchor = self.memo_button.get();
        let c = theme(cx).colors;
        Some(
            deferred(
                anchored()
                    .position(point(anchor.right(), anchor.top() - px(10.)))
                    .anchor(Anchor::BottomRight)
                    .snap_to_window_with_margin(px(4.))
                    .child(
                        div()
                            .id("memo-popover")
                            .w(px(418.))
                            .bg(c.panel)
                            .border_1()
                            .border_color(c.line)
                            .rounded(px(6.))
                            .shadow_lg()
                            .overflow_hidden()
                            .occlude()
                            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                                cx.stop_propagation();
                                this.memo = None;
                                this.focus(window, cx);
                                cx.notify();
                            }))
                            .on_mouse_down_out(cx.listener(
                                move |this, event: &gpui::MouseDownEvent, _, cx| {
                                    if !button.get().contains(&event.position) {
                                        this.memo = None;
                                        cx.notify();
                                    }
                                },
                            ))
                            .child(panel.clone()),
                    ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    fn text_box(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme = theme(cx).clone();
        let paste = cx.weak_entity();
        div()
            .flex_1()
            .min_w_0()
            .min_h(px(39.))
            .flex()
            .items_center()
            .capture_action(cx.listener(|this, action: &Enter, window, cx| {
                if this.enter(action.secondary, action.shift, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveUp, window, cx| {
                if this.up(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.down(cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                cx.stop_propagation();
                this.tab(false, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, window, cx| {
                cx.stop_propagation();
                this.tab(true, window, cx);
            }))
            .capture_action(cx.listener(|this, _: &Escape, window, cx| {
                if this.escape(window, cx) {
                    cx.stop_propagation();
                }
            }))
            .on_key_up(cx.listener(|this, event: &KeyUpEvent, _, _| {
                if event.keystroke.key == "enter" {
                    this.enter_held = false;
                }
            }))
            .child(
                Textarea::new(&self.input)
                    .appearance(false)
                    .when(theme.has_wallpaper(), |input| input.bg(theme.colors.base))
                    .disabled(self.seen.disabled)
                    .aria_label("Message")
                    .w_full()
                    .px(px(1.))
                    .max_h(px(138.))
                    .font_family(theme.fonts.chat.clone())
                    .text_size(theme.metrics.chat_text)
                    .text_color(theme.colors.ink)
                    .on_paste(move |item, window, cx| {
                        paste
                            .update(cx, |this, cx| this.paste(item, window, cx))
                            .unwrap_or(false)
                    }),
            )
            .into_any_element()
    }

    fn toolbar(&self, room: &Room, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let editable = Self::editable(room);
        let has_content = !self.input.read(cx).value().trim().is_empty()
            || room.edit.is_none() && (!room.uploads.is_empty() || room.sticker.is_some());
        let send_enabled = if self.filling_command() {
            editable && self.can_commit(cx)
        } else {
            editable && !(room.sending && room.send_cancel.is_none()) && has_content
        };
        let silent = room.silent;
        let button = self.picker_button.clone();
        let silent_setting = self.store.read(cx).settings().silent_messages;
        let text = self.text_box(cx);
        // Kept aligned to the bottom as the box grows.
        let cell = |child: AnyElement| div().flex().items_center().h(px(39.)).child(child);
        div()
            .flex()
            .items_end()
            .child(cell(
                Button::glyph("attach", glyph::ATTACH, "Attach files (Ctrl+U)")
                    .glyph_size(px(15.))
                    .width(px(31.))
                    .disabled(!editable || !uploads::can_attach(room))
                    .on_click(cx.listener(|this, _, window, cx| this.attach(window, cx)))
                    .into_any_element(),
            ))
            .when(silent_setting && room.edit.is_none(), |this| {
                this.child(cell(
                    Button::glyph(
                        "silent-toggle",
                        glyph::MUTE,
                        if silent {
                            "Silent message on · click to restore notifications"
                        } else {
                            "Silent message · no notification"
                        },
                    )
                    .toggled(silent)
                    .disabled(!room.channel.access.send)
                    .on_click(cx.listener(|this, _, _, cx| this.toggle_silent(cx)))
                    .into_any_element(),
                ))
            })
            .when(
                !self.seen_invites.is_empty() && room.channel.access.send && room.edit.is_none(),
                |this| {
                    let invite_button = self.invite_button.clone();
                    let label: SharedString = if self.seen_invites.len() == 1 {
                        format!("Invite to {}", self.seen_invites[0].label).into()
                    } else {
                        "Invite to activity".into()
                    };
                    let open = self.invite_menu.is_some();
                    this.child(cell(
                        div()
                            .relative()
                            .child(
                                Button::glyph("invite-activity", glyph::MEMBERS, label)
                                    .glyph_size(px(15.))
                                    .toggled(open)
                                    .disabled(!editable)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.toggle_invite(window, cx);
                                    })),
                            )
                            .child(
                                canvas(
                                    move |bounds, _, _| invite_button.set(bounds),
                                    |_, _, _, _| {},
                                )
                                .absolute()
                                .top_0()
                                .left_0()
                                .size_full(),
                            )
                            .into_any_element(),
                    ))
                },
            )
            .child(text)
            .child(cell(
                div()
                    .relative()
                    .child(
                        Button::glyph("emoji", glyph::EMOJI, "Emoji picker")
                            .tooltip("Emoji")
                            .glyph_size(px(15.))
                            .disabled(!editable)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_picker(window, cx)),
                            ),
                    )
                    .child(
                        canvas(move |bounds, _, _| button.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .into_any_element(),
            ))
            .child(cell({
                let memo_button = self.memo_button.clone();
                let blocked = if self.calls.is_none() {
                    Some("Voice memos are unavailable right now.")
                } else {
                    self.memo_blocked(cx)
                };
                let open = self.memo.is_some();
                div()
                    .relative()
                    .child(
                        Button::glyph("memo", glyph::MICROPHONE, "Record a voice memo")
                            .tooltip(blocked.unwrap_or("Record a voice memo"))
                            .glyph_size(px(15.))
                            .toggled(open)
                            .disabled(!open && blocked.is_some())
                            .on_click(
                                cx.listener(|this, _, window, cx| this.toggle_memo(window, cx)),
                            ),
                    )
                    .child(
                        canvas(move |bounds, _, _| memo_button.set(bounds), |_, _, _, _| {})
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full(),
                    )
                    .into_any_element()
            }))
            .child(cell(
                Button::glyph("send", glyph::SEND, "Send")
                    .tooltip(if self.store.read(cx).settings().ctrl_send {
                        "Send (Ctrl+Enter)"
                    } else {
                        "Send (Enter)"
                    })
                    .glyph_size(px(17.))
                    .width(px(43.))
                    .color(c.accent)
                    .disabled(!send_enabled)
                    .on_click(cx.listener(|this, _, window, cx| {
                        if this.filling_command() {
                            this.commit_command(window, cx);
                        } else {
                            this.submit(cx);
                        }
                    }))
                    .into_any_element(),
            ))
            .when(room.send_cancel.is_some(), |this| {
                this.child(cell(
                    Button::new("cancel-send", "Cancel send")
                        .flat()
                        .color(c.danger)
                        .on_click(cx.listener(|this, _, _, cx| {
                            if let Some(room) = this.state(cx) {
                                room.cancel_send();
                            }
                        }))
                        .into_any_element(),
                ))
            })
            .into_any_element()
    }
}

impl Render for Composer {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let store = self.store.clone();
        let Some(room) = store.read(cx).workspace().room(&self.room).cloned() else {
            return div().into_any_element();
        };
        let strip = self.file_strip(&room, cx);
        let banner = self.banner(&room, cx);
        let toolbar = self.toolbar(&room, cx);
        let suggestions = self.suggestion_popover(cx);
        let picker = self.picker_popover(cx);
        let memo = self.memo_popover(cx);
        let options = self.options_popover(cx);
        let value = self.input.read(cx).value();
        let counter = logic::remaining(&value);
        let notice = self.notice.clone();
        let typing_line = store
            .read(cx)
            .typing_line(&self.room)
            .map(|line| SharedString::from(line.to_owned()));
        let drag_bg = c.selection;
        let command_popup = self.command_popover();
        let command_bar = self.command_bar();
        let command_modal = self.command_dialog(window, cx);
        div()
            .id("composer")
            .key_context("Composer")
            .relative()
            .flex()
            .flex_col()
            .w_full()
            .bg(theme.surface(c.base))
            .border_t_1()
            .border_color(c.line)
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .drag_over::<ExternalPaths>(move |style, _, _, _| style.bg(drag_bg))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, window, cx| {
                this.stage_paths(paths.paths().to_vec(), window, cx)
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                let stroke = &event.keystroke;
                if stroke.modifiers.control && !stroke.modifiers.alt && stroke.key == "u" {
                    cx.stop_propagation();
                    this.attach(window, cx);
                }
            }))
            .when_some(strip, |this, strip| this.child(strip))
            .when_some(banner, |this, banner| this.child(banner))
            .when_some(command_bar, |this, bar| this.child(bar))
            .when(
                notice.is_some() || typing_line.is_some() || counter.is_some(),
                |this| {
                    this.child(
                        div()
                            .flex()
                            .px(px(10.))
                            .pt(px(3.))
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(c.faint)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .whitespace_nowrap()
                                    .overflow_hidden()
                                    .text_ellipsis()
                                    .children(notice.or(typing_line)),
                            )
                            .children(counter.map(|left| {
                                div()
                                    .flex_none()
                                    .when(left == 0, |this| this.text_color(c.danger))
                                    .child(format!("{left}"))
                            })),
                    )
                },
            )
            .child(toolbar)
            .children(suggestions)
            .children(picker)
            .children(memo)
            .when_some(self.invite_menu.as_ref(), |this, (menu, _)| {
                this.child(context_menu_layer(menu, cx))
            })
            .children(options)
            .children(command_popup)
            .children(command_modal)
            .into_any_element()
    }
}
