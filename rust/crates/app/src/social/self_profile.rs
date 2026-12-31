//! Compact self profile popover anchored above the bottom-left identity bar
//! Compact popover (not a standalone window and no large action boxes).

use crate::{
    icons::{glyph, symbol},
    media,
    social::{
        emoji_text::{
            Who, activity_card, avatar_with_status, emoji_line, meta_row, profile_banner,
            section_heading, status_mark,
        },
        model::{
            self, AVAILABILITY_CHOICES, MAX_CUSTOM_STATUS, SelfProfileModel, availability_label,
            flag_badges, normalize_custom_status, user_status_to_presence,
        },
    },
    theme::theme,
    ui::{Button, text_field, tooltip},
};
use aaacord_types::{Id, UserStatus};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FontWeight, ImageSource,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, Role,
    SharedString, StatefulInteractiveElement as _, Styled as _, Window, anchored, deferred, div,
    img, prelude::FluentBuilder as _, px,
};
use gpui_component::input::InputState;

const WIDTH: f32 = 300.;
const QUICK_EMOJIS: [&str; 6] = ["✨", "🎨", "🎧", "☕", "🐾", "💜"];

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SelfProfileEvent {
    SetAvailability(UserStatus),
    SetCustomStatus {
        emoji: SharedString,
        text: SharedString,
    },
    ClearCustomStatus,
    StopListening,
    SwitchAccounts,
    CopyUserId(Id),
    Dismiss,
}

pub struct SelfProfileView {
    model: SelfProfileModel,
    status_menu_open: bool,
    custom_editor_open: bool,
    selected_emoji: SharedString,
    custom_input: Entity<InputState>,
    custom_error: Option<SharedString>,
}

impl EventEmitter<SelfProfileEvent> for SelfProfileView {}

impl SelfProfileView {
    pub fn new(model: SelfProfileModel, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let initial_text = model.custom_text.to_string();
        let initial_emoji: SharedString = model.custom_emoji.to_string().into();
        let custom_input = cx.new(|cx| {
            let mut input = InputState::new(window, cx).placeholder("What are you up to?");
            input.set_value(initial_text, window, cx);
            input
        });
        Self {
            model,
            status_menu_open: false,
            custom_editor_open: false,
            selected_emoji: initial_emoji,
            custom_input,
            custom_error: None,
        }
    }

    pub fn model(&self) -> &SelfProfileModel {
        &self.model
    }

    pub fn set_model(
        &mut self,
        model: SelfProfileModel,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.selected_emoji = model.custom_emoji.to_string().into();
        let text = model.custom_text.to_string();
        self.custom_input
            .update(cx, |input, cx| input.set_value(text, window, cx));
        self.model = model;
        cx.notify();
    }

    pub fn status_menu_open(&self) -> bool {
        self.status_menu_open
    }

    pub fn custom_editor_open(&self) -> bool {
        self.custom_editor_open
    }

    pub fn toggle_status_menu(&mut self, cx: &mut Context<Self>) {
        self.status_menu_open = !self.status_menu_open;
        if self.status_menu_open {
            self.custom_editor_open = false;
        }
        cx.notify();
    }

    pub fn toggle_custom_editor(&mut self, cx: &mut Context<Self>) {
        self.custom_editor_open = !self.custom_editor_open;
        if self.custom_editor_open {
            self.status_menu_open = false;
            self.custom_error = None;
        }
        cx.notify();
    }

    pub fn choose_availability(&mut self, status: UserStatus, cx: &mut Context<Self>) {
        self.model.availability = status;
        self.status_menu_open = false;
        cx.emit(SelfProfileEvent::SetAvailability(status));
        cx.notify();
    }

    pub fn choose_custom_emoji(&mut self, emoji: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.selected_emoji = emoji.into();
        self.custom_error = None;
        cx.notify();
    }

    pub fn set_custom_text(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let value = text.to_string();
        self.custom_input
            .update(cx, |input, cx| input.set_value(value, window, cx));
        self.custom_error = None;
        cx.notify();
    }

    pub fn save_custom_status(&mut self, cx: &mut Context<Self>) {
        let emoji = self.selected_emoji.to_string();
        let text = self.custom_input.read(cx).value().to_string();
        match normalize_custom_status(&emoji, &text) {
            Ok((clean_emoji, clean_text)) => {
                self.model.custom_emoji = clean_emoji.as_str().into();
                self.model.custom_text = clean_text.as_str().into();
                self.custom_editor_open = false;
                self.custom_error = None;
                cx.emit(SelfProfileEvent::SetCustomStatus {
                    emoji: clean_emoji.into(),
                    text: clean_text.into(),
                });
                cx.notify();
            }
            Err(reason) => {
                self.custom_error = Some(reason.into());
                cx.notify();
            }
        }
    }

