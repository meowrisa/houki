//! The Markdown tree of `aaacord-content` drawn as one block of rich text:
//! headings, quotes and lists are styled lines.

use super::context::Context;
use crate::{
    media::Source,
    rich_text::{Builder, Fill, Link, RichContent, SpanStyle, Tone},
};
use aaacord_content::{
    emoji::only_emoji,
    links::{DiscordLink, channel_link},
    markdown::{self, Block, Inline, LineStyle, ListItem, Options},
};
use aaacord_types::Post;

/// One rich block and what the row needs to know about it.
pub struct Written {
    pub content: RichContent,
    /// It shows an `R` timestamp, so it goes stale.
    pub relative: bool,
}

struct Writer<'a> {
    context: &'a Context<'a>,
    post: &'a Post,
    out: Builder,
    style: SpanStyle,
    /// The edge of an inline emoji, in logical pixels.
    emoji: f32,
    quote: u8,
    spoilers: u32,
    relative: bool,
}

/// Message text: the body, a card description or component text.
pub fn write(context: &Context, post: &Post, text: &str) -> Written {
    write_styled(context, post, text, SpanStyle::default())
}

/// Message text over a base style, such as the bold of a field name.
pub fn write_styled(context: &Context, post: &Post, text: &str, base: SpanStyle) -> Written {
    let settings = context.settings;
    let size = settings.size as f32;
    let large = settings.large_emoji && only_emoji(text);
    let mut writer = Writer {
        context,
        post,
        out: Builder::default(),
        style: SpanStyle {
            size: large.then_some(settings.emoji_size as f32),
            ..base
        },
        emoji: if large {
            settings.emoji_size as f32
        } else {
            (size * 1.35).round()
        },
        quote: 0,
        spoilers: 0,
        relative: false,
    };
    let options = Options {
        markdown: settings.markdown,
        blocks: settings.markdown,
    };
    writer.blocks(&markdown::parse_with(text, options), true);
    Written {
        content: writer.out.build(),
        relative: writer.relative,
    }
}

/// Unformatted text with emoji, for names, titles and labels.
pub fn plain(context: &Context, post: &Post, text: &str, style: SpanStyle, size: f32) -> Written {
    let mut writer = Writer {
        context,
        post,
        out: Builder::default(),
        style,
        emoji: (size * 1.35).round(),
        quote: 0,
        spoilers: 0,
        relative: false,
    };
    for (part, emoji) in aaacord_content::emoji::split(text) {
        if emoji {
            writer.unicode(part);
        } else {
            writer.text(part);
        }
    }
    Written {
        content: writer.out.build(),
        relative: false,
    }
}

