//! Join / Create Server and Server Management dialogs.
//!
//! Includes a compact Edit Server Nickname dialog.

use super::StatusTone;
use crate::{
    theme::theme,
    ui::{Button, Dropdown, DropdownEvent, text_field},
};
use aaacord_types::Id;
use gpui::{
    App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};

/// Maximum server name length.
pub const MAX_SERVER_NAME_LEN: usize = 100;
/// Maximum invite link/code input length.
pub const MAX_INVITE_INPUT_LEN: usize = 300;
/// Maximum Discord per-server nickname length.
pub const MAX_NICKNAME_LEN: usize = 32;

const INVITE_TERMS: &str = "Anyone with this link can join for 24 hours. Unlimited uses.";

/// Extracts the invite code from a Discord invite URL or raw code string.
pub fn parse_invite_code(input: &str) -> Option<String> {
    let text = input.trim();
    if text.is_empty() || text.len() > MAX_INVITE_INPUT_LEN {
        return None;
    }
    let lower = text.to_ascii_lowercase();
    let is_link = text.contains("://")
        || lower.starts_with("discord.gg/")
        || lower.starts_with("www.discord.gg/")
        || lower.starts_with("discord.com/invite/")
        || lower.starts_with("discordapp.com/invite/")
        || lower.starts_with("ptb.discord.com/invite/")
        || lower.starts_with("canary.discord.com/invite/");

    let code = if is_link {
        let stripped = if let Some(rest) = lower.strip_prefix("https://") {
            &text[text.len() - rest.len()..]
        } else if let Some(rest) = lower.strip_prefix("http://") {
            &text[text.len() - rest.len()..]
        } else if text.contains("://") {
            return None;
        } else {
            text
        };
        let (host_port, path) = match stripped.split_once('/') {
            Some((h, p)) => (h, p),
            None => return None,
        };
        let host = host_port
            .split(':')
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let discord_host = matches!(
            host.as_str(),
            "discord.gg"
                | "www.discord.gg"
                | "discord.com"
                | "www.discord.com"
                | "discordapp.com"
                | "www.discordapp.com"
                | "ptb.discord.com"
                | "canary.discord.com"
        );
        if !discord_host {
            return None;
        }
        let path_no_query = path.split(['?', '#']).next().unwrap_or("");
        let parts: Vec<&str> = path_no_query
            .trim_matches('/')
            .split('/')
            .filter(|p| !p.is_empty())
            .collect();
        if host.ends_with("discord.gg") {
            *parts.first()?
        } else if parts.len() >= 2 && parts[0].eq_ignore_ascii_case("invite") {
            parts[1]
        } else {
            return None;
        }
    } else {
        text
    };

    if !(2..=64).contains(&code.len()) {
        return None;
    }
    if !code
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return None;
    }
    Some(code.to_string())
}

/// Validates a new server name (2–100 characters).
pub fn validate_server_name(input: &str) -> Result<String, &'static str> {
    let trimmed = input.trim();
    let count = trimmed.chars().count();
    if !(2..=MAX_SERVER_NAME_LEN).contains(&count) {
        return Err("Enter a server name (2–100 characters).");
    }
    Ok(trimmed.to_string())
}

/// Validates an optional server nickname. Empty clears the nickname (`Ok(None)`).
pub fn validate_nickname(input: &str) -> Result<Option<String>, &'static str> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Ok(None);
    }
    if trimmed.chars().count() > MAX_NICKNAME_LEN {
        return Err("Nickname must be 32 characters or fewer.");
    }
    Ok(Some(trimmed.to_string()))
}

fn format_count(n: u32) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Invite preview metadata.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InvitePreview {
    pub code: SharedString,
    pub guild_id: Id,
    pub guild_name: SharedString,
    pub channel_name: SharedString,
    pub inviter_name: SharedString,
    pub members: u32,
    pub online: u32,
    /// Pre-formatted expiry label, or empty for "Never expires".
    pub expires_label: SharedString,
}

impl InvitePreview {
    pub fn counts_label(&self) -> String {
        if self.members == 0 {
            return String::new();
        }
        let unit = if self.members == 1 {
            "member"
        } else {
            "members"
        };
        let mut s = format!("{} {unit}", format_count(self.members));
        if self.online > 0 {
            s.push_str(&format!("  ·  {} online", format_count(self.online)));
        }
        s
    }

    pub fn initial(&self) -> String {
        self.guild_name
            .chars()
            .next()
            .map(|c| c.to_uppercase().to_string())
            .unwrap_or_else(|| "?".into())
    }
}

