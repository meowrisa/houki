//! What a message shows under its text: files, pictures, cards, app components and the
//! covers over hidden ones. Plain data here; `chat_list` owns the state and events.

use crate::{
    chat_list::{ChatEvent, ChatList},
    icons::{Vector, glyph, symbol, vector},
    media::{self, Source},
    messages::inline::{self, RowMedia},
    rich_text::{Link, OnLink, RichContent, RichText, Selection},
    theme::Theme,
    ui::Button,
    video::Location,
};
use aaacord_types::Id;
use gpui::{
    AnyElement, App, CursorStyle, Entity, FontWeight, Hsla, ImageSource, InteractiveElement as _,
    IntoElement, ObjectFit, ParentElement as _, Role, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, WeakEntity, div, img,
    prelude::FluentBuilder as _, px, rgb,
};
use std::{collections::HashSet, rc::Rc, sync::Arc};

#[derive(Clone, Debug)]
pub enum Part {
    /// One selectable block of rich text.
    Text(Arc<RichContent>),
    File(FileChip),
    Media(MediaBox),
    /// An embed or an app container.
    Card {
        bar: Bar,
        parts: Vec<Part>,
    },
    /// Text with a thumbnail or button to its right.
    Section {
        body: Vec<Part>,
        side: Vec<Part>,
    },
    /// Inline embed fields, side by side while they fit.
    Columns(Vec<Vec<Part>>),
    Controls(Vec<Control>),
    Rule {
        line: bool,
        wide: bool,
    },
    /// Covered until the reader asks. Nothing inside is drawn, named or copied.
    Hidden {
        /// Unique within the message and changes when what is covered changes.
        key: SharedString,
        label: &'static str,
        parts: Vec<Part>,
    },
    /// A faint line such as `sticker · Wave`.
    Note(SharedString),
    /// A game invite, listen-along invite, or join request card.
    Invite(InviteCard),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InviteAction {
    Join { user_id: Id, app_id: Id },
    ListenAlong { user_id: Id },
    StopListening,
    Invite { app_id: Id },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InviteButton {
    /// An active button that dispatches `action`.
    Active {
        label: SharedString,
        action: InviteAction,
    },
    /// A disabled button such as "Joined", "Full", "Joining…", or "Sent".
    Disabled(SharedString),
    /// Muted status text without an active button ("Ended", "Invite sent", "Request sent").
    Muted(SharedString),
}

#[derive(Clone, Debug)]
pub struct InviteCard {
    /// Application icon on Discord's CDN when available and images are allowed.
    pub icon: Option<Source>,
    /// True for Listen along cards so the fallback uses headphones.
    pub listen: bool,
    pub subtitle: &'static str,
    pub title: SharedString,
    pub party: Option<SharedString>,
    pub button: InviteButton,
}

/// The colored edge of a card.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bar {
    None,
    Accent,
    Color(u32),
}

#[derive(Clone, Debug)]
pub struct FileChip {
    pub name: SharedString,
    pub note: SharedString,
    /// The address a click asks to open.
    pub link: Option<SharedString>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MediaKind {
    Picture,
    Video,
    Gif,
    /// A looping video shown with the GIF badge.
    GifVideo,
    Sticker,
}

#[derive(Clone, Debug)]
pub struct MediaBox {
    pub kind: MediaKind,
    pub name: SharedString,
    pub width: f32,
    pub height: f32,
    /// A local file.
    pub source: Option<Source>,
    /// Somewhere else, already checked against the hosts media may come from.
    pub remote: Option<SharedString>,
    /// Unique within the message while it shows the same media.
    pub key: SharedString,
    /// Loads and plays without being asked: `Settings::remote_images` without low data.
    pub auto: bool,
    /// An attachment picture, which the viewer can step through.
    pub browse: bool,
}

impl MediaBox {
    pub(crate) fn location(&self) -> Location {
        match (&self.source, &self.remote) {
            (Some(Source::File(path)), _) => Location::Local(path.clone()),
            (_, Some(address)) => Location::Remote(address.clone()),
            _ => Location::Missing,
        }
    }

    pub(crate) fn is_video(&self) -> bool {
        matches!(self.kind, MediaKind::Video | MediaKind::GifVideo)
    }