    pub fn clear_custom_status(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.selected_emoji = "".into();
        self.model.custom_emoji = "".into();
        self.model.custom_text = "".into();
        self.custom_editor_open = false;
        self.custom_error = None;
        self.custom_input
            .update(cx, |input, cx| input.set_value("", window, cx));
        cx.emit(SelfProfileEvent::ClearCustomStatus);
        cx.notify();
    }

    fn menu_row(
        &self,
        id: &'static str,
        icon: AnyElement,
        label: &'static str,
        expanded: Option<bool>,
        on_click: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let c = theme(cx).colors;
        let chevron = match expanded {
            Some(true) => "\u{e70d}",
            _ => glyph::CHEVRON_RIGHT,
        };
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(label)
            .flex()
            .items_center()
            .w_full()
            .h(px(32.))
            .px(px(9.))
            .rounded(px(4.))
            .cursor_pointer()
            .hover(move |style| style.bg(c.hover))
            .on_click(cx.listener(move |this, _, window, cx| on_click(this, window, cx)))
            .child(
                div()
                    .w(px(18.))
                    .flex_none()
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .ml(px(7.))
                    .text_size(px(13.))
                    .text_color(c.ink)
                    .child(label),
            )
            .child(
                div()
                    .flex_none()
                    .text_color(c.faint)
                    .child(symbol(chevron, px(10.), cx)),
            )
            .into_any_element()
    }

    fn availability_submenu(&self, cx: &mut Context<Self>) -> AnyElement {
        let theme_snap = theme(cx).clone();
        let c = theme_snap.colors;
        let round = theme_snap.metrics.round_avatars;
        let current = self.model.availability;

        let rows: Vec<AnyElement> = AVAILABILITY_CHOICES
            .into_iter()
            .map(|choice| {
                let selected = choice == current;
                let label = availability_label(choice);
                let dot = status_mark(user_status_to_presence(choice), 10., round, c.panel, c);
                div()
                    .id(SharedString::from(format!("self-status-{label}")))
                    .role(Role::MenuItem)
                    .aria_label(label)
                    .flex()
                    .items_center()
                    .h(px(28.))
                    .px(px(8.))
                    .rounded(px(3.))
                    .bg(if selected {
                        c.selection
                    } else {
                        gpui::Hsla::transparent_black()
                    })
                    .cursor_pointer()
                    .hover(move |style| style.bg(c.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choose_availability(choice, cx);
                    }))
                    .child(dot)
                    .child(
                        div()
                            .flex_1()
                            .ml(px(8.))
                            .text_size(px(12.5))
                            .font_weight(if selected {
                                FontWeight::SEMIBOLD
                            } else {
                                FontWeight::NORMAL
                            })
                            .text_color(c.ink)
                            .child(label),
                    )
                    .into_any_element()
            })
            .collect();

        div()
            .id("self-availability-menu")
            .role(Role::Menu)
            .flex()
            .flex_col()
            .mt(px(3.))
            .mx(px(4.))
            .mb(px(4.))
            .p(px(3.))
            .rounded(px(5.))
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .children(rows)
            .into_any_element()
    }

    fn custom_status_editor(&self, window: &Window, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).colors;
        let text_len = self.custom_input.read(cx).value().chars().count();
        let selected_emoji = self.selected_emoji.to_string();

        let emoji_choices: Vec<AnyElement> = QUICK_EMOJIS
            .into_iter()
            .map(|token| {
                let is_selected = selected_emoji == token;
                let visual: AnyElement = match media::emoji(token, cx) {
                    Some(image) => img(ImageSource::Render(image))
                        .size(px(16.))
                        .into_any_element(),
                    None => div().text_size(px(13.)).child(token).into_any_element(),
                };
                div()
                    .id(SharedString::from(format!("self-emoji-{token}")))
                    .role(Role::Button)
                    .aria_label(token)
                    .flex_none()
                    .size(px(26.))
                    .rounded(px(4.))
                    .bg(if is_selected { c.selection } else { c.base })
                    .border_1()
                    .border_color(if is_selected { c.accent } else { c.line })
                    .flex()
                    .items_center()
                    .justify_center()
                    .cursor_pointer()
                    .hover(move |style| style.bg(c.hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.choose_custom_emoji(token, cx);
                    }))
                    .child(visual)
                    .into_any_element()
            })
            .collect();

        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .mt(px(3.))
            .mx(px(4.))
            .mb(px(4.))
            .p(px(8.))
            .rounded(px(5.))
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.))
                    .children(emoji_choices),
            )
            .child(text_field(
                &self.custom_input,
                "Custom status text",
                false,
                window,
                cx,
            ))
            .when_some(self.custom_error.clone(), |this, err| {
                this.child(div().text_size(px(11.)).text_color(c.danger).child(err))
            })
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.))
                            .child(
                                Button::new("self-custom-save", "Save")
                                    .primary()
                                    .height(px(24.))
                                    .padding_x(px(10.))
                                    .text_size(px(12.))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.save_custom_status(cx);
                                    })),
                            )
                            .child(
                                Button::new("self-custom-clear", "Clear")
                                    .flat()
                                    .height(px(24.))
                                    .padding_x(px(8.))
                                    .text_size(px(12.))
                                    .color(c.faint)
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.clear_custom_status(window, cx);
                                    })),
                            ),
                    )
                    .child(
                        div()
                            .text_size(px(11.))
                            .text_color(if text_len > MAX_CUSTOM_STATUS {
                                c.danger
                            } else {
                                c.faint
                            })
                            .child(format!("{text_len}/{MAX_CUSTOM_STATUS}")),
                    ),
            )
            .into_any_element()
    }
}