/// View-model state for [`JoinServerDialog`].
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct JoinServerModel {
    pub preview: Option<InvitePreview>,
    pub status: SharedString,
    pub status_tone: StatusTone,
    pub busy: bool,
}

/// Events emitted by [`JoinServerDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum JoinServerEvent {
    CheckInvite(String),
    JoinInvite(String),
    CreateServer(String),
    Close,
}

/// Join / Create server dialog.
pub struct JoinServerDialog {
    model: JoinServerModel,
    invite: Entity<InputState>,
    server_name: Entity<InputState>,
    focus: FocusHandle,
    _subs: Vec<Subscription>,
}

impl EventEmitter<JoinServerEvent> for JoinServerDialog {}

impl Focusable for JoinServerDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl JoinServerDialog {
    pub fn new(model: JoinServerModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let invite = cx.new(|cx| InputState::new(window, cx));
        let server_name = cx.new(|cx| InputState::new(window, cx));
        let focus = cx.focus_handle();
        invite.update(cx, |input, cx| input.focus(window, cx));

        let inv_sub = cx.subscribe_in(&invite, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.join_invite(cx);
            }
        });
        let name_sub = cx.subscribe_in(
            &server_name,
            window,
            |this, _, event: &InputEvent, _, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.create_server(cx);
                }
            },
        );
        Self {
            model,
            invite,
            server_name,
            focus,
            _subs: vec![inv_sub, name_sub],
        }
    }

    pub fn model(&self) -> &JoinServerModel {
        &self.model
    }

    pub fn set_invite_text(
        &mut self,
        text: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.invite
            .update(cx, |state, cx| state.set_value(text, window, cx));
    }

    pub fn set_server_name_text(
        &mut self,
        text: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.server_name
            .update(cx, |state, cx| state.set_value(text, window, cx));
    }

    pub fn set_preview(&mut self, preview: Option<InvitePreview>, cx: &mut Context<Self>) {
        self.model.preview = preview;
        cx.notify();
    }

    pub fn set_status(
        &mut self,
        text: impl Into<SharedString>,
        tone: StatusTone,
        cx: &mut Context<Self>,
    ) {
        self.model.status = text.into();
        self.model.status_tone = tone;
        cx.notify();
    }

    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.model.busy = busy;
        cx.notify();
    }

    /// What was asked for did not happen; the dialog can be used again.
    pub fn fail(&mut self, reason: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.model.busy = false;
        self.set_status(reason, StatusTone::Error, cx);
    }

    pub fn check_invite(&mut self, cx: &mut Context<Self>) {
        if self.model.busy {
            return;
        }
        let raw = self.invite.read(cx).value().to_string();
        match parse_invite_code(&raw) {
            Some(code) => {
                self.model.busy = true;
                self.model.status = "Checking invite…".into();
                self.model.status_tone = StatusTone::Progress;
                cx.emit(JoinServerEvent::CheckInvite(code));
            }
            None => {
                self.model.preview = None;
                self.model.status = "Enter a valid Discord invite link or code.".into();
                self.model.status_tone = StatusTone::Error;
            }
        }
        cx.notify();
    }

    pub fn join_invite(&mut self, cx: &mut Context<Self>) {
        if self.model.busy {
            return;
        }
        let raw = self.invite.read(cx).value().to_string();
        match parse_invite_code(&raw) {
            Some(code) => {
                self.model.busy = true;
                self.model.status = "Joining server…".into();
                self.model.status_tone = StatusTone::Progress;
                cx.emit(JoinServerEvent::JoinInvite(code));
            }
            None => {
                self.model.status = "Enter a valid Discord invite link or code.".into();
                self.model.status_tone = StatusTone::Error;
            }
        }
        cx.notify();
    }

    pub fn create_server(&mut self, cx: &mut Context<Self>) {
        if self.model.busy {
            return;
        }
        let raw = self.server_name.read(cx).value().to_string();
        match validate_server_name(&raw) {
            Ok(name) => {
                self.model.busy = true;
                self.model.status = "Creating server…".into();
                self.model.status_tone = StatusTone::Progress;
                cx.emit(JoinServerEvent::CreateServer(name));
            }
            Err(msg) => {
                self.model.status = msg.into();
                self.model.status_tone = StatusTone::Error;
            }
        }
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(JoinServerEvent::Close);
        }
    }
}