    /// A picture that may move: a GIF by its kind or its file name.
    pub(crate) fn is_animated(&self) -> bool {
        let gif = |address: &str| {
            let path = address.split(['?', '#']).next().unwrap_or("");
            path.to_ascii_lowercase().ends_with(".gif")
        };
        !self.is_video()
            && (self.kind == MediaKind::Gif
                || match self.location() {
                    Location::Local(path) => path.to_str().is_some_and(gif),
                    Location::Remote(address) => gif(&address),
                    Location::Missing => false,
                })
    }
}

/// Every media box in reading order, with whether it is under a cover. A closed cover
/// keeps what is under it out.
pub(crate) fn boxes(
    parts: &[Part],
    open: &dyn Fn(&SharedString) -> bool,
    visit: &mut dyn FnMut(&MediaBox, bool),
) {
    fn walk(
        parts: &[Part],
        covered: bool,
        open: &dyn Fn(&SharedString) -> bool,
        visit: &mut dyn FnMut(&MediaBox, bool),
    ) {
        for part in parts {
            match part {
                Part::Media(media) => visit(media, covered),
                Part::Card { parts, .. } => walk(parts, covered, open, visit),
                Part::Section { body, side } => {
                    walk(body, covered, open, visit);
                    walk(side, covered, open, visit);
                }
                Part::Columns(columns) => {
                    for column in columns {
                        walk(column, covered, open, visit);
                    }
                }
                Part::Hidden { key, parts, .. } if open(key) => walk(parts, true, open, visit),
                _ => {}
            }
        }
    }
    walk(parts, false, open, visit);
}

/// What is under the cover `key`, wherever it sits.
pub(crate) fn under<'a>(parts: &'a [Part], key: &SharedString) -> Option<&'a [Part]> {
    parts.iter().find_map(|part| match part {
        Part::Hidden { key: at, parts, .. } if at == key => Some(parts.as_slice()),
        Part::Hidden { parts, .. } | Part::Card { parts, .. } => under(parts, key),
        Part::Section { body, side } => under(body, key).or_else(|| under(side, key)),
        Part::Columns(columns) => columns.iter().find_map(|column| under(column, key)),
        _ => None,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ControlKind {
    Primary,
    Secondary,
    Success,
    Danger,
    Link,
    Premium,
    Select,
}

#[derive(Clone, Debug)]
pub struct Control {
    pub kind: ControlKind,
    pub label: SharedString,
    pub emoji: Option<SharedString>,
    /// Where a link button leads. Buttons without one are disabled offline.
    pub link: Option<SharedString>,
}

/// Visits every text block in the order it is numbered. Block 0 is the body, so parts
/// start at 1. `visible` is false for text under a cover that is still closed; hidden
/// blocks keep their numbers so revealing does not renumber what follows.
pub fn walk_text<'a>(
    parts: &'a [Part],
    block: &mut u32,
    visible: bool,
    revealed: &dyn Fn(&SharedString) -> bool,
    visit: &mut dyn FnMut(u32, &'a Arc<RichContent>, bool),
) {
    for part in parts {
        match part {
            Part::Text(content) => {
                *block += 1;
                visit(*block, content, visible);
            }
            Part::Card { parts, .. } => walk_text(parts, block, visible, revealed, visit),
            Part::Section { body, side } => {
                walk_text(body, block, visible, revealed, visit);
                walk_text(side, block, visible, revealed, visit);
            }
            Part::Columns(columns) => {
                for column in columns {
                    walk_text(column, block, visible, revealed, visit);
                }
            }
            Part::Hidden { key, parts, .. } => {
                walk_text(parts, block, visible && revealed(key), revealed, visit)
            }
            _ => {}
        }
    }
}

/// Every cover key, so all of them can be opened at once.
pub fn covers(parts: &[Part], keys: &mut Vec<SharedString>) {
    for part in parts {
        match part {
            Part::Card { parts, .. } => covers(parts, keys),
            Part::Section { body, side } => {
                covers(body, keys);
                covers(side, keys);
            }
            Part::Columns(columns) => columns.iter().for_each(|column| covers(column, keys)),
            Part::Hidden { key, parts, .. } => {
                keys.push(key.clone());
                covers(parts, keys);
            }
            _ => {}
        }
    }
}

/// What a screen reader says for the parts that are showing.
pub fn spoken(parts: &[Part], revealed: &dyn Fn(&SharedString) -> bool, out: &mut String) {
    for part in parts {
        match part {
            Part::Text(content) => {
                out.push(' ');
                out.push_str(&content.copy(0..content.len(), &HashSet::new()));
            }
            Part::File(file) => out.push_str(&format!(" File {}.", file.name)),
            Part::Media(media) => out.push_str(&format!(" {} {}.", noun(media.kind), media.name)),
            Part::Card { parts, .. } => spoken(parts, revealed, out),
            Part::Section { body, side } => {
                spoken(body, revealed, out);
                spoken(side, revealed, out);
            }
            Part::Columns(columns) => {
                columns
                    .iter()
                    .for_each(|column| spoken(column, revealed, out));
            }
            Part::Controls(controls) => {
                for control in controls {
                    out.push_str(&format!(" Button {}.", control.label));
                }
            }
            Part::Hidden { key, parts, .. } => {
                if revealed(key) {
                    spoken(parts, revealed, out);
                } else {
                    out.push_str(" Spoiler.");
                }
            }
            Part::Note(note) => out.push_str(&format!(" {note}.")),
            Part::Invite(card) => {
                out.push_str(&format!(" {}. {}.", card.subtitle, card.title));
                if let Some(party) = &card.party {
                    out.push_str(&format!(" {party}."));
                }
                let action = match &card.button {
                    InviteButton::Active { label, .. }
                    | InviteButton::Disabled(label)
                    | InviteButton::Muted(label) => label,
                };
                out.push_str(&format!(" {action}."));
            }
            Part::Rule { .. } => {}
        }
    }
}

pub(crate) fn noun(kind: MediaKind) -> &'static str {
    match kind {
        MediaKind::Picture => "Image",
        MediaKind::Video => "Video",
        MediaKind::Gif | MediaKind::GifVideo => "GIF",
        MediaKind::Sticker => "Sticker",
    }
}

/// What drawing the parts of one row needs.
pub(crate) struct PartPainter<'a> {
    pub theme: &'a Rc<Theme>,
    pub owner: &'a WeakEntity<ChatList>,
    pub selection: &'a Entity<Selection>,
    pub on_link: &'a OnLink,
    pub message: &'a SharedString,
    pub row: i64,
    pub opened: &'a dyn Fn(&SharedString) -> bool,
    /// The last text block number used.
    pub block: u32,
    /// The widest a card may be.
    pub card_width: f32,
    /// The players and requests of this row.
    pub media: &'a RowMedia,
    /// Inside a cover the reader opened.
    pub revealed: bool,
    /// Distinguishes elements of the same kind within the row.
    pub serial: usize,
}

impl PartPainter<'_> {
    fn id(&mut self, name: &'static str) -> (&'static str, usize) {
        self.serial += 1;
        (name, self.serial)
    }

