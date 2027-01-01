//! Slash command (`/`) completion popup, typed option bar, and interaction modal dialog.

use crate::{
    icons::{glyph, symbol},
    theme::theme,
    ui::{Button, TabBackward, TabForward, text_area, text_field},
};
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, MouseButton, ParentElement as _, Render,
    Role, ScrollHandle, SharedString, StatefulInteractiveElement as _, Styled as _, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputState, TextareaState};
use std::sync::Arc;

/// Discord application command option types.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandOptionType {
    SubCommand = 1,
    SubCommandGroup = 2,
    String = 3,
    Integer = 4,
    Boolean = 5,
    User = 6,
    Channel = 7,
    Role = 8,
    Mentionable = 9,
    Number = 10,
    Attachment = 11,
}

impl CommandOptionType {
    /// Kinds this client does not know are treated as attachments: shown, but not fillable.
    pub fn from_code(code: i64) -> Self {
        match code {
            1 => Self::SubCommand,
            2 => Self::SubCommandGroup,
            3 => Self::String,
            4 => Self::Integer,
            5 => Self::Boolean,
            6 => Self::User,
            7 => Self::Channel,
            8 => Self::Role,
            9 => Self::Mentionable,
            10 => Self::Number,
            _ => Self::Attachment,
        }
    }

    pub fn is_sub(self) -> bool {
        matches!(self, Self::SubCommand | Self::SubCommandGroup)
    }

