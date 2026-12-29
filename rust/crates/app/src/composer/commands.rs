//! Slash commands in the message box: the list after a `/`, filling in a
//! command's options one at a time, and the form an app may answer with.
//!
//! While a command is filled in, the box holds the option being typed. None of it is saved
//! as the room's draft, so it can never be sent as a message.

use super::{Composer, StoreEvent};
use crate::{
    store::Store,
    theme::theme,
    tools::{
        CommandEvent, CommandModalDialog, CommandOption, CommandOptionBar, CommandOptionType,
        SlashCandidate, SlashPopup, StagedCommand,
    },
};
use aaacord_types::{Member, RoomKind};
use gpui::{
    AnyElement, AppContext as _, Context, Entity, Focusable as _, InteractiveElement as _,
    IntoElement, ParentElement as _, Styled as _, Subscription, Task, Window, anchored, deferred,
    div, point, px,
};
use std::time::Duration;

/// The longest `/` text that is still looked up.
const LONGEST: usize = 64;
/// How many values are offered at a time.
const SHOWN: usize = 8;
/// How long typing must rest before an app is asked for values.
const REST: Duration = Duration::from_millis(350);

#[derive(Default)]
pub(super) struct Commands {
    popup: Option<(Entity<SlashPopup>, Subscription)>,
    bar: Option<(Entity<CommandOptionBar>, Subscription)>,
    modal: Option<(Entity<CommandModalDialog>, Subscription)>,
    /// The form that was sent and has not been answered.
    modal_nonce: Option<String>,
    /// The values asked for last.
    asked: Option<String>,
    asking: Option<Task<()>>,
}

/// Whether `text` up to `caret` is the start of a command. Returns what follows the `/`.
fn command_query(text: &str, caret: usize) -> Option<&str> {
    let query = text.get(..caret)?.strip_prefix('/')?;
    (query.chars().count() < LONGEST && !query.contains(char::is_whitespace)).then_some(query)
}

/// Channels, roles or people that fit an option.
fn entities(
    store: &Store,
    room: &str,
    kind: CommandOptionType,
    query: &str,
) -> Vec<SlashCandidate> {
    use CommandOptionType::{Channel, Mentionable, Role, User};
    let workspace = store.workspace();
    let Some(room) = workspace.room(room) else {
        return Vec::new();
    };
    let needle = query.trim().trim_start_matches(['@', '#']).to_lowercase();
    let fits = |text: &str| needle.is_empty() || text.to_lowercase().contains(&needle);
    let dm = room.channel.kind.is_dm();
    let group = (!dm).then(|| workspace.group(&room.group_id)).flatten();
    let mut found = Vec::new();
    if kind == Channel
        && let Some(group) = group
    {
        found.extend(
            group
                .rooms
                .iter()
                .filter_map(|id| workspace.room(id))
                .filter(|room| fits(&room.channel.name))
                .take(SHOWN)
                .map(|room| {
                    let detail = match room.channel.kind {
                        RoomKind::Thread => "Thread",
                        kind if kind.is_voice() => "Voice",
                        _ => "Channel",
                    };
                    SlashCandidate::value(format!("#{}", room.channel.name), detail, &**room.id())
                }),
        );
    }
    if matches!(kind, Role | Mentionable)
        && let Some(group) = group
    {
        let mut roles: Vec<_> = group
            .roles
            .iter()
            .filter(|role| role.id != group.id && !role.name.is_empty() && fits(&role.name))
            .collect();
        roles.sort_by_key(|role| std::cmp::Reverse(role.position));
        found.extend(
            roles
                .into_iter()
                .take(SHOWN)
                .map(|role| SlashCandidate::value(format!("@{}", role.name), "Role", &*role.id)),
        );
    }
    if matches!(kind, User | Mentionable) {
        let everyone = match group {
            Some(group) => &group.members,
            None => &room.channel.recipients,
        };
        let mut people: Vec<&Member> = everyone
            .iter()
            .filter(|m| {
                !m.display().is_empty() && (fits(m.display()) || fits(&m.name) || fits(&m.handle))
            })
            .collect();
        people.sort_by_cached_key(|m| m.display().to_lowercase());
        found.extend(people.into_iter().take(SHOWN).map(|m| {
            let handle = if m.handle.is_empty() {
                String::new()
            } else {
                format!("@{}", m.handle)
            };
            SlashCandidate::value(&**m.display(), handle, &*m.id)
        }));
    }
    found
}

