//! Startup sign-in and Add account views.
//!
//! Compact native sign-in layout:
//! - No Discord blurple, no gradients, no "Welcome back!", no session-token paste UI.
//! - QR sign-in NEVER starts on open; it emits [`SignInEvent::StartQr`] only when the
//!   user explicitly clicks **Show QR code** (or **Refresh QR code**).

use super::{
    SAFETY_WARNING, StatusTone,
    qr::{QrGrid, QrImageCache, QrStage, integer_module_px, qr_empty_plate, qr_plate},
};
use crate::{
    icons::symbol,
    theme::theme,
    ui::{Button, Dropdown, DropdownEvent, text_field},
};
use gpui::{
    AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};

/// Maximum password length accepted by Discord's login endpoint.
pub const MAX_PASSWORD_LEN: usize = 72;
/// Maximum MFA verification code length.
pub const MAX_MFA_CODE_LEN: usize = 128;
/// Mobile device glyph in Segoe Fluent Icons / Segoe MDL2 Assets.
const PHONE_GLYPH: &str = "\u{e8ea}";

/// Visual layout mode for [`SignInView`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SignInMode {
    /// Two-pane 640 px startup window with **Continue offline** in the footer.
    Startup,
    /// Single-column 440 px Add account dialog with Email/QR tabs and **Cancel** in the footer.
    AddAccount,
}

/// Active tab in [`SignInMode::AddAccount`]. Email is always the default.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AddAccountTab {
    #[default]
    Email,
    Qr,
}

/// Supported two-factor verification methods.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MfaMethod {
    Totp,
    Backup,
    Sms,
}

impl MfaMethod {
    pub fn label(self) -> &'static str {
        match self {
            MfaMethod::Totp => "Authenticator app",
            MfaMethod::Backup => "Backup code",
            MfaMethod::Sms => "SMS code",
        }
    }

    pub fn api_tag(self) -> &'static str {
        match self {
            MfaMethod::Totp => "totp",
            MfaMethod::Backup => "backup",
            MfaMethod::Sms => "sms",
        }
    }
}

/// Active MFA step returned after email/password submission.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MfaPrompt {
    pub ticket: String,
    pub login_instance_id: String,
    pub methods: Vec<MfaMethod>,
    pub sms_available: bool,
    pub status: String,
    pub status_tone: StatusTone,
}

impl MfaPrompt {
    /// Builds an MFA prompt with non-empty methods (falling back to TOTP as in C#).
    pub fn new(
        ticket: impl Into<String>,
        login_instance_id: impl Into<String>,
        totp: bool,
        backup: bool,
        sms: bool,
    ) -> Self {
        let mut methods = Vec::new();
        if totp {
            methods.push(MfaMethod::Totp);
        }
        if backup {
            methods.push(MfaMethod::Backup);
        }
        if sms {
            methods.push(MfaMethod::Sms);
        }
        if methods.is_empty() {
            methods.push(MfaMethod::Totp);
        }
        let status = if totp {
            "Enter the code from your authenticator app."
        } else {
            "Choose a method and enter your code."
        };
        Self {
            ticket: ticket.into(),
            login_instance_id: login_instance_id.into(),
            methods,
            sms_available: sms,
            status: status.into(),
            status_tone: StatusTone::Neutral,
        }
    }
}

/// Plain view-model state for [`SignInView`].
#[derive(Clone, Debug)]
pub struct SignInModel {
    pub mode: SignInMode,
    pub tab: AddAccountTab,
    pub email_status: String,
    pub email_tone: StatusTone,
    pub busy: bool,
    pub cooldown_seconds: Option<u64>,
    pub mfa: Option<MfaPrompt>,
    pub selected_mfa_method: usize,
    pub qr_stage: QrStage,
    pub qr_grid: Option<QrGrid>,
}

impl SignInModel {
    pub fn startup() -> Self {
        Self {
            mode: SignInMode::Startup,
            tab: AddAccountTab::Email,
            email_status: String::new(),
            email_tone: StatusTone::Neutral,
            busy: false,
            cooldown_seconds: None,
            mfa: None,
            selected_mfa_method: 0,
            qr_stage: QrStage::Idle,
            qr_grid: None,
        }
    }

