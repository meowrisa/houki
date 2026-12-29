//! Top-right account switcher button/popover and Accounts management dialog.
//!
//! Displays personal accounts only — no wordy
//! Gateway READY explanations, and no session keys are stored in the view model.

use crate::{
    art,
    theme::{color, theme},
    ui::{Avatar, Button},
};
use aaacord_types::Id;
use gpui::{
    App, Context, EventEmitter, FocusHandle, Focusable, FontWeight, InteractiveElement as _,
    IntoElement, KeyDownEvent, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
};

/// One saved personal account row. Intentionally carries no token or session key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccountRow {
    pub id: Id,
    pub name: SharedString,
    pub handle: SharedString,
    pub status: SharedString,
    pub is_current: bool,
    pub has_session: bool,
    pub is_error: bool,
    pub face: Option<SharedString>,
}

impl AccountRow {
    pub fn new(
        id: impl Into<Id>,
        name: impl Into<SharedString>,
        handle: impl Into<SharedString>,
        status: impl Into<SharedString>,
    ) -> Self {
        Self {
            id: id.into(),
            name: name.into(),
            handle: handle.into(),
            status: status.into(),
            is_current: false,
            has_session: true,
            is_error: false,
            face: None,
        }
    }
}

/// Plain view-model state for the account switcher menu and Accounts dialog.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct AccountsModel {
    pub accounts: Vec<AccountRow>,
    pub is_demo: bool,
    pub pending: bool,
    pub notice: SharedString,
}

impl AccountsModel {
    /// Label for the currently active account (`Local demo` or the current account's name).
    pub fn current_name(&self) -> Option<&SharedString> {
        if self.is_demo {
            return None;
        }
        self.accounts.iter().find(|a| a.is_current).map(|a| &a.name)
    }

    /// Top-right trigger label for the account switcher.
    pub fn trigger_label(&self) -> SharedString {
        if self.is_demo {
            "Local demo".into()
        } else if let Some(name) = self.current_name() {
            format!("{name}  ▾").into()
        } else {
            "Accounts…".into()
        }
    }

    /// Menu header text: `Currently signed in as <name>` or `Local demo`.
    pub fn header_label(&self) -> SharedString {
        if self.is_demo {
            "Local demo".into()
        } else if let Some(name) = self.current_name() {
            format!("Currently signed in as {name}").into()
        } else {
            "Accounts".into()
        }
    }
}

/// Events emitted by [`AccountButton`], [`AccountMenuPopover`], and [`AccountsDialog`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AccountEvent {
    ToggleMenu,
    Switch(Id),
    SignOut(Id),
    Remove(Id),
    SignIn(Id),
    AddAccount,
    CancelSignIn,
    ManageAccounts,
    ContinueOffline,
    Dismiss,
}

/// Letter-circle tint colors matching `Artwork.Index`.
fn avatar_tint(name: &str) -> gpui::Hsla {
    const SKY: [u32; 7] = [
        0x9CCBFF, 0xFFB394, 0xC9B3FF, 0x7AD7BC, 0xF6CD82, 0x9DAFFF, 0xF6A8CA,
    ];
    color(SKY[art::index(name) % SKY.len()])
}

/// Top-right account trigger button for the shell header bar.
pub struct AccountButton {
    model: AccountsModel,
}

impl EventEmitter<AccountEvent> for AccountButton {}

impl AccountButton {
    pub fn new(model: AccountsModel) -> Self {
        Self { model }
    }

    pub fn set_model(&mut self, model: AccountsModel, cx: &mut Context<Self>) {
        self.model = model;
        cx.notify();
    }
}

impl Render for AccountButton {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let label = self.model.trigger_label();
        let tooltip = self.model.header_label();
        Button::new("account-trigger", label)
            .flat()
            .height(px(24.))
            .text_size(px(12.))
            .padding_x(px(8.))
            .color(if self.model.is_demo { c.faint } else { c.ink })
            .tooltip(tooltip)
            .on_click(cx.listener(|_, _, _, cx| cx.emit(AccountEvent::ToggleMenu)))
    }
}

/// Compact account switcher popover anchored beneath the top-right account trigger.
pub struct AccountMenuPopover {
    model: AccountsModel,
    focus: FocusHandle,
}

impl EventEmitter<AccountEvent> for AccountMenuPopover {}

impl Focusable for AccountMenuPopover {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AccountMenuPopover {
    pub fn new(model: AccountsModel, cx: &mut Context<Self>) -> Self {
        Self {
            model,
            focus: cx.focus_handle(),
        }
    }

    pub fn set_model(&mut self, model: AccountsModel, cx: &mut Context<Self>) {
        self.model = model;
        cx.notify();
    }

    pub fn model(&self) -> &AccountsModel {
        &self.model
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(AccountEvent::Dismiss);
        }
    }
}

impl Render for AccountMenuPopover {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let pending = self.model.pending;
        let is_demo = self.model.is_demo;
        let header = self.model.header_label();