impl Render for JoinServerDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let busy = self.model.busy;
        let status_color = self.model.status_tone.color(&c);

        let preview_card = self.model.preview.as_ref().map(|info| {
            let counts = info.counts_label();
            let expiry: SharedString = if info.expires_label.is_empty() {
                "Never expires".into()
            } else {
                format!("Expires {}", info.expires_label).into()
            };
            div()
                .flex()
                .items_start()
                .gap(px(10.))
                .mt(px(12.))
                .p(px(10.))
                .bg(c.bar)
                .border_1()
                .border_color(c.line)
                .rounded(px(4.))
                .child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .justify_center()
                        .size(px(44.))
                        .rounded(px(8.))
                        .bg(c.selection)
                        .text_size(px(20.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.accent)
                        .child(info.initial()),
                )
                .child(
                    div()
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .flex_col()
                        .child(
                            div()
                                .text_size(px(15.))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(c.ink)
                                .truncate()
                                .child(info.guild_name.clone()),
                        )
                        .when(!counts.is_empty(), |this| {
                            this.child(
                                div()
                                    .mt(px(2.))
                                    .text_size(px(12.))
                                    .text_color(c.faint)
                                    .child(counts),
                            )
                        })
                        .when(!info.channel_name.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(c.faint)
                                    .child(format!("Invite to #{}", info.channel_name)),
                            )
                        })
                        .when(!info.inviter_name.is_empty(), |this| {
                            this.child(
                                div()
                                    .text_size(px(12.))
                                    .text_color(c.faint)
                                    .child(format!("Invited by {}", info.inviter_name)),
                            )
                        })
                        .child(div().text_size(px(12.)).text_color(c.faint).child(expiry)),
                )
        });

        div()
            .id("join-server-dialog")
            .role(Role::Dialog)
            .aria_label("Add a server")
            .key_context("AaJoinServer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .p(px(18.))
            .bg(c.panel)
            .font_family(theme.fonts.ui.clone())
            .text_size(px(13.))
            .text_color(c.ink)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(2.))
                    .child("Join a server"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .mb(px(6.))
                    .child("Paste a Discord invite link or code."),
            )
            .child(div().mb(px(8.)).child(text_field(
                &self.invite,
                "Invite link or code",
                busy,
                window,
                cx,
            )))
            .child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(
                        Button::new("join-check", "Check invite")
                            .min_width(px(96.))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.check_invite(cx))),
                    )
                    .child(
                        Button::new("join-submit", "Join server")
                            .primary()
                            .min_width(px(96.))
                            .disabled(busy)
                            .on_click(cx.listener(|this, _, _, cx| this.join_invite(cx))),
                    ),
            )
            .children(preview_card)
            .when(!self.model.status.is_empty(), |this| {
                this.child(
                    div()
                        .mt(px(8.))
                        .text_size(px(12.))
                        .text_color(status_color)
                        .child(self.model.status.clone()),
                )
            })
            .child(div().h(px(1.)).mt(px(14.)).mb(px(12.)).bg(c.line))
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(2.))
                    .child("Create a server"),
            )
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .mb(px(6.))
                    .child("Start a new server with just a name."),
            )
            .child(div().mb(px(8.)).child(text_field(
                &self.server_name,
                "Server name",
                busy,
                window,
                cx,
            )))
            .child(
                div().flex().justify_start().child(
                    Button::new("create-server-submit", "Create server")
                        .min_width(px(110.))
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.create_server(cx))),
                ),
            )
            .child(
                div().flex().justify_end().mt(px(15.)).child(
                    Button::new("join-close", "Close")
                        .min_width(px(88.))
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(JoinServerEvent::Close))),
                ),
            )
    }
}

/// Events emitted by [`LeaveServerDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LeaveServerEvent {
    Confirm { guild_id: Id },
    Cancel,
}

/// Leave server confirmation dialog.
pub struct LeaveServerDialog {
    guild_id: Id,
    guild_name: SharedString,
    focus: FocusHandle,
}

impl EventEmitter<LeaveServerEvent> for LeaveServerDialog {}

impl Focusable for LeaveServerDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl LeaveServerDialog {
    pub fn new(
        guild_id: impl Into<Id>,
        guild_name: impl Into<SharedString>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self {
            guild_id: guild_id.into(),
            guild_name: guild_name.into(),
            focus: cx.focus_handle(),
        }
    }

    pub fn confirm(&mut self, cx: &mut Context<Self>) {
        cx.emit(LeaveServerEvent::Confirm {
            guild_id: self.guild_id.clone(),
        });
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(LeaveServerEvent::Cancel);
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.cancel(cx);
        }
    }
}