/// Values this client can offer without asking the app.
fn known_values(
    store: &Store,
    room: &str,
    option: &CommandOption,
    query: &str,
) -> Vec<SlashCandidate> {
    let needle = query.trim().to_lowercase();
    if !option.choices.is_empty() {
        return option
            .choices
            .iter()
            .filter(|choice| {
                choice.name.to_lowercase().contains(&needle)
                    || choice.value.to_lowercase().contains(&needle)
            })
            .map(|choice| SlashCandidate::value(&choice.name, "", &choice.value))
            .collect();
    }
    match option.kind {
        CommandOptionType::Boolean => ["True", "False"]
            .into_iter()
            .filter(|name| name.to_lowercase().starts_with(&needle))
            .map(|name| SlashCandidate::value(name, "", name.to_lowercase()))
            .collect(),
        CommandOptionType::User
        | CommandOptionType::Channel
        | CommandOptionType::Role
        | CommandOptionType::Mentionable => entities(store, room, option.kind, query),
        _ => Vec::new(),
    }
}

impl Composer {
    /// The command being filled in.
    pub(super) fn staged<'a>(&self, cx: &'a gpui::App) -> Option<&'a StagedCommand> {
        self.commands
            .bar
            .as_ref()
            .map(|(bar, _)| bar.read(cx).staged())
    }

    pub(super) fn filling_command(&self) -> bool {
        self.commands.bar.is_some()
    }

    /// Whether Send would do something for the command being filled in.
    pub(super) fn can_commit(&self, cx: &gpui::App) -> bool {
        self.staged(cx).is_some_and(StagedCommand::ready_to_run)
            || self.commands.popup.is_some()
            || !self.input.read(cx).value().trim().is_empty()
    }

    pub(super) fn close_popup(&mut self, cx: &mut Context<Self>) -> bool {
        self.commands.asked = None;
        self.commands.asking = None;
        let open = self.commands.popup.take().is_some();
        if open {
            cx.notify();
        }
        open
    }

    fn show_popup(&mut self, popup: SlashPopup, window: &mut Window, cx: &mut Context<Self>) {
        if popup.candidates().is_empty() {
            self.commands.popup = None;
        } else {
            let popup = cx.new(|_| popup);
            let picked = cx.subscribe_in(&popup, window, Self::command_event);
            self.commands.popup = Some((popup, picked));
        }
        cx.notify();
    }

    fn command_event<T>(
        &mut self,
        _: &Entity<T>,
        event: &CommandEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            CommandEvent::PickCommand(staged) => self.stage_command(staged, window, cx),
            CommandEvent::PickValue { value, label } => {
                self.accept_value(value, Some(label.clone()), window, cx);
            }
            CommandEvent::Run => self.run_command(window, cx),
            CommandEvent::Cancel => {
                self.drop_command(window, cx);
                self.focus(window, cx);
            }
            CommandEvent::SubmitModal { modal, values } => {
                let sent = self.store.update(cx, |store, cx| {
                    store.submit_modal((**modal).clone(), values.clone(), cx)
                });
                if sent.is_none()
                    && let Some((dialog, _)) = &self.commands.modal
                {
                    dialog.update(cx, |dialog, cx| dialog.failed("Could not submit form.", cx));
                }
                self.commands.modal_nonce = sent;
            }
            CommandEvent::CancelModal => {
                self.commands.modal = None;
                self.commands.modal_nonce = None;
                self.focus(window, cx);
                cx.notify();
            }
        }
    }

    /// Brings the list up to date with the text and caret.
    pub(super) fn update_commands(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let input = self.input.read(cx);
        let idle = self.seen.disabled
            || input.is_composing()
            || !input.focus_handle(cx).is_focused(window);
        let (text, caret) = (input.value(), input.cursor());
        let selecting = !input.selected_range().is_empty();
        self.close_popup(cx);
        if idle {
            return;
        }
        if let Some(staged) = self.staged(cx) {
            let Some(option) = staged.next_option().cloned() else {
                return;
            };
            let staged = staged.clone();
            let values = known_values(self.store.read(cx), &self.room, &option, &text);
            if !values.is_empty() {
                // An option that may be left out must not be filled by the Enter that runs.
                let preselect = option.required || !text.trim().is_empty();
                self.show_popup(SlashPopup::values(values, preselect), window, cx);
            } else if option.autocomplete {
                self.ask_app(staged, text.to_string(), cx);
            }
            return;
        }
        let editing = self.state(cx).is_none_or(|room| room.edit.is_some());
        let Some(query) = command_query(&text, caret).filter(|_| !selecting && !editing) else {
            return;
        };
        let room = self.room.clone();
        let commands = self.store.update(cx, |store, cx| store.commands(&room, cx));
        if let Some(commands) = commands {
            let dm = self.state(cx).is_some_and(|r| r.channel.kind.is_dm());
            self.show_popup(SlashPopup::new(commands, dm, query), window, cx);
        }
    }

    fn ask_app(&mut self, staged: StagedCommand, query: String, cx: &mut Context<Self>) {
        self.commands.asking = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(REST).await;
            let _ = this.update(cx, |this, cx| {
                let room = this.room.clone();
                this.commands.asked = this.store.update(cx, |store, cx| {
                    store.autocomplete_command(&room, staged, query, cx)
                });
            });
        }));
    }

    /// Commands arrived, or an app answered.
    pub(super) fn command_news(
        &mut self,
        event: &StoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            StoreEvent::CommandsReady if !self.filling_command() => {
                self.update_commands(window, cx);
            }
            StoreEvent::CommandChoices => {
                let Some((nonce, choices)) = &self.store.read(cx).live().commands.choices else {
                    return;
                };
                if self.commands.asked.as_ref() != Some(nonce) {
                    return;
                }
                let values = choices
                    .iter()
                    .map(|choice| SlashCandidate::value(&choice.name, "", &choice.value))
                    .collect();
                let typed = !self.input.read(cx).value().trim().is_empty();
                let required = self
                    .staged(cx)
                    .and_then(StagedCommand::next_option)
                    .is_some_and(|option| option.required);
                self.show_popup(SlashPopup::values(values, typed || required), window, cx);
            }
            StoreEvent::CommandModal(room) if *room == self.room => {
                let form = self
                    .store
                    .update(cx, |store, _| store.live_mut().commands.modal.take());
                if let Some(form) = form {
                    self.open_command_modal(form, window, cx);
                }
            }
            StoreEvent::ModalSent { nonce, error }
                if self.commands.modal_nonce.as_ref() == Some(nonce) =>
            {
                self.commands.modal_nonce = None;
                match (error, &self.commands.modal) {
                    (Some(error), Some((dialog, _))) => {
                        dialog.update(cx, |dialog, cx| dialog.failed(error.clone(), cx));
                    }
                    _ => {
                        self.commands.modal = None;
                        self.focus(window, cx);
                    }
                }
                cx.notify();
            }
            _ => {}
        }
    }

    /// Opens the form an app answered with.
    pub fn open_command_modal(
        &mut self,
        modal: crate::tools::CommandModal,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let dialog = cx.new(|cx| CommandModalDialog::new(modal, window, cx));
        let answered = cx.subscribe_in(&dialog, window, Self::command_event);
        dialog.update(cx, |dialog, cx| dialog.focus_first(window, cx));
        self.commands.modal = Some((dialog, answered));
        self.commands.modal_nonce = None;
        cx.notify();
    }

    fn clear_input(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.input
            .update(cx, |input, cx| input.set_value("", window, cx));
    }

    /// The box is empty for the next option; asks for it.
    fn next_step(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.notice = None;
        self.clear_input(window, cx);
        self.refresh_state(window, cx);
        self.refresh_suggestions(true, window, cx);
        cx.notify();
    }

    fn stage_command(
        &mut self,
        staged: &StagedCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let bar = cx.new(|_| CommandOptionBar::new(staged.clone()));
        let pressed = cx.subscribe_in(&bar, window, Self::command_event);
        self.commands.bar = Some((bar, pressed));
        // The `/name` that was typed is not a message.
        self.save_draft(String::new(), cx);
        self.next_step(window, cx);
        self.focus(window, cx);
    }

    /// Puts an unfinished command away. Returns whether there was one.
    pub(super) fn drop_command(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        self.close_popup(cx);
        if self.commands.bar.take().is_none() {
            return false;
        }
        let draft = self.state(cx).map(|r| r.draft.clone()).unwrap_or_default();
        self.input
            .update(cx, |input, cx| input.set_value(draft, window, cx));
        self.refresh_state(window, cx);
        cx.notify();
        true
    }

    /// Sets the option that is asked for. A name typed for a person, role or channel is
    /// looked up first.
    fn accept_value(
        &mut self,
        value: &str,
        label: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some((bar, _)) = &self.commands.bar else {
            return false;
        };
        let bar = bar.clone();
        let Some(option) = bar.read(cx).staged().next_option().cloned() else {
            return false;
        };
        let named = (label.is_none()).then(|| {
            let typed = value.trim().trim_start_matches(['@', '#']).to_lowercase();
            known_values(self.store.read(cx), &self.room, &option, value)
                .into_iter()
                .find(|known| {
                    known.label.trim_start_matches(['@', '#']).to_lowercase() == typed
                        || known.description.trim_start_matches('@').to_lowercase() == typed
                            && option.kind != CommandOptionType::Channel
                })
        });
        let (value, label) = match named.flatten() {
            Some(known) => (known.value.unwrap_or_default(), Some(known.label)),
            None => (value.to_owned(), label),
        };
        let accepted = bar.update(cx, |bar, cx| bar.accept(&option.name, &value, label, cx));
        if accepted {
            self.next_step(window, cx);
        }
        accepted
    }

    /// Enter or Send while a command is filled in.
    pub(super) fn commit_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.pick_selected(cx) {
            return;
        }
        let text = self.input.read(cx).value().trim().to_owned();
        let asks = self
            .staged(cx)
            .and_then(StagedCommand::next_option)
            .is_some();
        if asks && !text.is_empty() {
            self.accept_value(&text, None, window, cx);
        } else {
            self.run_command(window, cx);
        }
    }

    /// Takes the highlighted row of the list.
    pub(super) fn pick_selected(&mut self, cx: &mut Context<Self>) -> bool {
        let Some((popup, _)) = &self.commands.popup else {
            return false;
        };
        popup.clone().update(cx, |popup, cx| {
            popup.selected().is_some_and(|index| popup.pick(index, cx))
        })
    }

    /// Up or Down in the list.
    pub(super) fn step_popup(&mut self, forward: bool, cx: &mut Context<Self>) -> bool {
        let Some((popup, _)) = &self.commands.popup else {
            return false;
        };
        popup.update(cx, |popup, cx| popup.move_selection(forward, cx));
        true
    }

    /// Tab: takes the highlighted row, or what was typed, or leaves the option out.
    pub(super) fn tab_command(&mut self, window: &mut Window, cx: &mut Context<Self>) -> bool {
        if self.pick_selected(cx) {
            return true;
        }
        let Some((bar, _)) = &self.commands.bar else {
            return false;
        };
        let text = self.input.read(cx).value().trim().to_owned();
        if !text.is_empty() {
            self.accept_value(&text, None, window, cx);
        } else if bar.clone().update(cx, |bar, cx| bar.skip(cx)) {
            self.next_step(window, cx);
        }
        true
    }

    /// Runs the command, taking what is still in the box as the current option.
    fn run_command(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let text = self.input.read(cx).value().trim().to_owned();
        let asks = self
            .staged(cx)
            .and_then(StagedCommand::next_option)
            .is_some();
        if asks && !text.is_empty() && !self.accept_value(&text, None, window, cx) {
            return;
        }
        let Some((bar, _)) = &self.commands.bar else {
            return;
        };
        let staged = bar.read(cx).staged().clone();
        if !staged.ready_to_run() {
            let missing = staged.next_option().map(|option| option.name.clone());
            let text = format!("{} is required.", missing.unwrap_or_default());
            bar.clone().update(cx, |bar, cx| bar.fail(text, cx));
            return;
        }
        self.drop_command(window, cx);
        self.focus(window, cx);
        let room = self.room.clone();
        self.store
            .update(cx, |store, cx| store.run_command(&room, staged, cx));
    }

    pub(super) fn command_bar(&self) -> Option<Entity<CommandOptionBar>> {
        self.commands.bar.as_ref().map(|(bar, _)| bar.clone())
    }

    /// The list, above the whole composer.
    pub(super) fn command_popover(&self) -> Option<AnyElement> {
        let (popup, _) = self.commands.popup.as_ref()?;
        Some(
            deferred(
                div()
                    .absolute()
                    .bottom_full()
                    .left(px(10.))
                    .pb(px(4.))
                    .child(popup.clone()),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    /// The form, over the window.
    pub(super) fn command_dialog(&self, window: &Window, cx: &gpui::App) -> Option<AnyElement> {
        let (dialog, _) = self.commands.modal.as_ref()?;
        let viewport = window.viewport_size();
        Some(
            deferred(
                anchored().position(point(px(0.), px(0.))).child(
                    div()
                        .id("command-modal-scrim")
                        .occlude()
                        .flex()
                        .items_center()
                        .justify_center()
                        .w(viewport.width)
                        .h(viewport.height)
                        .text_color(theme(cx).colors.ink)
                        .bg(gpui::black().opacity(0.4))
                        .child(dialog.clone()),
                ),
            )
            .with_priority(1)
            .into_any_element(),
        )
    }

    #[cfg(test)]
    pub(crate) fn slash_popup(&self) -> Option<&Entity<SlashPopup>> {
        self.commands.popup.as_ref().map(|(popup, _)| popup)
    }

    #[cfg(test)]
    pub(crate) fn command_form(&self) -> Option<&Entity<CommandModalDialog>> {
        self.commands.modal.as_ref().map(|(dialog, _)| dialog)
    }
}