    pub fn add_account() -> Self {
        Self {
            mode: SignInMode::AddAccount,
            tab: AddAccountTab::Email,
            email_status: String::new(),
            email_tone: StatusTone::Neutral,
            busy: false,
            cooldown_seconds: None,
            mfa: None,
            selected_mfa_method: 0,
            qr_stage: QrStage::Idle,
            qr_grid: None,
        }
    }

    /// Formats the cooldown message when a rate-limit wait is active.
    pub fn cooldown_message(&self) -> Option<String> {
        let secs = self.cooldown_seconds?;
        if secs == 0 {
            return None;
        }
        Some(format!(
            "Too many attempts. Wait {secs}s before trying again."
        ))
    }

    /// Whether email / MFA submission is blocked by in-flight work or cooldown.
    pub fn is_submit_blocked(&self) -> bool {
        self.busy || self.cooldown_seconds.is_some_and(|s| s > 0)
    }

    /// Currently selected MFA method, if MFA is active.
    pub fn current_mfa_method(&self) -> Option<MfaMethod> {
        let mfa = self.mfa.as_ref()?;
        mfa.methods
            .get(self.selected_mfa_method)
            .or_else(|| mfa.methods.first())
            .copied()
    }
}

/// Validates email/password inputs before emitting [`SignInEvent::SubmitEmail`].
pub fn validate_credentials(email: &str, password: &str) -> Result<(String, String), &'static str> {
    let trimmed = email.trim();
    if trimmed.is_empty() {
        return Err("Enter your email or phone number.");
    }
    if password.is_empty() {
        return Err("Enter your password.");
    }
    if password.chars().count() > MAX_PASSWORD_LEN {
        return Err("Password must be 72 characters or fewer.");
    }
    Ok((trimmed.to_string(), password.to_string()))
}

/// Validates an MFA verification code before emitting [`SignInEvent::SubmitMfa`].
pub fn validate_mfa_code(code: &str) -> Result<String, &'static str> {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return Err("Enter your verification code.");
    }
    if trimmed.chars().count() > MAX_MFA_CODE_LEN {
        return Err("Verification code is too long.");
    }
    Ok(trimmed.to_string())
}

/// Events emitted by [`SignInView`] for the shell and `aaacord-session` to handle.
///
/// NOTE: Never log password, code, or ticket fields.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SignInEvent {
    SubmitEmail {
        login: String,
        password: String,
    },
    SubmitMfa {
        method: MfaMethod,
        ticket: String,
        login_instance_id: String,
        code: String,
    },
    SendSms {
        ticket: String,
    },
    /// Emitted ONLY when the user explicitly clicks **Show QR code** or **Refresh QR code**.
    StartQr,
    /// Emitted when leaving the QR tab or closing an active QR attempt.
    CancelQr,
    /// Emitted when clicking **Continue offline** (startup mode).
    ContinueOffline,
    /// Emitted when clicking **Cancel** or pressing Escape (Add account mode).
    Cancel,
}

/// Compact native sign-in view used for both startup sign-in and Add account.
pub struct SignInView {
    model: SignInModel,
    email: Entity<InputState>,
    password: Entity<InputState>,
    mfa_code: Entity<InputState>,
    mfa_dropdown: Option<Entity<Dropdown>>,
    qr_cache: QrImageCache,
    focus: FocusHandle,
    _subscriptions: Vec<Subscription>,
    _dropdown_sub: Option<Subscription>,
}

impl EventEmitter<SignInEvent> for SignInView {}