    pub fn kind_label(self) -> &'static str {
        match self {
            Self::SubCommand => "Subcommand",
            Self::SubCommandGroup => "Group",
            Self::String => "Text",
            Self::Integer => "Integer",
            Self::Boolean => "True / false",
            Self::User => "User",
            Self::Channel => "Channel",
            Self::Role => "Role",
            Self::Mentionable => "User or role",
            Self::Number => "Number",
            Self::Attachment => "Attachment",
        }
    }

    pub fn pill_tag(self) -> &'static str {
        match self {
            Self::SubCommand => "sub",
            Self::SubCommandGroup => "group",
            Self::String => "string",
            Self::Integer => "int",
            Self::Boolean => "bool",
            Self::User => "user",
            Self::Channel => "channel",
            Self::Role => "role",
            Self::Mentionable => "mention",
            Self::Number => "number",
            Self::Attachment => "attachment",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CommandChoice {
    pub name: String,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct CommandOption {
    pub kind: CommandOptionType,
    pub name: String,
    pub description: String,
    pub required: bool,
    pub choices: Vec<CommandChoice>,
    pub sub: Vec<CommandOption>,
    pub autocomplete: bool,
    pub min_value: Option<f64>,
    pub max_value: Option<f64>,
    pub min_length: Option<usize>,
    pub max_length: Option<usize>,
}

impl CommandOption {
    pub fn simple(
        kind: CommandOptionType,
        name: impl Into<String>,
        description: impl Into<String>,
        required: bool,
    ) -> Self {
        Self {
            kind,
            name: name.into(),
            description: description.into(),
            required,
            choices: Vec::new(),
            sub: Vec::new(),
            autocomplete: false,
            min_value: None,
            max_value: None,
            min_length: None,
            max_length: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct AppCommand {
    pub id: String,
    pub app_id: String,
    pub app_name: String,
    pub is_server: bool,
    pub name: String,
    pub description: String,
    pub version: String,
    pub options: Vec<CommandOption>,
    /// Discord interaction context ids (0 guild, 1 bot DM, 2 private channel).
    pub contexts: Vec<i32>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommandOptionValue {
    String(String),
    Integer(i64),
    Number(f64),
    Boolean(bool),
    User(String),
    Channel(String),
    Role(String),
    Mentionable(String),
    Attachment(String),
}

impl CommandOptionValue {
    pub fn display(&self) -> String {
        match self {
            Self::String(s) => s.clone(),
            Self::Integer(n) => n.to_string(),
            Self::Number(n) => n.to_string(),
            Self::Boolean(b) => b.to_string(),
            Self::User(id) => format!("<@{id}>"),
            Self::Channel(id) => format!("<#{id}>"),
            Self::Role(id) => format!("<@&{id}>"),
            Self::Mentionable(id) => format!("<@{id}>"),
            Self::Attachment(name) => name.clone(),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SlashCandidate {
    pub label: String,
    pub description: String,
    pub source: String,
    pub command: usize,
    pub path: Vec<usize>,
    /// Set for a value of the option being filled in, rather than a command.
    pub value: Option<String>,
}

impl SlashCandidate {
    pub fn value(
        label: impl Into<String>,
        detail: impl Into<String>,
        value: impl Into<String>,
    ) -> Self {
        Self {
            label: label.into(),
            description: detail.into(),
            source: String::new(),
            command: 0,
            path: Vec::new(),
            value: Some(value.into()),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct StagedCommand {
    pub command: AppCommand,
    pub path: Vec<CommandOption>,
    pub values: Vec<(String, CommandOptionValue)>,
    pub skipped: Vec<String>,
    /// What to show for a value that is only an id, by option name.
    pub labels: Vec<(String, String)>,
}

impl StagedCommand {
    pub fn new(command: AppCommand, path: Vec<CommandOption>) -> Self {
        Self {
            command,
            path,
            values: Vec::new(),
            skipped: Vec::new(),
            labels: Vec::new(),
        }
    }

    /// What stands in the message box while this command is filled in.
    pub fn placeholder(&self) -> String {
        let title = self.title();
        let Some(next) = self.next_option() else {
            return format!("{title}   ·   press Enter to run");
        };
        let hint = if !next.choices.is_empty() {
            format!("choose {}", next.name)
        } else if next.autocomplete {
            format!("{} (autocomplete)", next.name)
        } else {
            format!("{} {}", next.kind.kind_label().to_lowercase(), next.name)
        };
        if next.required {
            format!("{title}   ·   {hint} (required)")
        } else if self.ready_to_run() {
            format!("{title}   ·   {hint} (optional · Tab to skip, Enter to run)")
        } else {
            format!("{title}   ·   {hint} (optional)")
        }
    }

    pub fn value_label(&self, name: &str) -> Option<String> {
        self.labels
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, label)| label.clone())
            .or_else(|| self.value_of(name).map(CommandOptionValue::display))
    }

    pub fn leaf_options(&self) -> &[CommandOption] {
        self.path
            .last()
            .map_or(self.command.options.as_slice(), |opt| opt.sub.as_slice())
    }

    pub fn value_options(&self) -> Vec<&CommandOption> {
        self.leaf_options()
            .iter()
            .filter(|o| !o.kind.is_sub())
            .collect()
    }

    pub fn title(&self) -> String {
        if self.path.is_empty() {
            format!("/{}", self.command.name)
        } else {
            let mut parts = vec![self.command.name.as_str()];
            parts.extend(self.path.iter().map(|p| p.name.as_str()));
            format!("/{}", parts.join(" "))
        }
    }

    pub fn value_of(&self, name: &str) -> Option<&CommandOptionValue> {
        self.values.iter().find(|(n, _)| n == name).map(|(_, v)| v)
    }

    pub fn next_option(&self) -> Option<&CommandOption> {
        let opts = self.value_options();
        opts.iter()
            .copied()
            .find(|o| o.required && self.value_of(&o.name).is_none())
            .or_else(|| {
                opts.into_iter().find(|o| {
                    o.kind != CommandOptionType::Attachment
                        && self.value_of(&o.name).is_none()
                        && !self.skipped.contains(&o.name)
                })
            })
    }

    pub fn ready_to_run(&self) -> bool {
        self.value_options()
            .iter()
            .all(|o| !o.required || self.value_of(&o.name).is_some())
    }

    /// Validates and sets one option value.
    pub fn set_option_raw(
        &mut self,
        option_name: &str,
        raw: &str,
    ) -> Result<CommandOptionValue, String> {
        let option = self
            .value_options()
            .into_iter()
            .find(|o| o.name == option_name)
            .cloned()
            .ok_or_else(|| format!("Unknown option {option_name}."))?;
        let parsed = validate_option_value(&option, raw)?;
        self.values.retain(|(n, _)| n != option_name);
        self.skipped.retain(|n| n != option_name);
        self.labels.retain(|(n, _)| n != option_name);
        self.values.push((option_name.to_owned(), parsed.clone()));
        Ok(parsed)
    }
}

fn digits_id(value: &str) -> Option<&str> {
    (!value.is_empty() && value.len() <= 20 && value.bytes().all(|b| b.is_ascii_digit()))
        .then_some(value)
}

fn resolve_mention_id(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if let Some(id) = digits_id(trimmed) {
        return Some(id.to_owned());
    }
    if let Some(inner) = trimmed
        .strip_prefix("<@&")
        .and_then(|s| s.strip_suffix('>'))
    {
        return digits_id(inner).map(str::to_owned);
    }
    if let Some(inner) = trimmed.strip_prefix("<@").and_then(|s| s.strip_suffix('>')) {
        return digits_id(inner.trim_start_matches('!')).map(str::to_owned);
    }
    if let Some(inner) = trimmed.strip_prefix("<#").and_then(|s| s.strip_suffix('>')) {
        return digits_id(inner).map(str::to_owned);
    }
    None
}

/// Validates raw user input against a command option's type, bounds, and choices.
pub fn validate_option_value(
    option: &CommandOption,
    raw: &str,
) -> Result<CommandOptionValue, String> {
    let mut text = raw.trim();
    if let Some(choice) = option
        .choices
        .iter()
        .find(|c| c.value == text || c.name.to_lowercase() == text.to_lowercase())
    {
        text = &choice.value;
    } else if !option.choices.is_empty() {
        return Err(format!("Choose a value for {}.", option.name));
    }
    match option.kind {
        CommandOptionType::String => {
            if let Some(min) = option.min_length
                && text.chars().count() < min
            {
                return Err(format!("{} needs at least {min} characters.", option.name));
            }
            if let Some(max) = option.max_length
                && text.chars().count() > max
            {
                return Err(format!(
                    "{} must be {max} characters or fewer.",
                    option.name
                ));
            }
            Ok(CommandOptionValue::String(text.to_owned()))
        }
        CommandOptionType::Integer => {
            let integer = text
                .parse::<i64>()
                .map_err(|_| format!("{} must be a whole number.", option.name))?;
            if option.min_value.is_some_and(|min| (integer as f64) < min)
                || option.max_value.is_some_and(|max| (integer as f64) > max)
            {
                return Err(format!("{} is out of range.", option.name));
            }
            Ok(CommandOptionValue::Integer(integer))
        }
        CommandOptionType::Number => {
            let number = text
                .parse::<f64>()
                .map_err(|_| format!("{} must be a number.", option.name))?;
            if !number.is_finite()
                || option.min_value.is_some_and(|min| number < min)
                || option.max_value.is_some_and(|max| number > max)
            {
                return Err(format!("{} is out of range.", option.name));
            }
            Ok(CommandOptionValue::Number(number))
        }
        CommandOptionType::Boolean => {
            let flag = text
                .to_ascii_lowercase()
                .parse::<bool>()
                .map_err(|_| format!("{} must be true or false.", option.name))?;
            Ok(CommandOptionValue::Boolean(flag))
        }
        CommandOptionType::User => resolve_mention_id(text)
            .map(CommandOptionValue::User)
            .ok_or_else(|| format!("Choose a valid user for {}.", option.name)),
        CommandOptionType::Channel => resolve_mention_id(text)
            .map(CommandOptionValue::Channel)
            .ok_or_else(|| format!("Choose a valid channel for {}.", option.name)),
        CommandOptionType::Role => resolve_mention_id(text)
            .map(CommandOptionValue::Role)
            .ok_or_else(|| format!("Choose a valid role for {}.", option.name)),
        CommandOptionType::Mentionable => resolve_mention_id(text)
            .map(CommandOptionValue::Mentionable)
            .ok_or_else(|| format!("Choose a valid user or role for {}.", option.name)),
        CommandOptionType::Attachment => {
            Err("Command attachments aren’t supported yet.".to_owned())
        }
        CommandOptionType::SubCommand | CommandOptionType::SubCommandGroup => {
            Err(format!("{} doesn’t take a value.", option.name))
        }
    }
}

/// Builds up to 8 slash command completions.
pub fn build_command_candidates(
    commands: &[AppCommand],
    query: &str,
    is_dm: bool,
) -> Vec<SlashCandidate> {
    let query = query.trim_start_matches('/').trim();
    let needle = query.to_lowercase();
    let mut out = Vec::new();
    for (ci, cmd) in commands.iter().enumerate() {
        if !cmd.contexts.is_empty()
            && !cmd.contexts.contains(&(if is_dm { 1 } else { 0 }))
            && !(is_dm && cmd.contexts.contains(&2))
        {
            continue;
        }
        let source = if cmd.app_name.is_empty() {
            if cmd.is_server { "Server" } else { "App" }
        } else {
            cmd.app_name.as_str()
        };
        let has_subs = cmd.options.iter().any(|o| o.kind.is_sub());
        let mut push = |label: String, description: &str, path: Vec<usize>| {
            if !needle.is_empty() && !label.to_lowercase().contains(&needle) {
                return;
            }
            out.push(SlashCandidate {
                label,
                description: description.to_owned(),
                source: source.to_owned(),
                command: ci,
                path,
                value: None,
            });
        };
        if !has_subs {
            push(cmd.name.clone(), &cmd.description, Vec::new());
        }
        for (oi, opt) in cmd.options.iter().enumerate() {
            match opt.kind {
                CommandOptionType::SubCommand => {
                    push(
                        format!("{} {}", cmd.name, opt.name),
                        &opt.description,
                        vec![oi],
                    );
                }
                CommandOptionType::SubCommandGroup => {
                    for (si, sub) in opt.sub.iter().enumerate() {
                        if sub.kind == CommandOptionType::SubCommand {
                            push(
                                format!("{} {} {}", cmd.name, opt.name, sub.name),
                                &sub.description,
                                vec![oi, si],
                            );
                        }
                    }
                }
                _ => {}
            }
        }
    }
    out.sort_by(|a, b| {
        let a_pre = a.label.to_lowercase().starts_with(&needle);
        let b_pre = b.label.to_lowercase().starts_with(&needle);
        b_pre
            .cmp(&a_pre)
            .then_with(|| a.label.to_lowercase().cmp(&b.label.to_lowercase()))
    });
    out.truncate(8);
    out
}

#[derive(Clone, Debug, PartialEq)]
pub enum CommandEvent {
    PickCommand(Box<StagedCommand>),
    /// A value for the option being filled in, and its name.
    PickValue {
        value: String,
        label: String,
    },
    Run,
    Cancel,
    SubmitModal {
        modal: Box<CommandModal>,
        values: Vec<ModalFieldValue>,
    },
    CancelModal,
}

/// The list above the message box: commands after a `/`, or values for the option being
/// filled in. It never takes focus; the composer passes it the keys.
pub struct SlashPopup {
    commands: Arc<[AppCommand]>,
    candidates: Vec<SlashCandidate>,
    /// `None` until an arrow key is pressed if the option may be left out.
    selected: Option<usize>,
    scroll: ScrollHandle,
}

impl EventEmitter<CommandEvent> for SlashPopup {}

impl SlashPopup {
    pub fn new(commands: impl Into<Arc<[AppCommand]>>, is_dm: bool, query: &str) -> Self {
        let commands = commands.into();
        Self {
            candidates: build_command_candidates(&commands, query, is_dm),
            commands,
            selected: Some(0),
            scroll: ScrollHandle::new(),
        }
    }

    /// Values for an option. With `preselect` off, Enter picks nothing until an arrow key
    /// has been pressed.
    pub fn values(candidates: Vec<SlashCandidate>, preselect: bool) -> Self {
        Self {
            commands: Arc::new([]),
            candidates,
            selected: preselect.then_some(0),
            scroll: ScrollHandle::new(),
        }
    }

    pub fn candidates(&self) -> &[SlashCandidate] {
        &self.candidates
    }

    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    pub fn move_selection(&mut self, forward: bool, cx: &mut Context<Self>) {
        let count = self.candidates.len();
        if count == 0 {
            return;
        }
        let next = match (self.selected, forward) {
            (None, true) => 0,
            (None, false) => count - 1,
            (Some(at), true) => (at + 1) % count,
            (Some(at), false) => (at + count - 1) % count,
        };
        self.selected = Some(next);
        self.scroll.scroll_to_item(next);
        cx.notify();
    }

    /// Reports the choice at `index`. Returns whether there is one.
    pub fn pick(&mut self, index: usize, cx: &mut Context<Self>) -> bool {
        let Some(candidate) = self.candidates.get(index) else {
            return false;
        };
        if let Some(value) = &candidate.value {
            cx.emit(CommandEvent::PickValue {
                value: value.clone(),
                label: candidate.label.clone(),
            });
            return true;
        }
        let Some(command) = self.commands.get(candidate.command) else {
            return false;
        };
        let mut path = Vec::new();
        let mut options = &command.options;
        for &at in &candidate.path {
            let Some(option) = options.get(at) else {
                return false;
            };
            path.push(option.clone());
            options = &option.sub;
        }
        cx.emit(CommandEvent::PickCommand(Box::new(StagedCommand::new(
            command.clone(),
            path,
        ))));
        true
    }
}

impl Render for SlashPopup {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let rows: Vec<_> = self
            .candidates
            .iter()
            .enumerate()
            .map(|(i, cand)| {
                let active = self.selected == Some(i);
                let title = if cand.value.is_some() {
                    cand.label.clone()
                } else {
                    format!("/{}", cand.label)
                };
                div()
                    .id(("slash-cand", i))
                    .role(Role::ListBoxOption)
                    .aria_label(format!("{title} {}", cand.description))
                    .aria_selected(active)
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .px(px(8.))
                    .py(px(5.))
                    .rounded(px(3.))
                    .bg(if active {
                        c.selection
                    } else {
                        gpui::Hsla::transparent_black()
                    })
                    .hover(move |style| style.bg(if active { c.selection } else { c.hover }))
                    // Keeps the caret and focus in the message box.
                    .on_mouse_down(MouseButton::Left, |_, window, cx| {
                        window.prevent_default();
                        cx.stop_propagation();
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.pick(i, cx);
                    }))
                    .child(
                        div()
                            .flex_none()
                            .max_w(px(230.))
                            .truncate()
                            .text_size(px(12.))
                            .font_weight(if active {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(if active { c.accent } else { c.ink })
                            .child(title),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .text_color(c.faint)
                            .child(cand.description.clone()),
                    )
                    .when(!cand.source.is_empty(), |row| {
                        row.child(
                            div()
                                .flex_none()
                                .max_w(px(110.))
                                .truncate()
                                .px(px(5.))
                                .py(px(1.))
                                .rounded(px(2.))
                                .bg(c.base)
                                .border_1()
                                .border_color(c.line)
                                .text_size(px(10.))
                                .text_color(c.faint)
                                .child(cand.source.clone()),
                        )
                    })
            })
            .collect();

        div()
            .id("slash-popup")
            .role(Role::ListBox)
            .aria_label(if self.commands.is_empty() {
                "Option values"
            } else {
                "Slash commands"
            })
            .occlude()
            .w(px(400.))
            .max_h(px(250.))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .p(px(4.))
            .bg(c.bar)
            .border_1()
            .border_color(c.line)
            .rounded(px(6.))
            .shadow_lg()
            .font_family(theme.fonts.ui.clone())
            .line_height(px(16.))
            .text_color(c.ink)
            .flex()
            .flex_col()
            .children(rows)
    }
}

/// Option pill bar shown above the composer while staging a slash command.
pub struct CommandOptionBar {
    staged: StagedCommand,
    error: Option<SharedString>,
}

impl EventEmitter<CommandEvent> for CommandOptionBar {}

impl CommandOptionBar {
    pub fn new(staged: StagedCommand) -> Self {
        Self {
            staged,
            error: None,
        }
    }

    pub fn staged(&self) -> &StagedCommand {
        &self.staged
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn fail(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.error = Some(error.into());
        cx.notify();
    }

    /// Leaves out the option that is asked for now, if it may be.
    pub fn skip(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(next) = self.staged.next_option() else {
            return false;
        };
        let name = next.name.clone();
        if next.required {
            self.fail(format!("{name} is required."), cx);
            return false;
        }
        self.staged.skipped.push(name);
        self.error = None;
        cx.notify();
        true
    }

    /// Sets an option and what to show for it.
    pub fn accept(
        &mut self,
        name: &str,
        value: &str,
        label: Option<String>,
        cx: &mut Context<Self>,
    ) -> bool {
        if self.set_option_raw(name, value, cx).is_err() {
            return false;
        }
        if let Some(label) = label {
            self.staged.labels.push((name.to_owned(), label));
        }
        true
    }

    pub fn set_option_raw(
        &mut self,
        name: &str,
        raw: &str,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        match self.staged.set_option_raw(name, raw) {
            Ok(_) => {
                self.error = None;
                cx.notify();
                Ok(())
            }
            Err(err) => {
                self.error = Some(err.clone().into());
                cx.notify();
                Err(err)
            }
        }
    }
}

impl Render for CommandOptionBar {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let next_name = self.staged.next_option().map(|o| o.name.clone());
        let ready = self.staged.ready_to_run();
        let pills = self.staged.value_options().into_iter().map(|opt| {
            let is_next = next_name.as_deref() == Some(opt.name.as_str());
            let value = self.staged.value_label(&opt.name);
            let tag = if !opt.choices.is_empty() {
                "choices"
            } else if opt.autocomplete {
                "autocomplete"
            } else {
                opt.kind.pill_tag()
            };
            div()
                .flex()
                .flex_none()
                .items_center()
                .gap(px(4.))
                .px(px(6.))
                .py(px(2.))
                .rounded(px(3.))
                .bg(if is_next { c.selection } else { c.base })
                .border_1()
                .border_color(if is_next { c.accent } else { c.line })
                .text_size(px(11.))
                .child(
                    div()
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(if is_next { c.accent } else { c.ink })
                        .child(if opt.required {
                            format!("{}*", opt.name)
                        } else {
                            opt.name.clone()
                        }),
                )
                .child(
                    div()
                        .text_size(px(10.))
                        .text_color(c.faint)
                        .child(match value {
                            Some(value) => format!("= {value}"),
                            None => tag.to_owned(),
                        }),
                )
        });

        div()
            .id("command-option-bar")
            .role(Role::Toolbar)
            .aria_label("Command options")
            .flex()
            .flex_col()
            .gap(px(4.))
            .p(px(8.))
            .bg(c.bar)
            .border_1()
            .border_color(c.line)
            .rounded(px(4.))
            .font_family(theme.fonts.ui.clone())
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(5.))
                    .child(
                        div()
                            .flex_none()
                            .px(px(7.))
                            .py(px(2.))
                            .rounded(px(3.))
                            .bg(theme.accent_colors().accent)
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(theme.on_fill())
                            .child(self.staged.title()),
                    )
                    .children(pills)
                    .child(div().flex_1())
                    .child(
                        Button::new("cmd-run", "Run")
                            .primary()
                            .height(px(24.))
                            .text_size(px(11.))
                            .padding_x(px(10.))
                            .disabled(!ready)
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(CommandEvent::Run);
                            })),
                    )
                    .child(
                        Button::glyph("cmd-cancel", glyph::CANCEL, "Cancel command")
                            .width(px(24.))
                            .height(px(24.))
                            .glyph_size(px(10.))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(CommandEvent::Cancel);
                            })),
                    ),
            )
            .when_some(self.error.clone(), |col, err| {
                col.child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(4.))
                        .text_size(px(11.))
                        .text_color(c.danger)
                        .child(symbol(glyph::INFO, px(11.), cx).text_color(c.danger))
                        .child(err),
                )
            })
    }
}