impl Writer<'_> {
    fn put(&mut self, change: impl FnOnce(Builder) -> Builder) {
        self.out = change(std::mem::take(&mut self.out));
    }

    fn text(&mut self, text: &str) {
        let style = self.style.clone();
        self.put(|out| out.styled(text, style));
    }

    fn styled(&mut self, text: &str, change: impl FnOnce(&mut SpanStyle)) {
        let mut style = self.style.clone();
        change(&mut style);
        self.put(|out| out.styled(text, style));
    }

    fn quote_bars(&mut self) {
        for _ in 0..self.quote {
            self.put(|out| {
                out.styled(
                    "┃  ",
                    SpanStyle {
                        tone: Tone::Faint,
                        copy_as: Some("> "),
                        ..Default::default()
                    },
                )
            });
        }
    }

    fn line_break(&mut self) {
        self.put(Builder::newline);
        self.quote_bars();
    }

    fn unicode(&mut self, emoji: &str) {
        let pixels = (self.emoji * self.context.scale).round() as u32;
        let (size, source) = (self.emoji, Source::emoji(emoji, pixels));
        self.put(|out| out.picture(emoji, Some(source), emoji.to_string(), size));
    }

    fn styled_line(&mut self, style: LineStyle, content: &[Inline]) {
        let size = self.context.settings.size as f32;
        let outer = (self.style.clone(), self.emoji);
        match style {
            LineStyle::Normal => {}
            LineStyle::Heading(level) => {
                let big = size + f32::from(4u8.saturating_sub(level)) * 2.;
                self.style.size = Some(big);
                self.style.bold = true;
                self.emoji = (big * 1.35).round();
            }
            LineStyle::Subtext => {
                let small = (size - 2.).max(9.);
                self.style.size = Some(small);
                self.style.tone = Tone::Faint;
                self.emoji = (small * 1.35).round();
            }
        }
        self.inlines(content);
        (self.style, self.emoji) = outer;
    }

    /// Writes blocks on lines of their own. `first` is false inside a quote that
    /// already started its line.
    fn blocks(&mut self, blocks: &[Block], first: bool) {
        for (index, block) in blocks.iter().enumerate() {
            if index > 0 || !first {
                self.line_break();
            }
            match block {
                Block::Paragraph(content) => self.inlines(content),
                Block::Heading { level, content } => {
                    self.styled_line(LineStyle::Heading(*level), content)
                }
                Block::Subtext(content) => self.styled_line(LineStyle::Subtext, content),
                Block::Quote(inner) => {
                    self.quote += 1;
                    self.put(|out| {
                        out.styled(
                            "┃  ",
                            SpanStyle {
                                tone: Tone::Faint,
                                copy_as: Some("> "),
                                ..Default::default()
                            },
                        )
                    });
                    self.blocks(inner, true);
                    self.quote -= 1;
                }
                Block::List(items) => self.list(items),
                Block::CodeBlock { code, .. } => {
                    for (line, text) in code.split('\n').enumerate() {
                        if line > 0 {
                            self.line_break();
                        }
                        self.styled(text, |style| {
                            style.code = true;
                            style.fill = Some(Fill::Base);
                        });
                    }
                }
            }
        }
    }

    fn list(&mut self, items: &[ListItem]) {
        for (index, item) in items.iter().enumerate() {
            if index > 0 {
                self.line_break();
            }
            let marker = match item.number {
                Some(number) => format!("{number}."),
                None if item.depth > 0 => "◦".to_string(),
                None => "•".to_string(),
            };
            let indent = "  ".repeat(usize::from(item.depth));
            self.styled(&format!("{indent}{marker}  "), |style| {
                style.semibold = true
            });
            self.styled_line(item.style, &item.content);
        }
    }

    fn inlines(&mut self, inlines: &[Inline]) {
        for inline in inlines {
            self.inline(inline);
        }
    }

    fn nested(&mut self, inner: &[Inline], change: impl FnOnce(&mut SpanStyle)) {
        let outer = self.style.clone();
        change(&mut self.style);
        self.inlines(inner);
        self.style = outer;
    }

    fn mention(&mut self, label: &str, link: Option<Link>) {
        self.styled(label, |style| {
            style.tone = Tone::Accent;
            style.fill = Some(Fill::Selection);
            style.link = link;
        });
    }

    fn inline(&mut self, inline: &Inline) {
        match inline {
            Inline::Text(text) => self.text(text),
            Inline::LineBreak => self.line_break(),
            Inline::Bold(inner) => self.nested(inner, |style| style.bold = true),
            Inline::Italic(inner) => self.nested(inner, |style| style.italic = true),
            Inline::Underline(inner) => self.nested(inner, |style| style.underline = true),
            Inline::Strikethrough(inner) => self.nested(inner, |style| style.strike = true),
            Inline::Spoiler(inner) => {
                let first = self.out.mark();
                let id = self.spoilers;
                self.spoilers += 1;
                self.inlines(inner);
                // An inner spoiler is part of the outer one.
                self.put(|out| out.hide_from(first, id));
            }
            Inline::Code(code) => self.styled(code, |style| {
                style.code = true;
                style.fill = Some(Fill::Base);
            }),
            Inline::Link(link) => {
                let known = link
                    .discord
                    .as_ref()
                    .filter(|_| !link.masked)
                    .and_then(|target| self.room_link(target));
                let (label, target) = match known {
                    Some(found) => found,
                    None => (link.text.clone(), Link::Url(link.url.clone().into())),
                };
                self.styled(&label, |style| {
                    style.tone = Tone::Accent;
                    style.underline = true;
                    style.link = Some(target);
                });
            }
            Inline::UserMention(id) => {
                let name = format!("@{}", self.context.user_name(self.post, id));
                self.mention(&name, Some(Link::User(id.to_string().into())));
            }
            Inline::RoleMention(id) => {
                let (name, icon) = match self.context.role(id) {
                    Some(role) => (format!("@{}", role.name), role.unicode_emoji.clone()),
                    None => ("@unknown-role".to_string(), "".into()),
                };
                if !icon.is_empty() {
                    self.unicode(&icon);
                }
                self.mention(&name, None);
            }
            Inline::ChannelMention(id) => match self.context.workspace.room(id) {
                Some(room) => {
                    let label = room.label();
                    let target = Link::Channel(id.to_string().into());
                    self.styled(&label, |style| {
                        style.tone = Tone::Accent;
                        style.link = Some(target);
                    });
                }
                None => self.text("#unknown-channel"),
            },
            Inline::Everyone | Inline::Here => {
                let label = if matches!(inline, Inline::Here) {
                    "@here"
                } else {
                    "@everyone"
                };
                self.styled(label, |style| {
                    style.tone = Tone::Accent;
                    style.fill = Some(Fill::Selection);
                    style.semibold = true;
                });
            }
            Inline::CustomEmoji(emoji) => {
                let alt = format!(":{}:", emoji.name);
                let initial = emoji
                    .name
                    .chars()
                    .next()
                    .map_or_else(|| "?".to_string(), |c| c.to_uppercase().to_string());
                let size = self.emoji;
                let source = crate::face::emoji(emoji);
                self.put(|out| out.picture(&alt, source, initial, size));
            }
            Inline::Emoji(emoji) => self.unicode(emoji),
            Inline::Timestamp { unix, style } => {
                let label = self.context.timestamp(*unix, *style);
                self.relative |= *style == aaacord_content::times::TimestampStyle::Relative;
                self.styled(&label, |span| span.fill = Some(Fill::Bar));
            }
        }
    }

    /// A bare link to a room this account has: shown as the room, not the address.
    fn room_link(&self, target: &DiscordLink) -> Option<(String, Link)> {
        let room = self.context.workspace.room(&target.channel_id)?;
        let guild = room.channel.guild_id.as_deref();
        if !target.matches_room(room.channel.kind.is_dm(), guild) {
            return None;
        }
        let label = room.label();
        Some(match &target.message_id {
            Some(message) => (
                format!("{label} · message"),
                // The whole address: the message may be in another room.
                Link::Url(channel_link(guild, &target.channel_id, Some(message)).into()),
            ),
            None => (
                label.to_string(),
                Link::Channel(target.channel_id.to_string().into()),
            ),
        })
    }
}