    pub fn parts(&mut self, parts: &[Part], cx: &mut App) -> Vec<AnyElement> {
        parts.iter().map(|part| self.part(part, cx)).collect()
    }

    fn column(&mut self, parts: &[Part], cx: &mut App) -> gpui::Div {
        let children = self.parts(parts, cx);
        div().flex().flex_col().min_w_0().children(children)
    }

    fn part(&mut self, part: &Part, cx: &mut App) -> AnyElement {
        let c = self.theme.colors;
        match part {
            Part::Text(content) => {
                self.block += 1;
                let text = RichText::new(
                    content.clone(),
                    self.selection.clone(),
                    self.row,
                    self.block,
                )
                .theme(self.theme.clone())
                .on_link(self.on_link.clone());
                div().w_full().mt(px(4.)).child(text).into_any_element()
            }
            Part::File(file) => self.file(file, cx),
            Part::Media(media) => {
                let id = self.id("media");
                inline::element(
                    self.theme,
                    self.owner,
                    self.media,
                    media,
                    self.revealed,
                    id,
                    cx,
                )
            }
            Part::Card { bar, parts } => {
                let color: Option<Hsla> = match bar {
                    Bar::None => None,
                    Bar::Accent => Some(c.accent),
                    Bar::Color(value) => Some(rgb(*value).into()),
                };
                let body = self
                    .column(parts, cx)
                    .flex_1()
                    .px(px(11.))
                    .pt(px(6.))
                    .pb(px(10.));
                div()
                    .flex()
                    .mt(px(5.))
                    .mb(px(1.))
                    .max_w(px(self.card_width))
                    .self_start()
                    .overflow_hidden()
                    .bg(c.bar)
                    .border_1()
                    .border_color(c.line)
                    .rounded(px(7.))
                    .children(color.map(|color| {
                        div()
                            .flex_none()
                            .w(px(4.))
                            .rounded_tl(px(6.))
                            .rounded_bl(px(6.))
                            .bg(color)
                    }))
                    .child(body)
                    .into_any_element()
            }
            Part::Section { body, side } => {
                let body = self.column(body, cx).flex_1();
                let side = self
                    .column(side, cx)
                    .flex_none()
                    .ml(px(12.))
                    .max_w(px(160.));
                div().flex().child(body).child(side).into_any_element()
            }
            Part::Columns(columns) => {
                let columns: Vec<_> = columns
                    .iter()
                    .map(|column| {
                        self.column(column, cx)
                            .min_w(px(110.))
                            .max_w(px(180.))
                            .mr(px(12.))
                    })
                    .collect();
                div()
                    .flex()
                    .flex_wrap()
                    .children(columns)
                    .into_any_element()
            }
            Part::Controls(controls) => {
                let controls: Vec<_> = controls
                    .iter()
                    .map(|control| self.control(control, cx))
                    .collect();
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.))
                    .mt(px(5.))
                    .children(controls)
                    .into_any_element()
            }
            Part::Rule { line, wide } => div()
                .w_full()
                .h(px(if *line { 1. } else { 0. }))
                .mt(px(if *wide { 12. } else { 6. }))
                .mb(px(3.))
                .bg(c.line)
                .into_any_element(),
            Part::Hidden { key, label, parts } => {
                if (self.opened)(key) {
                    let outer = std::mem::replace(&mut self.revealed, true);
                    let column = self.column(parts, cx);
                    self.revealed = outer;
                    return column.into_any_element();
                }
                // The blocks underneath keep their numbers.
                walk_text(parts, &mut self.block, false, &|_| false, &mut |_, _, _| {});
                let (owner, message, key) = (self.owner.clone(), self.message.clone(), key.clone());
                let id = self.id("cover");
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(*label)
                    .focusable()
                    .tab_index(0)
                    .self_start()
                    .mt(px(4.))
                    .px(px(7.))
                    .py(px(3.))
                    .bg(c.base)
                    .text_color(c.accent)
                    .text_size(px(12.))
                    .line_height(px(16.))
                    .cursor(CursorStyle::PointingHand)
                    .hover(move |style| style.bg(c.hover))
                    .focus_visible(move |style| style.bg(c.selection))
                    .on_click(move |_, _, cx| {
                        let _ = owner.update(cx, |list, cx| {
                            list.open_cover(message.clone(), key.clone(), cx)
                        });
                    })
                    .child(*label)
                    .into_any_element()
            }
            Part::Note(note) => div()
                .mt(px(4.))
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(c.faint)
                .child(note.clone())
                .into_any_element(),
            Part::Invite(card) => self.invite(card, cx),
        }
    }

    fn invite(&mut self, card: &InviteCard, cx: &mut App) -> AnyElement {
        let c = self.theme.colors;
        let icon = card
            .icon
            .as_ref()
            .and_then(|source| media::get(source, cx))
            .map(|image| {
                img(ImageSource::Render(image))
                    .size(px(40.))
                    .rounded(px(6.))
                    .object_fit(ObjectFit::Cover)
                    .flex_none()
                    .into_any_element()
            })
            .unwrap_or_else(|| {
                let glyph_el = if card.listen {
                    vector(Vector::Headphones, px(18.), px(18.), c.faint).into_any_element()
                } else {
                    div()
                        .text_color(c.faint)
                        .child(symbol("\u{e768}", px(16.), cx))
                        .into_any_element()
                };
                div()
                    .flex_none()
                    .size(px(40.))
                    .rounded(px(6.))
                    .bg(c.hover)
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(glyph_el)
                    .into_any_element()
            });

        let btn_id = self.id("invite-action");
        let owner = self.owner.clone();
        let message = self.message.clone();
        let trailing: AnyElement = match &card.button {
            InviteButton::Active { label, action } => {
                let action = action.clone();
                Button::new(btn_id, label.clone())
                    .primary()
                    .compact()
                    .min_width(px(64.))
                    .on_click(move |_, _, cx| {
                        let _ = owner.update(cx, |_, cx| {
                            cx.emit(ChatEvent::InviteAction {
                                id: message.clone(),
                                action: action.clone(),
                            });
                        });
                    })
                    .into_any_element()
            }
            InviteButton::Disabled(label) => Button::new(btn_id, label.clone())
                .compact()
                .min_width(px(64.))
                .disabled(true)
                .into_any_element(),
            InviteButton::Muted(label) => div()
                .flex_none()
                .px(px(6.))
                .text_size(px(12.))
                .line_height(px(16.))
                .text_color(c.faint)
                .child(label.clone())
                .into_any_element(),
        };

        div()
            .flex()
            .items_center()
            .gap(px(10.))
            .mt(px(5.))
            .mb(px(1.))
            .max_w(px(self.card_width.min(380.)))
            .self_start()
            .px(px(10.))
            .py(px(8.))
            .bg(c.bar)
            .border_1()
            .border_color(c.line)
            .rounded(px(7.))
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(11.))
                            .line_height(px(14.))
                            .text_color(c.faint)
                            .child(card.subtitle),
                    )
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(px(13.))
                            .line_height(px(17.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(c.ink)
                            .child(card.title.clone()),
                    )
                    .when_some(card.party.clone(), |this, party| {
                        this.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_size(px(11.))
                                .line_height(px(14.))
                                .text_color(c.faint)
                                .child(party),
                        )
                    }),
            )
            .child(
                div()
                    .flex_none()
                    .block_mouse_except_scroll()
                    .child(trailing),
            )
            .into_any_element()
    }

    fn file(&mut self, file: &FileChip, cx: &mut App) -> AnyElement {
        let c = self.theme.colors;
        let text: SharedString = if file.note.is_empty() {
            file.name.clone()
        } else {
            format!("{}   ·   {}", file.name, file.note).into()
        };
        let link = file.link.clone();
        let saves = link.is_some();
        let owner = self.owner.clone();
        let name = self.id("file");
        let save = self.id("save");
        div()
            .flex()
            .self_start()
            .items_center()
            .mt(px(3.))
            .max_w(px(560.))
            .min_h(px(24.))
            .bg(c.bar)
            .text_size(px(12.))
            .line_height(px(16.))
            .child(
                div()
                    .id(name)
                    .min_w_0()
                    .px(px(6.))
                    .py(px(2.))
                    .truncate()
                    .when_some(link, |this, link| {
                        this.role(Role::Link)
                            .aria_label(file.name.clone())
                            .focusable()
                            .tab_index(0)
                            .text_color(c.accent)
                            .cursor(CursorStyle::PointingHand)
                            .on_click(move |_, _, cx| {
                                let target = Link::Url(link.clone());
                                let _ = owner.update(cx, |_, cx| cx.emit(ChatEvent::Link(target)));
                            })
                    })
                    .child(text),
            )
            // Saving downloads, which this build does not do.
            .children(saves.then(|| {
                div()
                    .id(save)
                    .role(Role::Button)
                    .aria_label("Save as (not available yet)")
                    .flex_none()
                    .px(px(6.))
                    .opacity(0.4)
                    .child(symbol(glyph::DOWNLOAD, px(12.), cx))
            }))
            .into_any_element()
    }

    fn control(&mut self, control: &Control, cx: &mut App) -> AnyElement {
        let c = self.theme.colors;
        let (back, ink) = match control.kind {
            ControlKind::Primary => (self.theme.accent_colors().accent, self.theme.on_fill()),
            ControlKind::Success => (c.good, c.base),
            ControlKind::Danger => (c.danger, c.base),
            ControlKind::Premium => (c.selection, c.accent),
            ControlKind::Secondary | ControlKind::Link => (c.hover, c.ink),
            ControlKind::Select => (c.base, c.faint),
        };
        let select = control.kind == ControlKind::Select;
        let link = control.link.clone();
        let enabled = link.is_some();
        let owner = self.owner.clone();
        let id = self.id("control");
        let emoji = control
            .emoji
            .as_ref()
            .map(|emoji| match media::emoji(emoji, cx) {
                Some(image) => img(ImageSource::Render(image))
                    .size(px(16.))
                    .flex_none()
                    .into_any_element(),
                None => div().flex_none().child(emoji.clone()).into_any_element(),
            });
        let label = if enabled {
            control.label.clone()
        } else {
            format!("{} (unavailable offline)", control.label).into()
        };
        div()
            .id(id)
            .role(if select { Role::ComboBox } else { Role::Button })
            .aria_label(label)
            .flex()
            .items_center()
            .gap(px(5.))
            .h(px(26.))
            .px(px(10.))
            .rounded(px(3.))
            .bg(back)
            .text_color(ink)
            .text_size(px(12.))
            .line_height(px(16.))
            .when(select, |this| {
                this.w(px(260.)).border_1().border_color(c.line)
            })
            .when(!enabled, |this| this.opacity(0.55))
            .when_some(link, |this, link| {
                this.focusable()
                    .tab_index(0)
                    .cursor(CursorStyle::PointingHand)
                    .on_click(move |_, _, cx| {
                        let target = Link::Url(link.clone());
                        let _ = owner.update(cx, |_, cx| cx.emit(ChatEvent::Link(target)));
                    })
            })
            .children(emoji)
            .child(
                div()
                    .when(select, |this| this.flex_1())
                    .min_w_0()
                    .truncate()
                    .child(control.label.clone()),
            )
            .when(select, |this| this.child("▾"))
            .when(control.kind == ControlKind::Link, |this| this.child("↗"))
            .into_any_element()
    }
}