        let mut panel = div()
            .id("account-menu")
            .role(Role::Menu)
            .aria_label("Account switcher")
            .key_context("AaAccountMenu")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .occlude()
            .flex()
            .flex_col()
            .w(px(292.))
            .p(px(8.))
            .bg(c.bar)
            .border_1()
            .border_color(c.line)
            .rounded(px(4.))
            .font_family(theme.fonts.ui.clone())
            .text_size(px(12.))
            .text_color(c.ink)
            .child(
                div()
                    .px(px(2.))
                    .mb(px(6.))
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.faint)
                    .truncate()
                    .child(header),
            );

        if pending || !self.model.notice.is_empty() {
            let notice: SharedString = if !self.model.notice.is_empty() {
                self.model.notice.clone()
            } else {
                "Signing in…".into()
            };
            panel = panel.child(
                div()
                    .px(px(2.))
                    .mb(px(6.))
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .child(notice),
            );
        }

        if self.model.accounts.is_empty() {
            panel = panel.child(
                div()
                    .px(px(2.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(if is_demo {
                        "Demo mode active."
                    } else {
                        "No saved accounts"
                    }),
            );
        }

        for (index, row) in self.model.accounts.iter().enumerate() {
            let id_switch = row.id.clone();
            let id_secondary = row.id.clone();
            let current = row.is_current;
            let has_session = row.has_session;
            let status_color = if current {
                c.good
            } else if row.is_error {
                c.danger
            } else {
                c.faint
            };

            let mut actions = div().flex().flex_none().items_center().gap(px(2.));
            if has_session {
                if !current {
                    let id = id_switch.clone();
                    actions = actions.child(
                        Button::new(("acct-menu-switch", index), "Switch")
                            .flat()
                            .text_size(px(11.))
                            .color(c.accent)
                            .disabled(pending)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(AccountEvent::Switch(id.clone()));
                            })),
                    );
                }
                actions = actions.child(
                    Button::new(("acct-menu-signout", index), "Sign out")
                        .flat()
                        .text_size(px(11.))
                        .color(c.accent)
                        .disabled(pending)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(AccountEvent::SignOut(id_secondary.clone()));
                        })),
                );
            } else {
                if !current {
                    let id = id_switch.clone();
                    actions = actions.child(
                        Button::new(("acct-menu-signin", index), "Sign in")
                            .flat()
                            .text_size(px(11.))
                            .color(c.accent)
                            .disabled(pending)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(AccountEvent::SignIn(id.clone()));
                            })),
                    );
                }
                actions = actions.child(
                    Button::new(("acct-menu-remove", index), "Remove")
                        .flat()
                        .text_size(px(11.))
                        .color(c.accent)
                        .disabled(pending)
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(AccountEvent::Remove(id_secondary.clone()));
                        })),
                );
            }

            panel = panel.child(
                div()
                    .id(("acct-menu-row", index))
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .px(px(6.))
                    .py(px(5.))
                    .border_b_1()
                    .border_color(c.line)
                    .when(current, |this| this.bg(c.selection))
                    .when(!current && !pending, |this| {
                        this.hover(move |style| style.bg(c.hover))
                    })
                    .child(
                        Avatar::new(row.name.clone(), px(28.))
                            .image(crate::face::picture(row.face.as_ref(), 28., cx))
                            .round(true)
                            .tint(avatar_tint(&row.name)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .gap(px(6.))
                                    .child(
                                        div()
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .truncate()
                                            .child(row.name.clone()),
                                    )
                                    .when(current, |this| {
                                        this.child(
                                            div()
                                                .flex_none()
                                                .px(px(5.))
                                                .py(px(1.))
                                                .rounded(px(4.))
                                                .bg(c.selection)
                                                .text_size(px(10.))
                                                .font_weight(FontWeight::SEMIBOLD)
                                                .text_color(c.accent)
                                                .child("Current"),
                                        )
                                    }),
                            )
                            .child(
                                div()
                                    .text_size(px(11.))
                                    .text_color(status_color)
                                    .truncate()
                                    .child(row.status.clone()),
                            ),
                    )
                    .child(actions),
            );
        }

        let footer_item =
            |id: &'static str, label: &'static str, enabled: bool, event: AccountEvent| {
                Button::new(id, label)
                    .flat()
                    .text_size(px(12.))
                    .padding_x(px(8.))
                    .disabled(!enabled)
                    .on_click(cx.listener(move |_, _, _, cx| cx.emit(event.clone())))
            };

        panel = panel.child(div().h(px(1.)).my(px(6.)).bg(c.line));
        if pending {
            panel = panel.child(div().flex().justify_start().child(footer_item(
                "acct-menu-cancel-signin",
                "Cancel sign-in",
                true,
                AccountEvent::CancelSignIn,
            )));
        }
        panel = panel
            .child(div().flex().justify_start().child(footer_item(
                "acct-menu-add",
                "Add account",
                !pending,
                AccountEvent::AddAccount,
            )))
            .child(div().flex().justify_start().child(footer_item(
                "acct-menu-manage",
                "Manage accounts…",
                true,
                AccountEvent::ManageAccounts,
            )));
        if !is_demo {
            panel = panel.child(div().flex().justify_start().child(footer_item(
                "acct-menu-offline",
                "Continue offline",
                !pending,
                AccountEvent::ContinueOffline,
            )));
        }

        panel
    }
}