impl Render for LeaveServerDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let message = format!(
            "Leave {}? You’ll need a new invite to return. Local tabs and bookmarks for this server will be removed.",
            self.guild_name
        );
        div()
            .id("leave-server-dialog")
            .role(Role::Dialog)
            .aria_label("Leave server")
            .key_context("AaLeaveServer")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .p(px(16.))
            .gap(px(14.))
            .bg(c.panel)
            .font_family(theme.fonts.ui.clone())
            .text_size(px(13.))
            .text_color(c.ink)
            .child(div().line_height(px(18.)).child(message))
            .child(
                div()
                    .flex()
                    .justify_end()
                    .gap(px(8.))
                    .child(
                        Button::new("leave-cancel", "Cancel")
                            .min_width(px(80.))
                            .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                    )
                    .child(
                        Button::new("leave-confirm", "Leave server")
                            .danger()
                            .on_click(cx.listener(|this, _, _, cx| this.confirm(cx))),
                    ),
            )
    }
}

/// Events emitted by [`ServerNicknameDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerNicknameEvent {
    Save {
        guild_id: Id,
        nickname: Option<String>,
    },
    Cancel,
}

/// Compact dialog for editing or clearing your nickname in a server.
pub struct ServerNicknameDialog {
    guild_id: Id,
    guild_name: SharedString,
    input: Entity<InputState>,
    error: SharedString,
    /// Waiting for Discord to answer.
    busy: bool,
    focus: FocusHandle,
    _sub: Subscription,
}

impl EventEmitter<ServerNicknameEvent> for ServerNicknameDialog {}

impl Focusable for ServerNicknameDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl ServerNicknameDialog {
    pub fn new(
        guild_id: impl Into<Id>,
        guild_name: impl Into<SharedString>,
        current_nickname: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let current = current_nickname.into();
        let input = cx.new(|cx| InputState::new(window, cx));
        if !current.is_empty() {
            input.update(cx, |state, cx| state.set_value(current, window, cx));
        }
        input.update(cx, |state, cx| state.focus(window, cx));
        let sub = cx.subscribe_in(&input, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.save(cx);
            }
        });
        Self {
            guild_id: guild_id.into(),
            guild_name: guild_name.into(),
            input,
            error: SharedString::default(),
            busy: false,
            focus: cx.focus_handle(),
            _sub: sub,
        }
    }

    pub fn set_nickname_text(
        &mut self,
        text: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.into();
        self.input
            .update(cx, |state, cx| state.set_value(text, window, cx));
    }

    pub fn guild_id(&self) -> &Id {
        &self.guild_id
    }

    pub fn busy(&self) -> bool {
        self.busy
    }

    pub fn error(&self) -> &SharedString {
        &self.error
    }

    /// The nickname was not changed; the dialog can be used again.
    pub fn fail(&mut self, reason: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.busy = false;
        self.error = reason.into();
        cx.notify();
    }

    pub fn save(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let raw = self.input.read(cx).value().to_string();
        match validate_nickname(&raw) {
            Ok(nickname) => {
                self.error = SharedString::default();
                self.busy = true;
                cx.emit(ServerNicknameEvent::Save {
                    guild_id: self.guild_id.clone(),
                    nickname,
                });
            }
            Err(msg) => {
                self.error = msg.into();
            }
        }
        cx.notify();
    }

    pub fn reset(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.input
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.error = SharedString::default();
        self.busy = true;
        cx.emit(ServerNicknameEvent::Save {
            guild_id: self.guild_id.clone(),
            nickname: None,
        });
        cx.notify();
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        cx.emit(ServerNicknameEvent::Cancel);
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.cancel(cx);
        }
    }
}