// ---------------------------------------------------------------------------
// Interaction Modal Dialog
// ---------------------------------------------------------------------------

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ModalField {
    pub custom_id: String,
    pub label: String,
    pub description: String,
    pub placeholder: String,
    pub value: String,
    /// `true` for paragraph (style 2), `false` for short single-line input (style 1).
    pub multiline: bool,
    pub required: bool,
    pub min_length: usize,
    pub max_length: usize,
    /// It sat in a label (type 18) rather than a row, and is answered in one.
    pub labelled: bool,
}

/// A form an app asked for, and where its answer goes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CommandModal {
    pub id: String,
    pub application_id: String,
    pub channel_id: String,
    pub guild_id: Option<String>,
    pub custom_id: String,
    pub title: String,
    /// Plain text shown above the fields.
    pub notes: Vec<String>,
    pub fields: Vec<ModalField>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModalFieldValue {
    pub custom_id: String,
    pub value: String,
}

pub fn validate_modal_field(field: &ModalField, value: &str) -> Option<String> {
    let name = if field.label.is_empty() {
        "Field"
    } else {
        field.label.as_str()
    };
    let len = value.chars().count();
    if field.required && value.trim().is_empty() {
        Some(format!("{name} is required."))
    } else if len > 0 && len < field.min_length {
        Some(format!(
            "{name} must be at least {} characters.",
            field.min_length
        ))
    } else if field.max_length > 0 && len > field.max_length {
        Some(format!(
            "{name} must be {} characters or fewer.",
            field.max_length
        ))
    } else {
        None
    }
}

