//! Every widget in each state it can hold still, beside a chat that uses every inline style.

use crate::{
    art,
    chat_list::ChatList,
    demo,
    frame::Frame,
    icons::{Vector, audio, glyph, vector},
    theme::{self, Palette, palette_name, theme},
    ui::{
        Avatar, Button, ButtonKind, Checkbox, Dialog, DialogButton, Dropdown, DropdownEvent,
        MenuBar, MenuEntry, MenuItem, MenuProvider, Presence, ScrollSource, Scrollbar, Slider,
        Splitter, badge, disclosure_row, popover, progress, separator, tab, text_field,
        vertical_separator,
    },
};
use gpui::{
    App, AppContext as _, Axis, Context, Div, Entity, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, ParentElement as _, Pixels, Point, Render, ScrollHandle,
    SharedString, StatefulInteractiveElement as _, Styled as _, Subscription, Window, div,
    prelude::FluentBuilder as _, px,
};
use gpui_component::input::InputState;
use std::rc::Rc;

pub struct Gallery {
    focus: FocusHandle,
    chat: Entity<ChatList>,
    menu: Entity<MenuBar>,
    palette: Entity<Dropdown>,
    disabled_dropdown: Entity<Dropdown>,
    field: Entity<InputState>,
    empty_field: Entity<InputState>,
    scroll: ScrollHandle,
    checked: bool,
    volume: f32,
    selected_tab: usize,
    expanded: bool,
    split: Pixels,
    popover: Option<Point<Pixels>>,
    dialog: Option<(Entity<Dialog>, Subscription)>,
    active: Option<bool>,
    _palette_events: Subscription,
}

fn menu_titles() -> Vec<(&'static str, MenuProvider)> {
    let view = |cx: &App| -> Vec<MenuEntry> {
        vec![
            MenuItem::new("search", "Search")
                .glyph(glyph::SEARCH)
                .shortcut("Ctrl+F")
                .into(),
            MenuItem::new("members", "Members")
                .glyph(glyph::MEMBERS)
                .checked(true)
                .into(),
            MenuItem::new("compact", "Compact messages")
                .checked(!theme(cx).light)
                .into(),
            MenuEntry::Separator,
            MenuItem::new("theme", "Theme")
                .submenu(
                    Palette::ALL
                        .iter()
                        .map(|palette| {
                            MenuItem::new(palette_name(*palette), palette_name(*palette))
                                .checked(*palette == theme(cx).palette)
                                .into()
                        })
                        .collect(),
                )
                .into(),
            MenuItem::new("unavailable", "Unavailable action")
                .enabled(false)
                .into(),
        ]
    };
    let plain: MenuProvider = Rc::new(|_| vec![MenuItem::new("about", "About").into()]);
    vec![
        ("View", Rc::new(view)),
        ("Workspace", plain.clone()),
        ("Help", plain),
    ]
}