impl Render for SelfProfileView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme_snap = theme(cx).clone();
        let c = theme_snap.colors;
        let round = theme_snap.metrics.round_avatars;
        let status = self.model.presence_status();
        let custom_display = self.model.custom_display();
        let badges = if self.model.badges.is_empty() {
            flag_badges(self.model.flags)
        } else {
            self.model.badges.clone()
        };
        let user_id = self.model.id.clone();

        let banner = profile_banner(66., self.model.use_demo_banner, self.model.accent, cx);
        let portrait = avatar_with_status(
            Who {
                account: &self.model.id,
                name: &self.model.display_name,
                face: self.model.face.as_ref(),
            },
            72.,
            round,
            None,
            c.panel,
            cx,
        );
        let clickable_dot = div()
            .id("self-profile-status-dot")
            .role(Role::Button)
            .aria_label(availability_label(self.model.availability))
            .absolute()
            .right(px(if round { 0. } else { -2. }))
            .bottom(px(if round { 0. } else { -2. }))
            .p(px(if round { 3. } else { 2. }))
            .rounded(px(if round { 12. } else { 5. }))
            .bg(c.panel)
            .cursor_pointer()
            .tooltip(tooltip(availability_label(self.model.availability)))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_status_menu(cx)))
            .child(status_mark(status, 15., round, c.panel, c));

        let avatar_shell = div()
            .relative()
            .flex_none()
            .p(px(if round { 4. } else { 0. }))
            .rounded(px(if round { 40. } else { 8. }))
            .bg(if round {
                c.panel
            } else {
                gpui::Hsla::transparent_black()
            })
            .child(portrait)
            .child(clickable_dot);

        let bubble_text = if custom_display.is_empty() {
            "Set custom status".to_string()
        } else {
            custom_display
        };
        let bubble_color = if self.model.custom_display().is_empty() {
            c.faint
        } else {
            c.ink
        };
        let bubble_content = emoji_line(&bubble_text, px(12.), bubble_color, cx);
        let custom_bubble = div()
            .id("self-custom-bubble")
            .role(Role::Button)
            .aria_label("Edit custom status")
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
            .cursor_pointer()
            .hover(move |style| style.border_color(c.accent))
            .on_click(cx.listener(|this, _, _, cx| this.toggle_custom_editor(cx)))
            .child(bubble_content);

        let name_line = emoji_line(&self.model.display_name, px(20.), c.ink, cx)
            .font_weight(FontWeight::SEMIBOLD)
            .flex_1();
        let copy_btn = Button::glyph("self-copy-id", glyph::COPY, "Copy user ID")
            .width(px(26.))
            .height(px(26.))
            .glyph_size(px(13.))
            .color(c.faint)
            .on_click(cx.listener(move |_, _, _, cx| {
                cx.emit(SelfProfileEvent::CopyUserId(user_id.clone()));
            }));

        let meta = meta_row(
            "self",
            &self.model.handle,
            (&self.model.tag, self.model.tag_badge.as_ref()),
            &self.model.pronouns,
            &badges,
            &self.model.platforms,
            cx,
        );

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
                    .child(custom_bubble),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .mt(px(4.))
                    .child(name_line)
                    .child(copy_btn),
            )
            .child(meta);

        if !self.model.bio.is_empty() {
            body = body
                .child(section_heading("About Me", cx))
                .child(emoji_line(&self.model.bio, px(13.), c.ink, cx));
        }

        for (idx, activity) in self
            .model
            .activities
            .iter()
            .take(model::MAX_ACTIVITIES)
            .enumerate()
        {
            body = body.child(activity_card(
                &format!("self-activity-{idx}"),
                activity,
                self.model.now_ms,
                self.model.allow_images,
                Vec::new(),
                cx,
            ));
        }

        if let Some(name) = &self.model.listening_with {
            let line: SharedString = format!("Listening along with {name}").into();
            body = body.child(
                div()
                    .id("self-listening-along")
                    .flex()
                    .items_center()
                    .gap(px(8.))
                    .mt(px(9.))
                    .px(px(10.))
                    .py(px(7.))
                    .rounded(px(8.))
                    .bg(c.bar)
                    .border_1()
                    .border_color(c.line.opacity(0.4))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(px(12.))
                            .text_color(c.ink)
                            .child(line),
                    )
                    .child(
                        div().debug_selector(|| "self-stop-listening".into()).child(
                            Button::new("self-stop-listening", "Stop")
                                .compact()
                                .min_width(px(48.))
                                .on_click(cx.listener(|_, _, _, cx| {
                                    cx.emit(SelfProfileEvent::StopListening);
                                })),
                        ),
                    ),
            );
        }

        let status_dot_icon = status_mark(status, 12., true, c.bar, c).into_any_element();
        let status_row = self.menu_row(
            "self-set-status",
            status_dot_icon,
            "Set status",
            Some(self.status_menu_open),
            |this, _, cx| this.toggle_status_menu(cx),
            cx,
        );
        let status_submenu = self.status_menu_open.then(|| self.availability_submenu(cx));

        let custom_icon = div()
            .text_color(c.ink)
            .child(symbol(glyph::EMOJI, px(14.), cx))
            .into_any_element();
        let custom_row = self.menu_row(
            "self-edit-custom-status",
            custom_icon,
            "Custom status",
            Some(self.custom_editor_open),
            |this, _, cx| this.toggle_custom_editor(cx),
            cx,
        );
        let custom_editor = self
            .custom_editor_open
            .then(|| self.custom_status_editor(window, cx));

        let switch_icon = div()
            .text_color(c.ink)
            .child(symbol(glyph::CONTACT, px(14.), cx))
            .into_any_element();
        let switch_row = self.menu_row(
            "self-switch-accounts",
            switch_icon,
            "Switch accounts",
            None,
            |_, _, cx| cx.emit(SelfProfileEvent::SwitchAccounts),
            cx,
        );

        let menu_card = div()
            .flex()
            .flex_col()
            .m(px(12.))
            .p(px(3.))
            .rounded(px(7.))
            .bg(c.bar)
            .border_1()
            .border_color(c.line.opacity(0.4))
            .child(status_row)
            .children(status_submenu)
            .child(custom_row)
            .children(custom_editor)
            .child(switch_row);

        div()
            .id("self-profile-popover")
            .role(Role::Dialog)
            .aria_label("Self profile")
            .flex()
            .flex_col()
            .w(px(WIDTH))
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .rounded(px(6.))
            .overflow_hidden()
            .font_family(theme_snap.fonts.ui.clone())
            .text_size(theme_snap.metrics.ui_text)
            .text_color(c.ink)
            .on_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, _, cx| {
                if event.keystroke.key == "escape" {
                    cx.stop_propagation();
                    if this.status_menu_open {
                        this.status_menu_open = false;
                        cx.notify();
                    } else if this.custom_editor_open {
                        this.custom_editor_open = false;
                        cx.notify();
                    } else {
                        cx.emit(SelfProfileEvent::Dismiss);
                    }
                }
            }))
            .child(banner)
            .child(body)
            .child(menu_card)
    }
}

/// Anchors the self profile popover directly above the bottom-left identity position.
pub fn self_profile_popover(
    view: &Entity<SelfProfileView>,
    anchor_bottom_left: Point<Pixels>,
    dismiss: impl Fn(&mut Window, &mut App) + 'static,
) -> impl IntoElement {
    let view = view.clone();
    deferred(
        anchored()
            .anchor(gpui::Anchor::BottomLeft)
            .position(anchor_bottom_left)
            .snap_to_window_with_margin(px(6.))
            .child(
                div()
                    .occlude()
                    .on_mouse_down_out(move |_, window, cx| dismiss(window, cx))
                    .child(view),
            ),
    )
    .with_priority(3)
}
