//! Other-user profile popout:
//! display name title, username + server tag + badges + spaced platform icons,
//! Twemoji throughout statuses/bio, mutual servers & mutual friends side by side,
//! role chips, activity cards, and inline quick-message box at the bottom.

use crate::{
    icons::glyph,
    social::{
        emoji_text::{
            Who, activity_card, avatar_with_status, emoji_line, meta_row, profile_banner,
            section_heading,
        },
        model::{self, ProfileModel, flag_badges, validate_quick_message},
    },
    theme::{self, theme},
    ui::{Button, tooltip},
};
use aaacord_types::Id;
use gpui::{
    AnyElement, AppContext as _, Context, Entity, EventEmitter, Focusable as _, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Render, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::{Input, InputEvent, InputState};

const WIDTH: f32 = 320.;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProfileEvent {
    SendMessage {
        user_id: Id,
        text: SharedString,
    },
    AskToJoin {
        user_id: Id,
        app_id: Id,
    },
    ListenAlong {
        user_id: Id,
    },
    StopListening,
    OpenActivityButton {
        user_id: Id,
        app_id: Id,
        index: usize,
    },
    CopyUserId(Id),
    Close,
}

pub struct ProfileView {
    model: ProfileModel,
    message_input: Entity<InputState>,
    _subscription: Subscription,
}

impl EventEmitter<ProfileEvent> for ProfileView {}

impl ProfileView {
    pub fn new(model: ProfileModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let placeholder = format!("Message @{}", model.display_name());
        let message_input = cx.new(|cx| InputState::new(window, cx).placeholder(placeholder));
        let subscription = cx.subscribe_in(&message_input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.send_quick_message(window, cx);
            }
        });
        Self {
            model,
            message_input,
            _subscription: subscription,
        }
    }

    pub fn model(&self) -> &ProfileModel {
        &self.model
    }

    pub fn set_model(&mut self, model: ProfileModel, window: &mut Window, cx: &mut Context<Self>) {
        let placeholder = format!("Message @{}", model.display_name());
        self.message_input.update(cx, |input, cx| {
            input.set_placeholder(placeholder, window, cx);
        });
        self.model = model;
        cx.notify();
    }

    pub fn set_draft(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = text.to_string();
        self.message_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        cx.notify();
    }

    pub fn send_quick_message(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.model.can_message {
            return;
        }
        let raw = self.message_input.read(cx).value().to_string();
        let Some(text) = validate_quick_message(&raw) else {
            return;
        };
        let user_id = self.model.user.id.clone();
        self.message_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(ProfileEvent::SendMessage {
            user_id,
            text: text.into(),
        });
        cx.notify();
    }
}