impl Gallery {
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let chat = cx.new(ChatList::new);
        let scale = window.scale_factor();
        let mut messages = demo::conversation(cx, scale).split_off(8);
        messages.extend(demo::styled(cx, scale));
        chat.update(cx, |chat, cx| chat.set_messages(messages, cx));
        let menu = cx.new(|cx| MenuBar::new(menu_titles(), window, cx));
        let current = Palette::ALL
            .iter()
            .position(|palette| *palette == theme(cx).palette)
            .unwrap_or(0);
        let palette = cx.new(|cx| {
            Dropdown::new(
                "Palette",
                Palette::ALL.iter().copied().map(palette_name),
                current,
                cx,
            )
        });
        let palette_events = cx.subscribe(&palette, |_, _, event: &DropdownEvent, cx| {
            let light = theme(cx).light;
            theme::set(cx, Palette::ALL[event.0.min(Palette::ALL.len() - 1)], light);
        });
        let disabled_dropdown =
            cx.new(|cx| Dropdown::new("Input device", ["Default device"], 0, cx).disabled(true));
        let field = cx.new(|cx| InputState::new(window, cx).default_value("Nightshift Studio"));
        let empty_field = cx.new(|cx| InputState::new(window, cx).placeholder("Server invite"));
        Self {
            focus,
            chat,
            menu,
            palette,
            disabled_dropdown,
            field,
            empty_field,
            scroll: ScrollHandle::new(),
            checked: true,
            volume: 65.,
            selected_tab: 0,
            expanded: true,
            split: px(130.),
            popover: None,
            dialog: None,
            active: None,
            _palette_events: palette_events,
        }
    }

    /// Draws the caption as focused or not regardless of the real window, for screenshots.
    pub fn assume_active(&mut self, active: bool) {
        self.active = Some(active);
    }

    pub fn menu_bar(&self) -> &Entity<MenuBar> {
        &self.menu
    }

    pub fn open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| {
            Dialog::new(
                "Leave server",
                "Leave Nightshift Studio? You will need a new invite to come back.",
                vec![
                    DialogButton::new("leave", "Leave", ButtonKind::Danger),
                    DialogButton::new("cancel", "Cancel", ButtonKind::Normal),
                ],
                1,
                window,
                cx,
            )
        });
        let events = cx.subscribe(&dialog, |this, _, _, cx| {
            this.dialog = None;
            cx.notify();
        });
        self.dialog = Some((dialog, events));
        cx.notify();
    }

    pub fn open_popover(&mut self, position: Point<Pixels>, cx: &mut Context<Self>) {
        self.popover = Some(position);
        cx.notify();
    }

    fn buttons(&self, cx: &mut Context<Self>) -> Div {
        let row = || div().flex().items_center().gap(px(6.));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                row()
                    .child(Button::new("normal", "Button"))
                    .child(Button::new("primary", "Primary").primary())
                    .child(Button::new("danger", "Danger").danger())
                    .child(Button::new("flat", "Flat").flat())
                    .child(Button::glyph("glyph", glyph::SETTINGS, "Settings"))
                    .child(Button::glyph("toggled", glyph::PIN, "Pinned").toggled(true)),
            )
            .child(
                row()
                    .child(Button::new("normal-off", "Button").disabled(true))
                    .child(
                        Button::new("primary-off", "Primary")
                            .primary()
                            .disabled(true),
                    )
                    .child(Button::new("danger-off", "Danger").danger().disabled(true))
                    .child(Button::new("flat-off", "Flat").flat().disabled(true))
                    .child(
                        Button::glyph("glyph-off", glyph::SETTINGS, "Settings, unavailable")
                            .disabled(true),
                    ),
            )
            .child(
                row()
                    .child(
                        Button::new("open-dialog", "Dialog…").on_click(
                            cx.listener(|this, _, window, cx| this.open_dialog(window, cx)),
                        ),
                    )
                    .child(
                        Button::new("open-popover", "Popover…").on_click(cx.listener(
                            |this, event: &gpui::ClickEvent, _, cx| {
                                this.open_popover(event.position(), cx)
                            },
                        )),
                    )
                    .child(
                        Button::new("light", "Light / dark")
                            .on_click(|_, window, cx| theme::toggle_light(window, cx)),
                    ),
            )
    }

    fn controls(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let c = theme(cx).colors;
        let weak = cx.entity().downgrade();
        let change_check = weak.clone();
        let change_volume = weak.clone();
        let row = || div().flex().items_center().gap(px(10.));
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                row()
                    .child(
                        Checkbox::new("checked", "Compact messages", self.checked).on_change(
                            move |value, _, cx| {
                                let _ = change_check.update(cx, |this, cx| {
                                    this.checked = value;
                                    cx.notify();
                                });
                            },
                        ),
                    )
                    .child(Checkbox::new("unchecked", "Unchecked", false))
                    .child(Checkbox::new("off", "Off", true).disabled(true)),
            )
            .child(
                row()
                    .child(
                        Slider::new("volume", "Volume", self.volume, 0.0..=100.)
                            .step(5.)
                            .on_change(move |value, _, cx| {
                                let _ = change_volume.update(cx, |this, cx| {
                                    this.volume = value;
                                    cx.notify();
                                });
                            }),
                    )
                    .child(
                        Slider::new("volume-off", "Volume, unavailable", 30., 0.0..=100.)
                            .disabled(true),
                    )
                    .child(progress(
                        "upload",
                        "Upload",
                        self.volume / 100.,
                        px(120.),
                        None,
                        cx,
                    ))
                    .child(progress(
                        "failed",
                        "Failed upload",
                        0.4,
                        px(60.),
                        Some(c.danger),
                        cx,
                    )),
            )
            .child(
                row()
                    .child(self.palette.clone())
                    .child(self.disabled_dropdown.clone()),
            )
            .child(
                row()
                    .child(div().w(px(150.)).child(text_field(
                        &self.field,
                        "Server name",
                        false,
                        window,
                        cx,
                    )))
                    .child(div().w(px(150.)).child(text_field(
                        &self.empty_field,
                        "Invite",
                        false,
                        window,
                        cx,
                    )))
                    .child(div().w(px(110.)).child(text_field(
                        &self.empty_field,
                        "Invite, unavailable",
                        true,
                        window,
                        cx,
                    ))),
            )
    }

    fn pictures(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let pixels = (29. * window.scale_factor()).round() as u32;
        let c = theme(cx).colors;
        let people = [
            ("Mika", Presence::Online, false),
            ("nico", Presence::Idle, false),
            ("Tess", Presence::DoNotDisturb, true),
            ("Rowan", Presence::Offline, true),
        ];
        let mut row = div().flex().items_center().gap(px(8.));
        for (name, presence, round) in people {
            let picture = art::portrait(cx, name, pixels);
            row = row.child(
                Avatar::new(name, px(29.))
                    .image(picture)
                    .round(round)
                    .presence(Some(presence)),
            );
        }
        row.child(Avatar::new("Zed", px(29.)).tint(theme(cx).name_color(4)))
            .child(badge(1, cx))
            .child(badge(27, cx))
            .child(badge(4321, cx))
            .child(div().h(px(22.)).child(vertical_separator(cx)))
            .child(vector(Vector::Hash, px(14.), px(14.), c.ink))
            .child(vector(Vector::Voice, px(14.), px(14.), c.ink))
            .child(vector(Vector::Server, px(14.), px(14.), c.ink))
            .child(audio(Vector::Microphone, false, px(17.), cx))
            .child(audio(Vector::Microphone, true, px(17.), cx))
            .child(audio(Vector::Headphones, false, px(17.), cx))
            .child(audio(Vector::Headphones, true, px(17.), cx))
    }

    fn rows(&self, window: &Window, cx: &mut Context<Self>) -> Div {
        let c = theme(cx).colors;
        let weak = cx.entity().downgrade();
        let toggle = weak.clone();
        let split = weak.clone();
        let hash = |cx: &App| vector(Vector::Hash, px(14.), px(14.), theme(cx).colors.ink);
        let server = vector(Vector::Server, px(14.), px(14.), c.ink);
        let picture = art::portrait(cx, "Tess", (16. * window.scale_factor()).round() as u32);

        let tree = div()
            .w(self.split)
            .flex_none()
            .flex()
            .flex_col()
            .bg(c.panel)
            .child(
                disclosure_row("g-header", "Studio")
                    .header()
                    .expanded(self.expanded)
                    .icon(server)
                    .on_activate(move |_, cx| {
                        let _ = toggle.update(cx, |this, cx| {
                            this.expanded = !this.expanded;
                            cx.notify();
                        });
                    }),
            )
            .when(self.expanded, |tree| {
                tree.child(
                    disclosure_row("g-active", "pixel-art")
                        .icon(hash(cx))
                        .active(true)
                        .on_activate(|_, _| {}),
                )
                .child(
                    disclosure_row("g-unread", "general")
                        .icon(hash(cx))
                        .badge(3)
                        .on_activate(|_, _| {}),
                )
                .child(
                    disclosure_row("g-person", "Tess")
                        .icon(Avatar::new("Tess", px(16.)).image(picture))
                        .faint(true)
                        .trailing(audio(Vector::Microphone, true, px(14.), cx))
                        .on_activate(|_, _| {}),
                )
                .child(
                    disclosure_row("g-off", "locked")
                        .icon(hash(cx))
                        .disabled(true),
                )
            });

        let list = div()
            .relative()
            .flex_1()
            .h(px(128.))
            .border_1()
            .border_color(c.line)
            .child(
                div()
                    .id("scroll-sample")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .px(px(8.))
                    .py(px(4.))
                    .text_size(px(12.))
                    .children((1..=30).map(|n| SharedString::from(format!("Scrollable row {n}")))),
            )
            .child(Scrollbar::new(
                "sample-scrollbar",
                ScrollSource::Area(self.scroll.clone()),
            ));

        let tabs = ["#pixel-art", "Mika", "#graphics"]
            .into_iter()
            .enumerate()
            .map(|(index, label)| {
                let weak = weak.clone();
                tab(("g-tab", index), label, self.selected_tab == index)
                    .unread(if index == 2 { 2 } else { 0 })
                    .disabled(index == 1)
                    .on_select(move |_, cx| {
                        let _ = weak.update(cx, |this, cx| {
                            this.selected_tab = index;
                            cx.notify();
                        });
                    })
            });

        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(
                div()
                    .flex()
                    .h(px(33.))
                    .bg(c.base)
                    .overflow_hidden()
                    .children(tabs.collect::<Vec<_>>()),
            )
            .child(separator(cx))
            .child(
                div()
                    .flex()
                    .h(px(128.))
                    .child(tree)
                    .child(Splitter::new(
                        "g-splitter",
                        "Resize sample tree",
                        Axis::Horizontal,
                        move |delta, _, cx| {
                            let _ = split.update(cx, |this, cx| {
                                this.split = (this.split + delta).clamp(px(90.), px(200.));
                                cx.notify();
                            });
                        },
                    ))
                    .child(list),
            )
    }
}