impl Render for ServerNicknameDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        div()
            .id("server-nickname-dialog")
            .role(Role::Dialog)
            .aria_label("Edit server nickname")
            .key_context("AaServerNickname")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .p(px(16.))
            .bg(c.panel)
            .font_family(theme.fonts.ui.clone())
            .text_size(px(13.))
            .text_color(c.ink)
            .child(
                div()
                    .font_weight(FontWeight::SEMIBOLD)
                    .mb(px(4.))
                    .child(self.guild_name.clone()),
            )
            .child(
                div()
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .mb(px(3.))
                    .child("Server nickname (leave empty to reset)"),
            )
            .child(text_field(
                &self.input,
                "Server nickname",
                self.busy,
                window,
                cx,
            ))
            .when(!self.error.is_empty(), |this| {
                this.child(
                    div()
                        .mt(px(6.))
                        .text_size(px(12.))
                        .text_color(c.danger)
                        .child(self.error.clone()),
                )
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .mt(px(12.))
                    .child(
                        Button::new("nick-reset", "Reset")
                            .disabled(self.busy)
                            .flat()
                            .color(c.accent)
                            .on_click(cx.listener(|this, _, window, cx| this.reset(window, cx))),
                    )
                    .child(div().flex_1())
                    .child(
                        div()
                            .flex()
                            .gap(px(8.))
                            .child(
                                Button::new("nick-cancel", "Cancel")
                                    .min_width(px(74.))
                                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
                            )
                            .child(
                                Button::new("nick-save", "Save")
                                    .disabled(self.busy)
                                    .primary()
                                    .min_width(px(74.))
                                    .on_click(cx.listener(|this, _, _, cx| this.save(cx))),
                            ),
                    ),
            )
    }
}

/// One invitable channel option for [`CreateInviteDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InviteChannel {
    pub id: Id,
    pub label: SharedString,
}

/// View-model state for [`CreateInviteDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CreateInviteModel {
    pub guild_id: Id,
    pub guild_name: SharedString,
    pub channels: Vec<InviteChannel>,
    pub selected_channel: usize,
    pub can_manage_invites: bool,
    pub created_code: Option<SharedString>,
    pub note: SharedString,
    pub note_tone: StatusTone,
    pub busy: bool,
    pub confirming_revoke: bool,
}

impl CreateInviteModel {
    pub fn new(
        guild_id: impl Into<Id>,
        guild_name: impl Into<SharedString>,
        channels: Vec<InviteChannel>,
        selected_channel: usize,
        can_manage_invites: bool,
    ) -> Self {
        let selected = selected_channel.min(channels.len().saturating_sub(1));
        Self {
            guild_id: guild_id.into(),
            guild_name: guild_name.into(),
            channels,
            selected_channel: selected,
            can_manage_invites,
            created_code: None,
            note: INVITE_TERMS.into(),
            note_tone: StatusTone::Neutral,
            busy: false,
            confirming_revoke: false,
        }
    }

    pub fn invite_url(&self) -> Option<SharedString> {
        self.created_code
            .as_ref()
            .map(|code| format!("https://discord.gg/{code}").into())
    }
}

/// Events emitted by [`CreateInviteDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CreateInviteEvent {
    Create { guild_id: Id, channel_id: Id },
    Copy(SharedString),
    Revoke { guild_id: Id, code: SharedString },
    Close,
}

/// Invite creation dialog.
pub struct CreateInviteDialog {
    model: CreateInviteModel,
    channels_dropdown: Option<Entity<Dropdown>>,
    link_input: Entity<InputState>,
    focus: FocusHandle,
    _dropdown_sub: Option<Subscription>,
}

impl EventEmitter<CreateInviteEvent> for CreateInviteDialog {}

impl Focusable for CreateInviteDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl CreateInviteDialog {
    pub fn new(model: CreateInviteModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let link_input = cx.new(|cx| InputState::new(window, cx));
        if let Some(url) = model.invite_url() {
            link_input.update(cx, |state, cx| state.set_value(url, window, cx));
        }
        let labels: Vec<SharedString> = model.channels.iter().map(|c| c.label.clone()).collect();
        let (channels_dropdown, dropdown_sub) = if labels.is_empty() {
            (None, None)
        } else {
            let dropdown = cx.new(|cx| {
                Dropdown::new("Invite channel", labels, model.selected_channel, cx)
                    .width(px(380.))
                    .fill()
            });
            let sub = cx.subscribe(&dropdown, |this, _, event: &DropdownEvent, cx| {
                this.model.selected_channel = event.0;
                cx.notify();
            });
            (Some(dropdown), Some(sub))
        };
        Self {
            model,
            channels_dropdown,
            link_input,
            focus: cx.focus_handle(),
            _dropdown_sub: dropdown_sub,
        }
    }

    pub fn model(&self) -> &CreateInviteModel {
        &self.model
    }

    pub fn set_created_code(
        &mut self,
        code: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let code = code.into();
        let url: SharedString = format!("https://discord.gg/{code}").into();
        self.model.created_code = Some(code);
        self.model.busy = false;
        self.model.confirming_revoke = false;
        self.model.note = INVITE_TERMS.into();
        self.model.note_tone = StatusTone::Neutral;
        self.link_input
            .update(cx, |state, cx| state.set_value(url, window, cx));
        cx.notify();
    }