impl Render for ProfileView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_snap = theme(cx).clone();
        let c = theme_snap.colors;
        let round = theme_snap.metrics.round_avatars;
        let display_name = self.model.display_name().to_string();
        let user_id = self.model.user.id.clone();
        let badges = if self.model.badges.is_empty() {
            flag_badges(self.model.user.flags)
        } else {
            self.model.badges.clone()
        };

        let face = crate::face::account(&self.model.user.id, &self.model.user.avatar);
        let banner = profile_banner(94., self.model.use_demo_banner, self.model.user.accent, cx);
        let portrait = avatar_with_status(
            Who {
                account: &self.model.user.id,
                name: &display_name,
                face: face.as_ref(),
            },
            72.,
            round,
            Some((self.model.status, 15.)),
            c.panel,
            cx,
        );
        let avatar_shell = div()
            .flex_none()
            .p(px(if round { 4. } else { 0. }))
            .rounded(px(if round { 40. } else { 8. }))
            .bg(if round {
                c.panel
            } else {
                gpui::Hsla::transparent_black()
            })
            .child(portrait);

        let custom_bubble = (!self.model.custom_status.is_empty()).then(|| {
            let content = emoji_line(&self.model.custom_status, px(12.), c.ink, cx);
            div()
                .flex_1()
                .min_w_0()
                .ml(px(8.))
                .mb(px(4.))
                .px(px(9.))
                .py(px(6.))
                .rounded(px(12.))
                .bg(c.bar)
                .border_1()
                .border_color(c.hover)
                .child(content)
        });

        let title_name = div()
            .flex()
            .items_center()
            .flex_1()
            .min_w_0()
            .gap(px(6.))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(px(20.))
                    .line_height(px(25.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(c.ink)
                    .child(emoji_line(&display_name, px(20.), c.ink, cx)),
            )
            .when(self.model.user.bot, |this| {
                this.child(
                    div()
                        .flex_none()
                        .px(px(5.))
                        .py(px(1.))
                        .rounded(px(4.))
                        .bg(c.selection)
                        .text_size(px(9.))
                        .line_height(px(12.))
                        .font_weight(FontWeight::BOLD)
                        .text_color(c.accent)
                        .child("BOT"),
                )
            });

        let copy_btn = Button::glyph("profile-copy-id", glyph::COPY, "Copy user ID")
            .width(px(26.))
            .height(px(26.))
            .glyph_size(px(13.))
            .color(c.faint)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(ProfileEvent::CopyUserId(user_id.clone()));
            }));

        let meta = meta_row(
            "profile",
            &self.model.user.handle,
            (
                &self.model.user.tag,
                crate::face::tag_badge(&self.model.user.tag_guild_id, &self.model.user.tag_badge)
                    .as_ref(),
            ),
            &self.model.user.pronouns,
            &badges,
            &self.model.platforms,
            cx,
        );

        let servers_label = self.model.mutual_servers_label();
        let friends_label = self.model.mutual_friends_label();
        let mutual_row = (servers_label.is_some() || friends_label.is_some()).then(|| {
            let servers_tip: SharedString = self
                .model
                .mutual_servers
                .iter()
                .map(|s| s.name.as_ref())
                .collect::<Vec<_>>()
                .join("\n")
                .into();
            let friends_tip: SharedString = self
                .model
                .mutual_friends
                .iter()
                .map(|f| f.as_ref())
                .collect::<Vec<_>>()
                .join("\n")
                .into();
            div()
                .flex()
                .items_center()
                .gap(px(12.))
                .mt(px(5.))
                .text_size(px(12.))
                .text_color(c.faint)
                .when_some(servers_label, |this, label| {
                    this.child(
                        div()
                            .id("profile-mutual-servers")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(!servers_tip.is_empty(), |d| d.tooltip(tooltip(servers_tip)))
                            .child(label),
                    )
                })
                .when_some(friends_label, |this, label| {
                    this.child(
                        div()
                            .id("profile-mutual-friends")
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .when(!friends_tip.is_empty(), |d| d.tooltip(tooltip(friends_tip)))
                            .child(label),
                    )
                })
        });

        let mut body = div()
            .flex()
            .flex_col()
            .px(px(14.))
            .mt(px(-42.))
            .child(
                div()
                    .flex()
                    .items_end()
                    .child(avatar_shell)
                    .children(custom_bubble),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .mt(px(4.))
                    .child(title_name)
                    .child(copy_btn),
            )
            .child(meta)
            .children(mutual_row);

        if !self.model.guild_nick.is_empty() && self.model.guild_nick.as_ref() != display_name {
            body = body.child(
                div()
                    .mt(px(4.))
                    .text_size(px(12.))
                    .text_color(c.faint)
                    .child(format!("Server nickname: {}", self.model.guild_nick)),
            );
        }

        let roles = self.model.sorted_roles();
        if !roles.is_empty() {
            let chips: Vec<AnyElement> = roles
                .into_iter()
                .map(|role| {
                    let dot_color = role
                        .color
                        .filter(|&v| v > 0 && v <= 0xff_ffff)
                        .map(|rgb| theme::readable(theme::color(rgb), c.hover, c.ink));
                    let mut chip = div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(px(5.))
                        .px(px(6.))
                        .py(px(2.))
                        .rounded(px(5.))
                        .bg(c.hover)
                        .text_size(px(11.))
                        .text_color(c.ink);
                    if !role.unicode_emoji.is_empty() {
                        chip = chip.child(emoji_line(&role.unicode_emoji, px(11.), c.ink, cx));
                    } else if let Some(color) = dot_color {
                        chip = chip.child(div().size(px(7.)).rounded(px(3.5)).bg(color));
                    }
                    chip.child(role.name.to_string()).into_any_element()
                })
                .collect();
            body = body.child(section_heading("Roles", cx)).child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(5.))
                    .mt(px(2.))
                    .children(chips),
            );
        }

        if !self.model.user.bio.is_empty() {
            body = body
                .child(section_heading("About Me", cx))
                .child(emoji_line(&self.model.user.bio, px(13.), c.ink, cx));
        }

        let show_actions = !self.model.user.bot && self.model.can_message;
        for (idx, activity) in self
            .model
            .activities
            .iter()
            .take(model::MAX_ACTIVITIES)
            .enumerate()
        {
            let mut actions: Vec<AnyElement> = Vec::new();
            if show_actions {
                if activity.joinable() {
                    let already_in = self
                        .model
                        .own_party_ids
                        .iter()
                        .any(|party| party == &activity.party_id);
                    let full = activity
                        .party_size
                        .is_some_and(|(cur, max)| max > 0 && cur >= max);
                    let btn_id = SharedString::from(format!("profile-activity-{idx}-join"));
                    let button = if already_in {
                        Button::new(btn_id, "Joined")
                            .compact()
                            .min_width(px(56.))
                            .disabled(true)
                    } else if full {
                        Button::new(btn_id, "Full")
                            .compact()
                            .min_width(px(56.))
                            .disabled(true)
                    } else {
                        let uid = self.model.user.id.clone();
                        let app_id: Id = activity.application_id.clone();
                        Button::new(btn_id, "Ask to join")
                            .primary()
                            .compact()
                            .min_width(px(56.))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ProfileEvent::AskToJoin {
                                    user_id: uid.clone(),
                                    app_id: app_id.clone(),
                                });
                            }))
                    };
                    let sel = format!("profile-activity-{idx}-join");
                    actions.push(
                        div()
                            .debug_selector(move || sel.clone())
                            .child(button)
                            .into_any_element(),
                    );
                }
                if activity.can_listen_along() {
                    let listening_here =
                        self.model.listening_to.as_ref() == Some(&self.model.user.id);
                    let btn_id = SharedString::from(format!("profile-activity-{idx}-listen"));
                    let button = if listening_here {
                        Button::new(btn_id, "Stop")
                            .compact()
                            .min_width(px(56.))
                            .on_click(cx.listener(|_, _, _, cx| {
                                cx.emit(ProfileEvent::StopListening);
                            }))
                    } else {
                        let uid = self.model.user.id.clone();
                        Button::new(btn_id, "Listen along")
                            .primary()
                            .compact()
                            .min_width(px(56.))
                            .on_click(cx.listener(move |_, _, _, cx| {
                                cx.emit(ProfileEvent::ListenAlong {
                                    user_id: uid.clone(),
                                });
                            }))
                    };
                    let sel = format!("profile-activity-{idx}-listen");
                    actions.push(
                        div()
                            .debug_selector(move || sel.clone())
                            .child(button)
                            .into_any_element(),
                    );
                }
                for (btn_idx, label) in activity.buttons.iter().take(2).enumerate() {
                    if label.trim().is_empty() {
                        continue;
                    }
                    let btn_id =
                        SharedString::from(format!("profile-activity-{idx}-btn-{btn_idx}"));
                    let sel = format!("profile-activity-{idx}-btn-{btn_idx}");
                    let text: SharedString = label.to_string().into();
                    let uid = self.model.user.id.clone();
                    let app_id: Id = activity.application_id.clone();
                    let disabled = app_id.is_empty();
                    actions.push(
                        div()
                            .debug_selector(move || sel.clone())
                            .child(
                                Button::new(btn_id, text.clone())
                                    .compact()
                                    .min_width(px(56.))
                                    .shrinks()
                                    .tooltip(text)
                                    .disabled(disabled)
                                    .on_click(cx.listener(move |_, _, _, cx| {
                                        cx.emit(ProfileEvent::OpenActivityButton {
                                            user_id: uid.clone(),
                                            app_id: app_id.clone(),
                                            index: btn_idx,
                                        });
                                    })),
                            )
                            .into_any_element(),
                    );
                }
            }
            body = body.child(activity_card(
                &format!("profile-activity-{idx}"),
                activity,
                self.model.now_ms,
                self.model.allow_images,
                actions,
                cx,
            ));
        }

        let composer = self.model.can_message.then(|| {
            let focused = self
                .message_input
                .read(cx)
                .focus_handle(cx)
                .is_focused(window);
            let label = format!("Message {display_name}");
            div().px(px(13.)).py(px(12.)).child(
                div()
                    .flex()
                    .items_center()
                    .h(px(32.))
                    .px(px(8.))
                    .bg(c.base)
                    .border_1()
                    .border_color(if focused { c.accent } else { c.line })
                    .rounded(px(4.))
                    .child(
                        div().flex_1().min_w_0().child(
                            Input::new(&self.message_input)
                                .appearance(false)
                                .aria_label(label)
                                .w_full()
                                .h(px(28.))
                                .px(px(0.))
                                .py(px(0.))
                                .text_size(px(13.))
                                .text_color(c.ink),
                        ),
                    )
                    .child(
                        Button::glyph("profile-send", glyph::SEND, "Send message")
                            .width(px(26.))
                            .height(px(26.))
                            .glyph_size(px(13.))
                            .color(c.faint)
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.send_quick_message(window, cx);
                            })),
                    ),
            )
        });

        div()
            .id("profile-popout")
            .role(Role::Dialog)
            .aria_label(SharedString::from(format!("{display_name} profile")))
            .flex()
            .flex_col()
            .w(px(WIDTH))
            .bg(c.panel)
            .overflow_hidden()
            .font_family(theme_snap.fonts.ui.clone())
            .text_size(theme_snap.metrics.ui_text)
            .text_color(c.ink)
            .on_key_down(cx.listener(|_, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    cx.emit(ProfileEvent::Close);
                }
            }))
            .child(banner)
            .child(body)
            .when_some(composer, |this, box_el| this.child(box_el))
            .when(!self.model.can_message, |this| this.pb(px(12.)))
    }
}