enum ModalInput {
    Single(Entity<InputState>),
    Multi(Entity<TextareaState>),
}

/// Interaction modal form dialog.
pub struct CommandModalDialog {
    modal: CommandModal,
    inputs: Vec<ModalInput>,
    error: Option<SharedString>,
    /// Submitted, and not answered yet.
    sending: bool,
    focus: FocusHandle,
}

impl EventEmitter<CommandEvent> for CommandModalDialog {}

impl Focusable for CommandModalDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CommandModalDialog {
    pub fn new(modal: CommandModal, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let inputs = modal
            .fields
            .iter()
            .map(|field| {
                if field.multiline {
                    let placeholder = field.placeholder.clone();
                    let initial = field.value.clone();
                    ModalInput::Multi(cx.new(|cx| {
                        let mut ta = TextareaState::new(window, cx).placeholder(placeholder);
                        if !initial.is_empty() {
                            ta.set_value(initial, window, cx);
                        }
                        ta
                    }))
                } else {
                    let placeholder = field.placeholder.clone();
                    let initial = field.value.clone();
                    ModalInput::Single(cx.new(|cx| {
                        let mut inp = InputState::new(window, cx).placeholder(placeholder);
                        if !initial.is_empty() {
                            inp.set_value(initial, window, cx);
                        }
                        inp
                    }))
                }
            })
            .collect();
        Self {
            modal,
            inputs,
            error: None,
            sending: false,
            focus: cx.focus_handle(),
        }
    }