    pub fn set_revoked(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.model.created_code = None;
        self.model.busy = false;
        self.model.confirming_revoke = false;
        self.model.note = "Invite revoked.".into();
        self.model.note_tone = StatusTone::Good;
        self.link_input
            .update(cx, |state, cx| state.set_value("", window, cx));
        cx.notify();
    }

    pub fn set_error(&mut self, message: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.model.busy = false;
        self.model.note = message.into();
        self.model.note_tone = StatusTone::Error;
        cx.notify();
    }

    pub fn create_invite(&mut self, cx: &mut Context<Self>) {
        if self.model.busy {
            return;
        }
        let Some(channel) = self.model.channels.get(self.model.selected_channel) else {
            self.model.note = "This channel is no longer available for invites.".into();
            self.model.note_tone = StatusTone::Error;
            cx.notify();
            return;
        };
        self.model.busy = true;
        self.model.note = INVITE_TERMS.into();
        self.model.note_tone = StatusTone::Neutral;
        cx.emit(CreateInviteEvent::Create {
            guild_id: self.model.guild_id.clone(),
            channel_id: channel.id.clone(),
        });
        cx.notify();
    }

    pub fn copy_link(&mut self, cx: &mut Context<Self>) {
        if let Some(url) = self.model.invite_url() {
            cx.emit(CreateInviteEvent::Copy(url));
        }
    }

    pub fn request_revoke(&mut self, cx: &mut Context<Self>) {
        if self.model.busy || !self.model.can_manage_invites || self.model.created_code.is_none() {
            return;
        }
        if !self.model.confirming_revoke {
            self.model.confirming_revoke = true;
            self.model.note = "This link will stop working immediately.".into();
            self.model.note_tone = StatusTone::Error;
            cx.notify();
            return;
        }
        let Some(code) = self.model.created_code.clone() else {
            return;
        };
        self.model.busy = true;
        self.model.confirming_revoke = false;
        cx.emit(CreateInviteEvent::Revoke {
            guild_id: self.model.guild_id.clone(),
            code,
        });
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(CreateInviteEvent::Close);
        }
    }
}

impl Render for CreateInviteDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let has_code = self.model.created_code.is_some();
        let has_channel = !self.model.channels.is_empty();
        let busy = self.model.busy;
        let note_color = self.model.note_tone.color(&c);

        let mut actions = div().flex().justify_end().gap(px(8.)).mt(px(12.));
        if !has_code {
            actions = actions.child(
                Button::new("invite-create", "Create invite")
                    .primary()
                    .disabled(busy || !has_channel)
                    .on_click(cx.listener(|this, _, _, cx| this.create_invite(cx))),
            );
        } else {
            actions = actions.child(
                Button::new("invite-copy", "Copy link")
                    .on_click(cx.listener(|this, _, _, cx| this.copy_link(cx))),
            );
            if self.model.can_manage_invites {
                let label = if self.model.confirming_revoke {
                    "Revoke"
                } else {
                    "Revoke…"
                };
                actions = actions.child(
                    Button::new("invite-revoke", label)
                        .danger()
                        .disabled(busy)
                        .on_click(cx.listener(|this, _, _, cx| this.request_revoke(cx))),
                );
            }
        }
        actions = actions.child(
            Button::new("invite-close", "Close")
                .on_click(cx.listener(|_, _, _, cx| cx.emit(CreateInviteEvent::Close))),
        );

        div()
            .id("create-invite-dialog")
            .role(Role::Dialog)
            .aria_label("Invite people")
            .key_context("AaCreateInvite")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .p(px(16.))
            .bg(c.panel)
            .font_family(theme.fonts.ui.clone())
            .text_size(px(13.))
            .text_color(c.ink)
            .child(
                div()
                    .font_weight(FontWeight::BOLD)
                    .mb(px(10.))
                    .child(self.model.guild_name.clone()),
            )
            .when_some(self.channels_dropdown.clone(), |this, dropdown| {
                this.child(div().mb(px(8.)).child(dropdown))
            })
            .child(
                div()
                    .text_size(px(12.))
                    .text_color(note_color)
                    .line_height(px(17.))
                    .child(self.model.note.clone()),
            )
            .when(has_code, |this| {
                this.child(div().mt(px(8.)).child(text_field(
                    &self.link_input,
                    "Invite link",
                    true,
                    window,
                    cx,
                )))
            })
            .child(actions)
    }
}
