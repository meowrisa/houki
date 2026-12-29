//! `@`, `#` and `:` suggestions. The list never takes focus.

use super::picker::{custom_art, emoji_art};
use crate::{
    store::Store,
    theme::theme,
    ui::{ScrollSource, Scrollbar},
};
use aaacord_content::{
    compose::{Candidate, CandidateKind, Completion, CompletionSources, candidates, completion_at},
    emoji::parse_custom,
};
use aaacord_types::{Channel, Member, Role};
use gpui::{
    AnyElement, App, FontWeight, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Role as AxRole, ScrollHandle, StatefulInteractiveElement as _, Styled as _,
    Window, div, prelude::FluentBuilder as _, px,
};
use std::{collections::HashMap, rc::Rc};

pub const WIDTH: f32 = 308.;

/// The open suggestion list.
pub struct Suggestions {
    pub completion: Completion,
    pub candidates: Vec<Candidate>,
    pub index: usize,
    pub scroll: ScrollHandle,
}

impl Suggestions {
    pub fn step(&mut self, forward: bool) {
        let count = self.candidates.len();
        self.index = if forward {
            (self.index + 1) % count
        } else {
            (self.index + count - 1) % count
        };
        self.scroll.scroll_to_item(self.index);
    }
}

/// The token at the caret and what may be offered for it in `room`.
pub fn suggest(
    store: &Store,
    room: &str,
    text: &str,
    caret: usize,
    has_selection: bool,
) -> Option<(Completion, Vec<Candidate>)> {
    let completion = completion_at(text, caret, has_selection)?;
    let workspace = store.workspace();
    let room = workspace.room(room)?;
    let dm = room.channel.kind.is_dm();
    // Direct messages have no server, whatever group lists them.
    let group = (!dm).then(|| workspace.group(&room.group_id)).flatten();
    let channels: Vec<&Channel> = group
        .map(|g| {
            g.rooms
                .iter()
                .filter_map(|id| workspace.room(id))
                .map(|r| &r.channel)
                .collect()
        })
        .unwrap_or_default();
    let members: Vec<&Member> = match group {
        Some(group) => group.members.iter().collect(),
        None => room.channel.recipients.iter().collect(),
    };
    let roles: Vec<&Role> = group.map(|g| g.roles.iter().collect()).unwrap_or_default();
    let settings = store.settings();
    let usage: HashMap<String, u32> = settings
        .emoji_usage
        .iter()
        .map(|(token, &count)| (token.clone(), count.max(0) as u32))
        .collect();
    let sources = CompletionSources {
        channels: &channels,
        members: &members,
        roles: &roles,
        guild: group.map(|g| (&*g.id, &*g.name)),
        custom_emoji: group.map(|g| &g.emojis[..]).unwrap_or_default(),
        emoji_usage: Some(&usage),
        self_id: workspace.id(),
        mention_everyone: room.channel.access.mention_everyone || workspace.is_demo(),
        nicknames: settings.nicknames,
    };
    let found = candidates(&completion, &sources);
    (!found.is_empty()).then_some((completion, found))
}

fn title(candidate: &Candidate) -> String {
    match candidate.kind {
        CandidateKind::Channel => format!("#{}", candidate.label),
        CandidateKind::Emoji => format!(":{}:", candidate.label),
        _ => format!("@{}", candidate.label),
    }
}

type Choose = Rc<dyn Fn(usize, &mut Window, &mut App)>;

/// The list itself. `roles` supplies role icons by id.
pub fn list(
    suggestions: &Suggestions,
    icons: &HashMap<aaacord_types::Id, String>,
    choose: Choose,
    cx: &mut App,
) -> AnyElement {
    let theme = theme(cx).clone();
    let c = theme.colors;
    let mut rows = Vec::with_capacity(suggestions.candidates.len());
    for (index, candidate) in suggestions.candidates.iter().enumerate() {
        let selected = index == suggestions.index;
        let icon = match candidate.kind {
            CandidateKind::Emoji => Some(match parse_custom(&candidate.insert) {
                Some(custom) => custom_art(&custom, px(18.), cx),
                None => emoji_art(&candidate.insert, px(18.), cx),
            }),
            CandidateKind::Role => candidate
                .role
                .as_ref()
                .and_then(|id| icons.get(id))
                .map(|emoji| emoji_art(emoji, px(16.), cx)),
            _ => None,
        };
        let label = title(candidate);
        let name = if candidate.kind == CandidateKind::Emoji {
            format!("Insert emoji {}", candidate.label)
        } else {
            format!("Mention {}", candidate.label)
        };
        let choose = choose.clone();
        rows.push(
            div()
                .id(("suggestion", index))
                .role(AxRole::ListBoxOption)
                .aria_label(name)
                .aria_selected(selected)
                .flex()
                .flex_none()
                .items_center()
                .px(px(8.))
                .py(px(4.))
                .rounded(px(2.))
                .when(selected, |this| {
                    this.bg(c.selection)
                        .text_color(c.accent)
                        .font_weight(FontWeight::SEMIBOLD)
                })
                .when(!selected, |this| this.hover(move |style| style.bg(c.hover)))
                .when_some(icon, |this, icon| {
                    this.child(div().mr(px(7.)).flex_none().child(icon))
                })
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .child(label),
                )
                .child(
                    div()
                        .ml(px(8.))
                        .max_w(px(142.))
                        .flex_none()
                        .whitespace_nowrap()
                        .overflow_hidden()
                        .text_ellipsis()
                        .text_size(px(11.))
                        .font_weight(FontWeight::NORMAL)
                        .text_color(c.faint)
                        .child(candidate.detail.clone()),
                )
                // Keeps the caret and focus in the message box.
                .on_mouse_down(MouseButton::Left, |_, window, cx| {
                    window.prevent_default();
                    cx.stop_propagation();
                })
                .on_click(move |_, window, cx| choose(index, window, cx)),
        );
    }
    div()
        .id("suggestions")
        .role(AxRole::ListBox)
        .aria_label("Suggestions")
        .w(px(WIDTH))
        .p(px(4.))
        .bg(c.bar)
        .border_1()
        .border_color(c.line)
        .rounded(px(6.))
        .occlude()
        .font_family(theme.fonts.ui.clone())
        .text_size(px(12.))
        .line_height(px(16.))
        .text_color(c.ink)
        .child(
            div()
                .relative()
                .child(
                    div()
                        .id("suggestion-rows")
                        .flex()
                        .flex_col()
                        .max_h(px(250.))
                        .overflow_y_scroll()
                        .track_scroll(&suggestions.scroll)
                        .when(suggestions.candidates.len() > 10, |this| this.pr(px(10.)))
                        .children(rows),
                )
                .child(Scrollbar::new(
                    "suggestion-scroll",
                    ScrollSource::Area(suggestions.scroll.clone()),
                )),
        )
        .into_any_element()
}