    /// Puts the caret in the first field.
    pub fn focus_first(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus_field(0, window, cx);
    }

    fn focus_field(&self, index: usize, window: &mut Window, cx: &mut Context<Self>) {
        let handle = match self.inputs.get(index) {
            Some(ModalInput::Single(input)) => input.read(cx).focus_handle(cx),
            Some(ModalInput::Multi(input)) => input.read(cx).focus_handle(cx),
            None => self.focus.clone(),
        };
        window.focus(&handle, cx);
    }

    /// The form was not sent; it can be tried again.
    pub fn failed(&mut self, error: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.sending = false;
        self.error = Some(error.into());
        cx.notify();
    }

    /// Tab and Shift+Tab stay inside the form.
    fn trap(&mut self, forward: bool, window: &mut Window, cx: &mut Context<Self>) {
        for _ in 0..512 {
            if forward {
                window.focus_next(cx);
            } else {
                window.focus_prev(cx);
            }
            if self.focus.contains_focused(window, cx) && !self.focus.is_focused(window) {
                return;
            }
        }
        window.focus(&self.focus, cx);
    }

    pub fn set_field(
        &mut self,
        index: usize,
        value: impl Into<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let v = value.into();
        match self.inputs.get(index) {
            Some(ModalInput::Single(inp)) => inp.update(cx, |s, cx| s.set_value(v, window, cx)),
            Some(ModalInput::Multi(ta)) => ta.update(cx, |s, cx| s.set_value(v, window, cx)),
            None => {}
        }
        cx.notify();
    }

