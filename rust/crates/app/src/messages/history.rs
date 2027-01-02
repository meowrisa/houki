//! One message's earlier versions, each drawn as the message itself would be.

use super::{context::Context as Writing, markdown};
use crate::{
    art, face,
    icons::{glyph, symbol},
    rich_text::{RichContent, RichText, Selection},
    theme::{on_accent, theme},
    ui::{Button, ButtonKind, DialogEvent, TabBackward, TabForward},
};
use aaacord_types::{DEMO_ID, Post};
use gpui::{
    AnyElement, App, AppContext as _, Context, Entity, EventEmitter, FocusHandle, Focusable,
    FontWeight, ImageSource, InteractiveElement as _, IntoElement, KeyDownEvent, ObjectFit,
    ParentElement as _, Render, RenderImage, Role, SharedString, StatefulInteractiveElement as _,
    Styled as _, StyledImage as _, Window, anchored, deferred, div, img, point,
    prelude::FluentBuilder as _, px,
};
use std::sync::Arc;

/// One version of a message, with everything its preview card shows.
pub struct HistoryEntry {
    pub label: SharedString,
    pub author: SharedString,
    pub handle: SharedString,
    pub time: SharedString,
    pub full_time: SharedString,
    pub color: usize,
    pub avatar: Option<Arc<RenderImage>>,
    pub face: Option<SharedString>,
    pub content: Arc<RichContent>,
    pub current: bool,
    pub app: bool,
}

fn one(
    context: &Writing,
    post: &Post,
    label: SharedString,
    current: bool,
    cx: &mut App,
) -> HistoryEntry {
    let settings = context.settings;
    let workspace = context.workspace;
    let demo = workspace.is_demo();
    let author = context.author(post);
    // The sample's colors and portraits go by name; a real account's by id.
    let seed: &str = if !demo || &*post.user_id == DEMO_ID {
        &post.user_id
    } else {
        &post.author
    };
    let time = if settings.timestamps {
        context.locale.message_time(
            context.local(post.at),
            context.local(context.now),
            settings.clock24,
            settings.seconds,
        )
    } else {
        String::new()
    };
    let full_time = context.locale.full(context.local(post.at));
    let mut avatar = None;
    let mut face = None;
    if settings.avatars {
        if demo {
            let pixels = (settings.avatar_size as f32 * context.scale).round() as u32;
            avatar = art::portrait(cx, seed, pixels);
        } else {
            let guild = context.room.channel.guild_id.as_deref();
            let own = guild.and_then(|guild| {
                let member = workspace.group(guild)?.member(&post.user_id)?;
                face::in_server(guild, &member.id, &member.guild_avatar)
            });
            face = own.or_else(|| {
                post.avatar
                    .as_deref()
                    .and_then(|avatar| face::account(&post.user_id, avatar))
            });
        }
    }
    let handle = if post.handle.is_empty() {
        post.user_id.to_string()
    } else {
        format!("@{}   ·   {}", post.handle, post.user_id)
    };
    let content = Arc::new(markdown::write(context, post, &post.text).content);
    HistoryEntry {
        label,
        author: author.to_string().into(),
        handle: handle.into(),
        time: time.into(),
        full_time: full_time.into(),
        color: art::index(seed),
        avatar,
        face,
        content,
        current,
        app: post.bot,
    }
}

/// Every earlier version of `post`, oldest first, then its current text.
pub fn versions(context: &Writing, post: &Post, cx: &mut App) -> Vec<HistoryEntry> {
    let mut entries = Vec::with_capacity(post.history.len() + 1);
    for (index, text) in post.history.iter().enumerate() {
        let label: SharedString = if index == 0 {
            "Original".into()
        } else {
            format!("Edit {index}").into()
        };
        let mut earlier = Post::clone(post);
        earlier.history.clear();
        earlier.text = text.clone();
        // Earlier snapshots are text only; attachments and cards belong to the current one.
        earlier.attachments.clear();
        earlier.embeds.clear();
        earlier.components.clear();
        earlier.stickers.clear();
        earlier.reactions.clear();
        earlier.invite = None;
        entries.push(one(context, &earlier, label, false, cx));
    }
    let mut current = Post::clone(post);
    current.history.clear();
    entries.push(one(context, &current, "Current".into(), true, cx));
    entries
}