fn heading(text: &'static str, cx: &App) -> Div {
    div()
        .text_size(px(11.))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(theme(cx).colors.faint)
        .child(text)
}

impl Render for Gallery {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let widgets = div()
            .id("widgets")
            .flex()
            .flex_col()
            .flex_none()
            .w(px(500.))
            .h_full()
            .overflow_y_scroll()
            .p(px(10.))
            .gap(px(8.))
            .child(heading("BUTTONS", cx))
            .child(self.buttons(cx))
            .child(heading(
                "CHECKBOXES, SLIDERS, PROGRESS, DROPDOWNS, TEXT FIELDS",
                cx,
            ))
            .child(self.controls(window, cx))
            .child(heading("AVATARS, BADGES, ICONS", cx))
            .child(self.pictures(window, cx))
            .child(heading("TABS, TREE ROWS, SPLITTER, SCROLLBAR", cx))
            .child(self.rows(window, cx));
        let popover_layer = self.popover.map(|position| {
            let weak = cx.entity().downgrade();
            popover(
                "sample-popover",
                "Member profile",
                position,
                div()
                    .w(px(200.))
                    .p(px(8.))
                    .flex()
                    .flex_col()
                    .gap(px(6.))
                    .child(div().font_weight(FontWeight::SEMIBOLD).child("Mika"))
                    .child(
                        div()
                            .text_color(c.faint)
                            .text_size(px(12.))
                            .child("Artist · online"),
                    )
                    .child(Button::new("popover-message", "Message").primary())
                    .into_any_element(),
                move |_, cx| {
                    let _ = weak.update(cx, |this, cx| {
                        this.popover = None;
                        cx.notify();
                    });
                },
                cx,
            )
        });
        let body = div()
            .flex()
            .flex_col()
            .size_full()
            .child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(27.))
                    .bg(c.bar)
                    .border_b_1()
                    .border_color(c.line)
                    .child(self.menu.clone()),
            )
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_h_0()
                    .child(widgets)
                    .child(div().w(px(1.)).h_full().bg(c.line))
                    .child(div().flex_1().min_w_0().h_full().child(self.chat.clone())),
            )
            .children(popover_layer)
            .when_some(self.dialog.as_ref(), |this, (dialog, _)| {
                this.child(dialog.clone())
            });
        let scale = window.scale_factor();
        let mut frame = Frame::new("Houki widgets", &self.focus, body)
            .icon(art::icon(cx, (16. * scale).round() as u32));
        if let Some(active) = self.active {
            frame = frame.active(active);
        }
        frame
    }
}