impl Focusable for SignInView {
    fn focus_handle(&self, _: &gpui::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl SignInView {
    pub fn new(model: SignInModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let email = cx.new(|cx| InputState::new(window, cx));
        let password = cx.new(|cx| InputState::new(window, cx).masked(true));
        let mfa_code = cx.new(|cx| InputState::new(window, cx));
        let focus = cx.focus_handle();

        // Focus email input on open (never starts QR).
        email.update(cx, |input, cx| input.focus(window, cx));

        let email_sub = cx.subscribe_in(&email, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_primary(cx);
            }
        });
        let pass_sub = cx.subscribe_in(&password, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_primary(cx);
            }
        });
        let mfa_sub = cx.subscribe_in(&mfa_code, window, |this, _, event: &InputEvent, _, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit_mfa(cx);
            }
        });

        let mut this = Self {
            model,
            email,
            password,
            mfa_code,
            mfa_dropdown: None,
            qr_cache: QrImageCache::default(),
            focus,
            _subscriptions: vec![email_sub, pass_sub, mfa_sub],
            _dropdown_sub: None,
        };
        this.rebuild_mfa_dropdown(cx);
        this
    }

    pub fn model(&self) -> &SignInModel {
        &self.model
    }

    /// Replaces the email input value (useful for tests and screenshot fixtures).
    pub fn set_email(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.into();
        self.email
            .update(cx, |state, cx| state.set_value(value, window, cx));
    }

    /// Replaces the password input value (useful for tests and screenshot fixtures).
    pub fn set_password(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.into();
        self.password
            .update(cx, |state, cx| state.set_value(value, window, cx));
    }

    /// Replaces the MFA code input value (useful for tests and screenshot fixtures).
    pub fn set_mfa_code(
        &mut self,
        value: impl Into<SharedString>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.into();
        self.mfa_code
            .update(cx, |state, cx| state.set_value(value, window, cx));
    }

    pub fn set_email_status(
        &mut self,
        text: impl Into<String>,
        tone: StatusTone,
        cx: &mut Context<Self>,
    ) {
        self.model.email_status = text.into();
        self.model.email_tone = tone;
        cx.notify();
    }

    pub fn set_busy(&mut self, busy: bool, cx: &mut Context<Self>) {
        self.model.busy = busy;
        cx.notify();
    }

    pub fn set_cooldown(&mut self, seconds: Option<u64>, cx: &mut Context<Self>) {
        self.model.cooldown_seconds = seconds.filter(|&s| s > 0);
        cx.notify();
    }

    pub fn set_mfa(&mut self, mfa: Option<MfaPrompt>, window: &mut Window, cx: &mut Context<Self>) {
        self.model.mfa = mfa;
        self.model.selected_mfa_method = 0;
        self.mfa_code
            .update(cx, |state, cx| state.set_value("", window, cx));
        self.rebuild_mfa_dropdown(cx);
        if self.model.mfa.is_some() {
            self.model.email_status.clear();
            self.mfa_code
                .update(cx, |state, cx| state.focus(window, cx));
        }
        cx.notify();
    }

    pub fn set_mfa_status(
        &mut self,
        text: impl Into<String>,
        tone: StatusTone,
        cx: &mut Context<Self>,
    ) {
        if let Some(mfa) = &mut self.model.mfa {
            mfa.status = text.into();
            mfa.status_tone = tone;
            cx.notify();
        }
    }

    /// Updates QR stage and optional boolean matrix from `aaacord-session`.
    pub fn set_qr_state(&mut self, stage: QrStage, grid: Option<QrGrid>, cx: &mut Context<Self>) {
        if grid.is_none() && !matches!(stage, QrStage::Scanned { .. } | QrStage::Approved) {
            self.qr_cache.clear();
        }
        self.model.qr_stage = stage;
        if let Some(grid) = grid {
            self.model.qr_grid = Some(grid);
        } else if matches!(
            self.model.qr_stage,
            QrStage::Idle
                | QrStage::Connecting
                | QrStage::Expired { .. }
                | QrStage::Canceled { .. }
                | QrStage::Failed { .. }
        ) {
            self.model.qr_grid = None;
        }
        cx.notify();
    }

    /// Selects a tab in Add account mode. Switching away from QR cancels an active QR attempt.
    /// Switching *to* QR never auto-starts QR sign-in.
    pub fn select_tab(&mut self, tab: AddAccountTab, cx: &mut Context<Self>) {
        if self.model.tab == tab {
            return;
        }
        if self.model.tab == AddAccountTab::Qr && self.model.qr_stage.is_active() {
            self.model.qr_stage = QrStage::Idle;
            self.model.qr_grid = None;
            self.qr_cache.clear();
            cx.emit(SignInEvent::CancelQr);
        }
        self.model.tab = tab;
        cx.notify();
    }

    /// Explicit user action on **Show QR code** / **Refresh QR code**.
    pub fn request_qr(&mut self, cx: &mut Context<Self>) {
        if self.model.cooldown_seconds.is_some_and(|s| s > 0) {
            return;
        }
        self.model.qr_stage = QrStage::Connecting;
        self.model.qr_grid = None;
        self.qr_cache.clear();
        cx.emit(SignInEvent::StartQr);
        cx.notify();
    }

    /// Validates and submits email/password.
    pub fn submit_email(&mut self, cx: &mut Context<Self>) {
        if self.model.is_submit_blocked() {
            if let Some(msg) = self.model.cooldown_message() {
                self.model.email_status = msg;
                self.model.email_tone = StatusTone::Error;
                cx.notify();
            }
            return;
        }
        let email = self.email.read(cx).value().to_string();
        let password = self.password.read(cx).value().to_string();
        match validate_credentials(&email, &password) {
            Ok((login, password)) => {
                self.model.busy = true;
                self.model.email_status = "Signing in…".into();
                self.model.email_tone = StatusTone::Progress;
                cx.emit(SignInEvent::SubmitEmail { login, password });
            }
            Err(msg) => {
                self.model.email_status = msg.into();
                self.model.email_tone = StatusTone::Error;
            }
        }
        cx.notify();
    }

    /// Validates and submits the MFA verification code.
    pub fn submit_mfa(&mut self, cx: &mut Context<Self>) {
        if self.model.is_submit_blocked() {
            return;
        }
        let Some(method) = self.model.current_mfa_method() else {
            return;
        };
        let code = self.mfa_code.read(cx).value().to_string();
        let Some(mfa) = &mut self.model.mfa else {
            return;
        };
        match validate_mfa_code(&code) {
            Ok(code) => {
                let ticket = mfa.ticket.clone();
                let login_instance_id = mfa.login_instance_id.clone();
                mfa.status = "Verifying…".into();
                mfa.status_tone = StatusTone::Progress;
                self.model.busy = true;
                cx.emit(SignInEvent::SubmitMfa {
                    method,
                    ticket,
                    login_instance_id,
                    code,
                });
            }
            Err(msg) => {
                mfa.status = msg.into();
                mfa.status_tone = StatusTone::Error;
            }
        }
        cx.notify();
    }

    /// Requests an SMS MFA code for the current ticket.
    pub fn send_sms(&mut self, cx: &mut Context<Self>) {
        if self.model.is_submit_blocked() {
            return;
        }
        let Some(mfa) = &mut self.model.mfa else {
            return;
        };
        if !mfa.sms_available {
            return;
        }
        let ticket = mfa.ticket.clone();
        mfa.status = "Sending SMS code…".into();
        mfa.status_tone = StatusTone::Progress;
        self.model.busy = true;
        cx.emit(SignInEvent::SendSms { ticket });
        cx.notify();
    }

    pub fn continue_offline(&mut self, cx: &mut Context<Self>) {
        if self.model.qr_stage.is_active() {
            cx.emit(SignInEvent::CancelQr);
        }
        cx.emit(SignInEvent::ContinueOffline);
    }

    pub fn cancel(&mut self, cx: &mut Context<Self>) {
        if self.model.qr_stage.is_active() {
            cx.emit(SignInEvent::CancelQr);
        }
        cx.emit(SignInEvent::Cancel);
    }

    fn submit_primary(&mut self, cx: &mut Context<Self>) {
        if self.model.mfa.is_some() {
            self.submit_mfa(cx);
        } else {
            self.submit_email(cx);
        }
    }

    fn rebuild_mfa_dropdown(&mut self, cx: &mut Context<Self>) {
        self._dropdown_sub = None;
        let Some(mfa) = &self.model.mfa else {
            self.mfa_dropdown = None;
            return;
        };
        let labels: Vec<&'static str> = mfa.methods.iter().map(|m| m.label()).collect();
        let selected = self
            .model
            .selected_mfa_method
            .min(labels.len().saturating_sub(1));
        let dropdown = cx.new(|cx| {
            Dropdown::new("Verification method", labels, selected, cx)
                .width(px(220.))
                .fill()
        });
        let sub = cx.subscribe(&dropdown, |this, _, event: &DropdownEvent, cx| {
            this.model.selected_mfa_method = event.0;
            cx.notify();
        });
        self.mfa_dropdown = Some(dropdown);
        self._dropdown_sub = Some(sub);
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        if event.keystroke.key == "escape" && self.model.mode == SignInMode::AddAccount {
            cx.stop_propagation();
            self.cancel(cx);
        }
    }

    fn field_label(text: &'static str, cx: &gpui::App) -> gpui::Div {
        let c = theme(cx).colors;
        div()
            .text_size(px(11.))
            .line_height(px(15.))
            .text_color(c.faint)
            .mb(px(3.))
            .child(text)
    }

    fn render_email_form(
        &self,
        right_align_primary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> gpui::Div {
        let c = theme(cx).colors;
        let blocked = self.model.is_submit_blocked();
        let status_text = self
            .model
            .cooldown_message()
            .unwrap_or_else(|| self.model.email_status.clone());
        let status_tone = if self.model.cooldown_message().is_some() {
            StatusTone::Error
        } else {
            self.model.email_tone
        };
        let status_color = status_tone.color(&c);

        let sign_in_btn = Button::new("signin-submit", "Sign in")
            .primary()
            .width(px(76.))
            .disabled(blocked)
            .on_click(cx.listener(|this, _, _, cx| this.submit_email(cx)));

        let mut form = div()
            .flex()
            .flex_col()
            .child(Self::field_label("Email or phone number", cx))
            .child(div().mb(px(8.)).child(text_field(
                &self.email,
                "Email or phone number",
                self.model.busy,
                window,
                cx,
            )))
            .child(Self::field_label("Password", cx))
            .child(div().mb(px(4.)).child(text_field(
                &self.password,
                "Password",
                self.model.busy,
                window,
                cx,
            )));

        if right_align_primary {
            form = form
                .child(
                    div()
                        .min_h(px(18.))
                        .mt(px(4.))
                        .text_size(px(12.))
                        .line_height(px(16.))
                        .text_color(status_color)
                        .child(status_text),
                )
                .child(div().flex().justify_end().mt(px(8.)).child(sign_in_btn));
        } else {
            form = form
                .child(div().flex().justify_start().mt(px(10.)).child(sign_in_btn))
                .when(!status_text.is_empty(), |this| {
                    this.child(
                        div()
                            .min_h(px(15.))
                            .mt(px(6.))
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(status_color)
                            .child(status_text),
                    )
                });
        }

        if let Some(mfa) = &self.model.mfa {
            let mfa_status_color = mfa.status_tone.color(&c);
            let sms_btn = mfa.sms_available.then(|| {
                Button::new("signin-mfa-sms", "Send SMS code")
                    .disabled(blocked)
                    .on_click(cx.listener(|this, _, _, cx| this.send_sms(cx)))
            });
            form = form.child(
                div()
                    .flex()
                    .flex_col()
                    .mt(px(10.))
                    .pt(px(10.))
                    .border_t_1()
                    .border_color(c.line)
                    .child(
                        div()
                            .text_size(px(12.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.ink)
                            .mb(px(6.))
                            .child("Two-factor authentication"),
                    )
                    .child(Self::field_label("Verification method", cx))
                    .when_some(self.mfa_dropdown.clone(), |this, dropdown| {
                        this.child(div().mb(px(6.)).child(dropdown))
                    })
                    .child(Self::field_label("Verification code", cx))
                    .child(text_field(
                        &self.mfa_code,
                        "Verification code",
                        self.model.busy,
                        window,
                        cx,
                    ))
                    .child(
                        div()
                            .min_h(px(15.))
                            .mt(px(6.))
                            .text_size(px(11.))
                            .line_height(px(15.))
                            .text_color(mfa_status_color)
                            .child(mfa.status.clone()),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(px(6.))
                            .mt(px(8.))
                            .child(
                                Button::new("signin-mfa-verify", "Verify")
                                    .primary()
                                    .width(px(68.))
                                    .disabled(blocked)
                                    .on_click(cx.listener(|this, _, _, cx| this.submit_mfa(cx))),
                            )
                            .children(sms_btn),
                    ),
            );
        }

        form
    }

    fn render_qr_visual(
        &mut self,
        target_logical: f32,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> gpui::AnyElement {
        let c = theme(cx).colors;
        if let Some(grid) = self.model.qr_grid.clone() {
            let scale = window.scale_factor();
            let module_px = integer_module_px(&grid, target_logical, scale);
            let device_side = (grid.total_modules() as u32).saturating_mul(module_px);
            let logical_side = px(device_side as f32 / scale.max(0.5));
            let image = self.qr_cache.image_for(&grid, module_px);
            return qr_plate(image, logical_side, cx).into_any_element();
        }
        if self.model.qr_stage.is_started() {
            return qr_empty_plate(px(target_logical), cx).into_any_element();
        }
        // Idle state: show phone icon placeholder; NO QR connection has started.
        div()
            .flex()
            .flex_none()
            .items_center()
            .justify_center()
            .size(px(target_logical))
            .child(symbol(PHONE_GLYPH, px(54.), cx).text_color(c.accent))
            .into_any_element()
    }

    fn render_startup(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let qr_visual = self.render_qr_visual(148., window, cx);
        let qr_status_text = self.model.qr_stage.default_message();
        let qr_status_color = self.model.qr_stage.tone().color(&c);
        let qr_btn_label = self.model.qr_stage.button_label();
        let qr_blocked = self.model.cooldown_seconds.is_some_and(|s| s > 0);

        // In a low window each side scrolls above the bar.
        let left = div()
            .id("signin-form")
            .overflow_y_scroll()
            .flex_1()
            .min_w_0()
            .px(px(16.))
            .pt(px(14.))
            .pb(px(12.))
            .child(self.render_email_form(false, window, cx));

        let right = div()
            .id("signin-qr")
            .overflow_y_scroll()
            .flex()
            .flex_none()
            .flex_col()
            .w(px(244.))
            .bg(c.bar)
            .border_l_1()
            .border_color(c.line)
            .px(px(14.))
            .pt(px(14.))
            .pb(px(12.))
            .child(
                div()
                    .text_size(px(12.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.ink)
                    .mb(px(8.))
                    .child("QR code"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_center()
                    .min_h(px(148.))
                    .child(qr_visual),
            )
            .child(
                div()
                    .min_h(px(30.))
                    .mt(px(4.))
                    .w_full()
                    .text_center()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(qr_status_color)
                    .child(qr_status_text),
            )
            .child(
                div().flex().justify_center().mt(px(6.)).child(
                    Button::new("signin-qr-action", qr_btn_label)
                        .disabled(qr_blocked)
                        .on_click(cx.listener(|this, _, _, cx| this.request_qr(cx))),
                ),
            );

        let footer = div()
            .debug_selector(|| "signin-bar".into())
            .flex()
            .flex_none()
            .items_center()
            .bg(c.bar)
            .border_t_1()
            .border_color(c.line)
            .px(px(10.))
            .py(px(6.))
            .gap(px(10.))
            .child(
                Button::new("signin-offline", "Continue offline")
                    .flat()
                    .color(c.accent)
                    .text_size(px(12.))
                    .padding_x(px(4.))
                    .on_click(cx.listener(|this, _, _, cx| this.continue_offline(cx))),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(c.faint)
                    .child(SAFETY_WARNING),
            );

        div()
            .id("signin-startup")
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink)
            .child(div().flex().flex_1().min_h_0().child(left).child(right))
            .child(footer)
    }

    fn render_add_account(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let c = theme(cx).colors;
        let active_tab = self.model.tab;
        let tab_btn =
            |id: &'static str, label: &'static str, tab: AddAccountTab, cx: &mut Context<Self>| {
                let selected = active_tab == tab;
                div()
                    .id(id)
                    .role(Role::Tab)
                    .aria_label(label)
                    .aria_selected(selected)
                    .flex()
                    .items_center()
                    .justify_center()
                    .px(px(10.))
                    .py(px(3.))
                    .rounded(px(2.))
                    .text_size(px(12.))
                    .cursor_pointer()
                    .when(selected, |this| this.bg(c.selection).text_color(c.accent))
                    .when(!selected, |this| {
                        this.text_color(c.faint)
                            .hover(move |style| style.bg(c.hover))
                    })
                    .on_click(cx.listener(move |this, _, _, cx| this.select_tab(tab, cx)))
                    .child(label)
            };
        let email_tab = tab_btn("signin-tab-email", "Email", AddAccountTab::Email, cx);
        let qr_tab = tab_btn("signin-tab-qr", "QR code", AddAccountTab::Qr, cx);

        let body_content = match active_tab {
            AddAccountTab::Email => self.render_email_form(true, window, cx).into_any_element(),
            AddAccountTab::Qr => {
                let qr_visual = self.render_qr_visual(180., window, cx);
                let qr_status_text = self.model.qr_stage.default_message();
                let qr_status_color = self.model.qr_stage.tone().color(&c);
                let qr_btn_label = self.model.qr_stage.button_label();
                let qr_blocked = self.model.cooldown_seconds.is_some_and(|s| s > 0);
                div()
                    .flex()
                    .items_center()
                    .gap(px(12.))
                    .child(qr_visual)
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_w_0()
                            .flex_col()
                            .gap(px(8.))
                            .child(
                                div()
                                    .min_h(px(34.))
                                    .text_size(px(12.))
                                    .line_height(px(17.))
                                    .text_color(qr_status_color)
                                    .child(qr_status_text),
                            )
                            .child(
                                div().flex().justify_start().child(
                                    Button::new("signin-add-qr-action", qr_btn_label)
                                        .disabled(qr_blocked)
                                        .on_click(
                                            cx.listener(|this, _, _, cx| this.request_qr(cx)),
                                        ),
                                ),
                            ),
                    )
                    .into_any_element()
            }
        };

        let footer = div()
            .debug_selector(|| "signin-bar".into())
            .flex()
            .flex_none()
            .items_center()
            .bg(c.bar)
            .border_t_1()
            .border_color(c.line)
            .px(px(10.))
            .py(px(7.))
            .gap(px(10.))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(c.faint)
                    .child(SAFETY_WARNING),
            )
            .child(
                Button::new("signin-cancel", "Cancel")
                    .width(px(68.))
                    .on_click(cx.listener(|this, _, _, cx| this.cancel(cx))),
            );

        div()
            .id("signin-add-account")
            .flex()
            .flex_col()
            .size_full()
            .bg(c.panel)
            .text_color(c.ink)
            .child(
                div()
                    .id("signin-form")
                    .overflow_y_scroll()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .flex_col()
                    .px(px(12.))
                    .pt(px(10.))
                    .pb(px(12.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .self_start()
                            .bg(c.base)
                            .border_1()
                            .border_color(c.line)
                            .rounded(px(3.))
                            .p(px(2.))
                            .mb(px(10.))
                            .child(email_tab)
                            .child(qr_tab),
                    )
                    .child(body_content),
            )
            .child(footer)
    }
}

impl Render for SignInView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let mode = self.model.mode;
        let content = match mode {
            SignInMode::Startup => self.render_startup(window, cx).into_any_element(),
            SignInMode::AddAccount => self.render_add_account(window, cx).into_any_element(),
        };
        div()
            .key_context("AaSignIn")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .font_family(theme.fonts.ui.clone())
            .text_size(px(12.))
            .child(content)
    }
}