/// A modal showing each edit of a message as a formatted message preview.
pub struct MessageHistoryDialog {
    entries: Vec<HistoryEntry>,
    selection: Entity<Selection>,
    focus: FocusHandle,
    close: FocusHandle,
    restore: Option<FocusHandle>,
}

impl EventEmitter<DialogEvent> for MessageHistoryDialog {}

impl Focusable for MessageHistoryDialog {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl MessageHistoryDialog {
    pub fn new(entries: Vec<HistoryEntry>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let restore = window.focused(cx);
        let focus = cx.focus_handle();
        let close = cx.focus_handle();
        // The selection shares the dialog's focus handle, so clicking a spoiler keeps
        // keyboard focus inside the dialog.
        let selection = cx.new(|_| Selection::with_focus(focus.clone()));
        cx.observe(&selection, |_, _, cx| cx.notify()).detach();
        window.focus(&close, cx);
        Self {
            entries,
            selection,
            focus,
            close,
            restore,
        }
    }

    #[cfg(test)]
    pub fn versions(&self) -> &[HistoryEntry] {
        &self.entries
    }

    fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(handle) = &self.restore {
            window.focus(handle, cx);
        }
        cx.emit(DialogEvent(None));
    }

    /// Tab and Shift+Tab cycle through the dialog's own controls only.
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

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.key == "escape" {
            cx.stop_propagation();
            self.finish(window, cx);
        }
    }
}