    pub fn error(&self) -> Option<&str> {
        self.error.as_deref()
    }

    pub fn submit(&mut self, cx: &mut Context<Self>) -> bool {
        if self.sending || self.modal.fields.is_empty() {
            return false;
        }
        let mut values = Vec::with_capacity(self.modal.fields.len());
        for (field, input) in self.modal.fields.iter().zip(&self.inputs) {
            let val = match input {
                ModalInput::Single(inp) => inp.read(cx).value().to_string(),
                ModalInput::Multi(ta) => ta.read(cx).value().to_string(),
            };
            if let Some(problem) = validate_modal_field(field, &val) {
                self.error = Some(problem.into());
                cx.notify();
                return false;
            }
            values.push(ModalFieldValue {
                custom_id: field.custom_id.clone(),
                value: val,
            });
        }
        self.error = None;
        self.sending = true;
        cx.notify();
        cx.emit(CommandEvent::SubmitModal {
            modal: Box::new(self.modal.clone()),
            values,
        });
        true
    }
}

impl Render for CommandModalDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let title = if self.modal.title.is_empty() {
            "App form".to_owned()
        } else {
            self.modal.title.clone()
        };
        let fields: Vec<_> = self
            .modal
            .fields
            .iter()
            .zip(&self.inputs)
            .enumerate()
            .map(|(idx, (field, input))| {
                let heading = if field.required {
                    format!("{} *", field.label)
                } else {
                    field.label.clone()
                };
                div()
                    .flex()
                    .flex_none()
                    .flex_col()
                    .gap(px(4.))
                    .when(!heading.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(px(12.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.ink)
                                .child(heading),
                        )
                    })
                    .when(!field.description.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(px(11.))
                                .text_color(c.faint)
                                .child(field.description.clone()),
                        )
                    })
                    .child(match input {
                        ModalInput::Single(inp) => {
                            text_field(inp, field.label.clone(), false, window, cx)
                                .into_any_element()
                        }
                        ModalInput::Multi(ta) => div()
                            .id(("modal-multi", idx))
                            .min_h(px(76.))
                            .max_h(px(140.))
                            .overflow_y_scroll()
                            .p(px(4.))
                            .bg(c.base)
                            .border_1()
                            .border_color(c.line)
                            .rounded(px(2.))
                            .child(text_area(ta, field.label.clone(), cx))
                            .into_any_element(),
                    })
            })
            .collect();

        div()
            .id("command-modal-dialog")
            .role(Role::Dialog)
            .aria_label(title.clone())
            .key_context("AaDialog")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &TabForward, window, cx| this.trap(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &TabBackward, window, cx| this.trap(false, window, cx)),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        cx.stop_propagation();
                        cx.emit(CommandEvent::CancelModal);
                    }
                    "enter" if event.keystroke.modifiers.control => {
                        cx.stop_propagation();
                        this.submit(cx);
                    }
                    _ => {}
                }
            }))
            .flex()
            .flex_col()
            .shadow_lg()
            .w(px(440.))
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .text_color(c.ink)
            .child(
                div()
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(10.))
                    .bg(c.bar)
                    .border_b_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .flex_1()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(title),
                    )
                    .child(
                        Button::glyph("modal-close", glyph::CANCEL, "Close")
                            .width(px(24.))
                            .height(px(24.))
                            .glyph_size(px(10.))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(CommandEvent::CancelModal);
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(10.))
                    .p(px(14.))
                    .child(
                        div()
                            .id("command-modal-fields")
                            .flex()
                            .flex_col()
                            .gap(px(10.))
                            .max_h(px(460.))
                            .overflow_y_scroll()
                            .children(self.modal.notes.iter().map(|note| {
                                div()
                                    .flex_none()
                                    .text_size(px(12.))
                                    .text_color(c.faint)
                                    .child(note.clone())
                            }))
                            .children(fields),
                    )
                    .when(self.modal.fields.is_empty(), |col| {
                        col.child(
                            div()
                                .text_size(px(12.))
                                .text_color(c.faint)
                                .child("This form has no supported text fields."),
                        )
                    })
                    .when_some(self.error.clone(), |col, err| {
                        col.child(div().text_size(px(12.)).text_color(c.danger).child(err))
                    })
                    .child(
                        div()
                            .flex()
                            .justify_end()
                            .gap(px(8.))
                            .pt(px(4.))
                            .child(
                                Button::new("modal-cancel", "Cancel")
                                    .width(px(82.))
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(CommandEvent::CancelModal);
                                    })),
                            )
                            .child(
                                Button::new("modal-submit", "Submit")
                                    .primary()
                                    .width(px(82.))
                                    .disabled(self.sending || self.modal.fields.is_empty())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.submit(cx);
                                    })),
                            ),
                    ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use std::{cell::RefCell, rc::Rc};

    fn sample_command() -> AppCommand {
        let mut count =
            CommandOption::simple(CommandOptionType::Integer, "count", "How many", true);
        count.min_value = Some(1.0);
        count.max_value = Some(10.0);
        let mut mode =
            CommandOption::simple(CommandOptionType::String, "mode", "Output mode", false);
        mode.choices = vec![
            CommandChoice {
                name: "Compact".into(),
                value: "compact".into(),
            },
            CommandChoice {
                name: "Verbose".into(),
                value: "verbose".into(),
            },
        ];
        AppCommand {
            id: "cmd-1".into(),
            app_id: "app-1".into(),
            app_name: "PixelBot".into(),
            is_server: true,
            name: "export".into(),
            description: "Export sprite sheet".into(),
            version: "1".into(),
            options: vec![
                count,
                mode,
                CommandOption::simple(CommandOptionType::Boolean, "grid", "Include grid", false),
                CommandOption::simple(CommandOptionType::User, "author", "Filter author", false),
            ],
            contexts: vec![0],
        }
    }

    #[test]
    fn option_validation_and_context_filtering() {
        let cmd = sample_command();
        assert_eq!(
            build_command_candidates(std::slice::from_ref(&cmd), "exp", false).len(),
            1
        );
        assert!(build_command_candidates(std::slice::from_ref(&cmd), "exp", true).is_empty());

        let mut staged = StagedCommand::new(cmd, Vec::new());
        assert!(!staged.ready_to_run());
        assert!(staged.set_option_raw("count", "0").is_err());
        assert!(staged.set_option_raw("count", "abc").is_err());
        assert_eq!(
            staged.set_option_raw("count", "5").unwrap(),
            CommandOptionValue::Integer(5)
        );
        assert!(staged.ready_to_run());
        assert!(staged.set_option_raw("mode", "invalid").is_err());
        assert_eq!(
            staged.set_option_raw("mode", "Compact").unwrap(),
            CommandOptionValue::String("compact".into())
        );
        assert_eq!(
            staged.set_option_raw("grid", "true").unwrap(),
            CommandOptionValue::Boolean(true)
        );
        assert_eq!(
            staged.set_option_raw("author", "<@!123456>").unwrap(),
            CommandOptionValue::User("123456".into())
        );
    }

    #[gpui::test]
    fn modal_validates_and_emits_submission(cx: &mut TestAppContext) {
        let modal = CommandModal {
            id: "mod-1".into(),
            custom_id: "bug_report".into(),
            title: "Submit bug report".into(),
            fields: vec![
                ModalField {
                    custom_id: "title".into(),
                    label: "Summary".into(),
                    description: "Short title".into(),
                    placeholder: "What broke?".into(),
                    value: "".into(),
                    multiline: false,
                    required: true,
                    min_length: 3,
                    max_length: 80,
                    labelled: false,
                },
                ModalField {
                    custom_id: "steps".into(),
                    label: "Steps".into(),
                    description: "".into(),
                    placeholder: "1. Open…".into(),
                    value: "".into(),
                    multiline: true,
                    required: false,
                    min_length: 0,
                    max_length: 500,
                    labelled: false,
                },
            ],
            ..CommandModal::default()
        };
        let sent = modal.clone();
        let events = Rc::new(RefCell::new(Vec::new()));
        let log = events.clone();
        let handle = cx.add_window(|window, cx| {
            crate::init(cx, crate::theme::Palette::Relay, false);
            CommandModalDialog::new(modal, window, cx)
        });
        handle
            .update(cx, |dlg, window, cx| {
                cx.subscribe(&cx.entity(), move |_, _, ev: &CommandEvent, _| {
                    log.borrow_mut().push(ev.clone());
                })
                .detach();
                assert!(!dlg.submit(cx));
                assert!(dlg.error().unwrap().contains("required"));
                dlg.set_field(0, "ab", window, cx);
                assert!(!dlg.submit(cx));
                assert!(dlg.error().unwrap().contains("at least 3"));
                dlg.set_field(0, "Crash on resize", window, cx);
                dlg.set_field(1, "Resize rapidly", window, cx);
                assert!(dlg.submit(cx));
                assert!(dlg.error().is_none());
            })
            .unwrap();
        assert_eq!(
            *events.borrow(),
            vec![CommandEvent::SubmitModal {
                modal: Box::new(sent),
                values: vec![
                    ModalFieldValue {
                        custom_id: "title".into(),
                        value: "Crash on resize".into(),
                    },
                    ModalFieldValue {
                        custom_id: "steps".into(),
                        value: "Resize rapidly".into(),
                    },
                ],
            }]
        );
    }
}