/// Accounts management dialog.
pub struct AccountsDialog {
    model: AccountsModel,
    focus: FocusHandle,
}

impl EventEmitter<AccountEvent> for AccountsDialog {}

impl Focusable for AccountsDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl AccountsDialog {
    pub fn new(model: AccountsModel, cx: &mut Context<Self>) -> Self {
        Self {
            model,
            focus: cx.focus_handle(),
        }
    }

    pub fn set_model(&mut self, model: AccountsModel, cx: &mut Context<Self>) {
        self.model = model;
        cx.notify();
    }

    pub fn model(&self) -> &AccountsModel {
        &self.model
    }

    fn on_key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            cx.emit(AccountEvent::Dismiss);
        }
    }
}

impl Render for AccountsDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let pending = self.model.pending;

        let mut table = div().flex().flex_col().flex_1().min_h_0().child(
            div()
                .flex()
                .items_center()
                .mb(px(6.))
                .child(
                    div()
                        .w(px(160.))
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.accent)
                        .child("Account"),
                )
                .child(
                    div()
                        .flex_1()
                        .text_size(px(12.))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(c.accent)
                        .child("Status"),
                ),
        );

        if self.model.accounts.is_empty() {
            table = table.child(
                div()
                    .py(px(8.))
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child("No accounts"),
            );
        }

        for (index, row) in self.model.accounts.iter().enumerate() {
            let current = row.is_current;
            let has_session = row.has_session;
            let status_color = if current {
                c.good
            } else if row.is_error {
                c.danger
            } else {
                c.faint
            };

            let mut actions = div().flex().flex_none().items_center().gap(px(4.));
            if !current {
                let id = row.id.clone();
                if has_session {
                    actions = actions.child(
                        Button::new(("acct-dlg-switch", index), "Switch")
                            .flat()
                            .color(c.accent)
                            .padding_x(px(7.))
                            .disabled(pending)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(AccountEvent::Switch(id.clone()));
                            })),
                    );
                } else {
                    actions = actions.child(
                        Button::new(("acct-dlg-signin", index), "Sign in")
                            .flat()
                            .color(c.accent)
                            .padding_x(px(7.))
                            .disabled(pending)
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(AccountEvent::SignIn(id.clone()));
                            })),
                    );
                }
            }
            let id_remove = row.id.clone();
            actions = actions.child(
                Button::new(
                    ("acct-dlg-remove", index),
                    if has_session { "Sign out" } else { "Remove" },
                )
                .flat()
                .color(c.accent)
                .padding_x(px(7.))
                .disabled(pending)
                .on_click(cx.listener(move |_, _, _, cx| {
                    let event = if has_session {
                        AccountEvent::SignOut(id_remove.clone())
                    } else {
                        AccountEvent::Remove(id_remove.clone())
                    };
                    cx.emit(event);
                })),
            );

            table = table.child(
                div()
                    .id(("acct-dlg-row", index))
                    .flex()
                    .items_center()
                    .py(px(4.))
                    .child(
                        div()
                            .flex()
                            .flex_none()
                            .items_center()
                            .w(px(160.))
                            .pr(px(6.))
                            .gap(px(7.))
                            .child(
                                Avatar::new(row.name.clone(), px(25.))
                                    .image(crate::face::picture(row.face.as_ref(), 25., cx))
                                    .round(true)
                                    .tint(avatar_tint(&row.name)),
                            )
                            .child(div().truncate().text_size(px(13.)).child(row.name.clone())),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(13.))
                            .text_color(status_color)
                            .truncate()
                            .child(row.status.clone()),
                    )
                    .child(actions),
            );
        }

        let footer_label = if pending {
            "Cancel sign-in"
        } else {
            "+  Add account"
        };

        div()
            .id("accounts-dialog")
            .role(Role::Dialog)
            .aria_label("Accounts")
            .key_context("AaAccountsDialog")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .flex()
            .flex_col()
            .size_full()
            .p(px(12.))
            .bg(c.panel)
            .font_family(theme.fonts.ui.clone())
            .text_size(px(13.))
            .text_color(c.ink)
            .child(table)
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(px(8.))
                    .mt(px(9.))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(px(12.))
                            .text_color(c.faint)
                            .truncate()
                            .child(self.model.notice.clone()),
                    )
                    .when(!self.model.is_demo && !pending, |this| {
                        this.child(
                            Button::new("acct-dlg-offline", "Continue offline")
                                .flat()
                                .color(c.faint)
                                .text_size(px(12.))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(AccountEvent::ContinueOffline)
                                })),
                        )
                    })
                    .child(
                        Button::new("acct-dlg-add", footer_label)
                            .padding_x(px(12.))
                            .on_click(cx.listener(|this, _, _, cx| {
                                if this.model.pending {
                                    cx.emit(AccountEvent::CancelSignIn);
                                } else {
                                    cx.emit(AccountEvent::AddAccount);
                                }
                            })),
                    ),
            )
    }
}