impl Render for MessageHistoryDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let viewport = window.viewport_size();
        let size = theme.metrics.chat_text;
        let edge = theme.metrics.avatar;
        let radius = if theme.metrics.round_avatars {
            edge / 2.
        } else {
            px(0.)
        };
        let entries = &self.entries;
        let selection = self.selection.clone();
        let cards: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                let tint = theme.name_color(entry.color);
                let found = entry
                    .avatar
                    .clone()
                    .or_else(|| face::picture(entry.face.as_ref(), edge.as_f32(), cx));
                let avatar: AnyElement = match found {
                    Some(image) => img(ImageSource::Render(image))
                        .size(edge)
                        .rounded(radius)
                        .object_fit(ObjectFit::Cover)
                        .into_any_element(),
                    None if face::loading(entry.face.as_ref(), edge.as_f32(), cx) => div()
                        .size(edge)
                        .rounded(radius)
                        .bg(c.hover)
                        .into_any_element(),
                    None => div()
                        .size(edge)
                        .flex()
                        .items_center()
                        .justify_center()
                        .rounded(radius)
                        .bg(tint)
                        .text_color(c.base)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(SharedString::from(
                            entry
                                .author
                                .chars()
                                .next()
                                .map(|letter| letter.to_uppercase().to_string())
                                .unwrap_or_default(),
                        ))
                        .into_any_element(),
                };
                let badge = div()
                    .flex_none()
                    .px(px(6.))
                    .py(px(2.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(if entry.current { c.accent } else { c.line })
                    .bg(if entry.current { c.accent } else { c.bar })
                    .text_color(if entry.current { on_accent(c) } else { c.faint })
                    .text_size(px(10.))
                    .line_height(px(13.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(entry.label.clone());
                let header = div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .min_w_0()
                    .child(
                        div()
                            .id(("history-author", index))
                            .min_w_0()
                            .truncate()
                            .font_family(theme.fonts.chat.clone())
                            .text_size(size)
                            .line_height(theme.metrics.line_height(size))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(tint)
                            .when(!entry.handle.is_empty(), |this| {
                                this.tooltip(crate::ui::tooltip(entry.handle.clone()))
                            })
                            .child(entry.author.clone()),
                    )
                    .when(entry.app, |this| {
                        this.child(
                            div()
                                .flex_none()
                                .px(px(4.))
                                .rounded(px(3.))
                                .bg(c.selection)
                                .text_size(px(10.))
                                .line_height(px(13.))
                                .child("APP"),
                        )
                    })
                    .when(!entry.time.is_empty(), |this| {
                        this.child(
                            div()
                                .id(("history-time", index))
                                .flex_none()
                                .ml(px(2.))
                                .text_size(px(11.))
                                .line_height(px(15.))
                                .text_color(c.faint)
                                .when(!entry.full_time.is_empty(), |this| {
                                    this.tooltip(crate::ui::tooltip(entry.full_time.clone()))
                                })
                                .child(entry.time.clone()),
                        )
                    })
                    .child(div().flex_1())
                    .child(badge);
                let body = div()
                    .w_full()
                    .font_family(theme.fonts.chat.clone())
                    .text_size(size)
                    .line_height(theme.metrics.line_height(size))
                    .text_color(c.ink)
                    .child(RichText::new(
                        entry.content.clone(),
                        selection.clone(),
                        index as i64,
                        0,
                    ));
                div()
                    .id(("history-card", index))
                    .flex()
                    .items_start()
                    .gap(px(8.))
                    .p(px(8.))
                    .rounded(px(3.))
                    .border_1()
                    .border_color(if entry.current { c.accent } else { c.line })
                    .bg(if entry.current {
                        theme.accent_tint(c.base)
                    } else {
                        c.base
                    })
                    .child(avatar)
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .gap(px(2.))
                            .child(header)
                            .when(!entry.content.is_empty(), |this| this.child(body)),
                    )
                    .into_any_element()
            })
            .collect();
        let caption = div()
            .flex()
            .items_center()
            .h(px(24.))
            .bg(c.base)
            .border_b_1()
            .border_color(c.line)
            .pl(px(9.))
            .child(
                div()
                    .flex_1()
                    .truncate()
                    .text_size(px(11.))
                    .font_weight(FontWeight::SEMIBOLD)
                    .child("Message history"),
            )
            .child(
                div()
                    .id("history-caption-close")
                    .role(Role::Button)
                    .aria_label("Close")
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(px(32.))
                    .h_full()
                    .hover(|style| {
                        style
                            .bg(gpui::rgb(0xC42B1C))
                            .text_color(gpui::rgb(0xFFFFFF))
                    })
                    .on_click(cx.listener(|this, _, window, cx| this.finish(window, cx)))
                    .child(symbol(glyph::CAPTION_CLOSE, px(10.), cx)),
            );
        let panel = div()
            .id("message-history")
            .role(Role::Dialog)
            .aria_label("Message history")
            // Our own context: `gpui-component` binds Enter in "Dialog", which would stop
            // Enter from pressing the focused button.
            .key_context("AaDialog")
            .track_focus(&self.focus)
            .on_action(cx.listener(|this, _: &TabForward, window, cx| this.trap(true, window, cx)))
            .on_action(
                cx.listener(|this, _: &TabBackward, window, cx| this.trap(false, window, cx)),
            )
            .on_key_down(cx.listener(Self::key))
            .flex()
            .flex_col()
            .w(px(540.).min((viewport.width - px(32.)).max(px(280.))))
            .max_h((viewport.height - px(32.)).max(px(220.)))
            .bg(c.panel)
            .border_1()
            .border_color(c.line)
            .shadow_lg()
            .font_family(theme.fonts.ui.clone())
            .text_size(theme.metrics.ui_text)
            .line_height(px(17.))
            .text_color(c.ink)
            .child(caption)
            .child(
                div()
                    .id("message-history-body")
                    .flex()
                    .flex_col()
                    .gap(px(8.))
                    .px(px(14.))
                    .py(px(12.))
                    .overflow_y_scroll()
                    .max_h((viewport.height - px(150.)).max(px(120.)))
                    .children(cards),
            )
            .child(
                div()
                    .flex()
                    .justify_end()
                    .px(px(14.))
                    .pb(px(12.))
                    .pt(px(2.))
                    .child(
                        Button::new("history-close", "Close")
                            .kind(ButtonKind::Normal)
                            .min_width(px(78.))
                            .focus_handle(&self.close)
                            .on_click(cx.listener(|this, _, window, cx| this.finish(window, cx))),
                    ),
            );
        deferred(
            anchored().position(point(px(0.), px(0.))).child(
                div()
                    .id("history-scrim")
                    .occlude()
                    .flex()
                    .items_center()
                    .justify_center()
                    .w(viewport.width)
                    .h(viewport.height)
                    .bg(gpui::black().opacity(0.4))
                    .child(panel),
            ),
        )
        .with_priority(1)
    }
}
