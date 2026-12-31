//! One `Post` to one row, following `DrawMessage`, `DrawFiles`, `DrawEmbed` and
//! `DrawComponent` of the C# client.

use super::{
    context::Context,
    markdown::{self, Written},
    spoilers::{Spoilers, safe_quote, spoiler_file},
};
use crate::{
    art,
    chat_list::{ChatMessage, Picture, Quick, Reaction, Reply, System},
    face,
    icons::glyph,
    media::Source,
    messages::parts::{
        Bar, Control, ControlKind, FileChip, InviteAction, InviteButton, InviteCard, MediaBox,
        MediaKind, Part,
    },
    rich_text::{Link, RichContent, SpanStyle, Tone},
    theme::theme,
    ui::Presence,
};
use aaacord_content::{
    links::{cdn_source, embed_source, inline_gifs, is_cdn, is_embed_media, resolve_gif, web_link},
    parse::is_system_message,
    plain::{SPOILER_PREVIEW, size_label},
};
use aaacord_types::{
    Attachment, Component, DEMO_ID, Embed, Media, Post, Sticker,
    activity::{ActivityInvite, InviteKind},
};
use gpui::{App, SharedString, px};
use std::{cell::Cell, sync::Arc};

/// The tallest a picture is drawn.
const MAX_HEIGHT: f32 = 360.;
const THUMBNAIL: f32 = 84.;
const STICKER: f32 = 160.;
/// A video whose size the server did not say.
const VIDEO: (f32, f32) = (320., 180.);
const EPHEMERAL: u64 = 64;

pub struct Converted {
    pub message: ChatMessage,
    /// It shows a time relative to now, so it goes stale.
    pub relative: bool,
}

struct Converter<'a> {
    context: &'a Context<'a>,
    post: &'a Post,
    spoilers: Spoilers,
    /// Media boxes made so far, to tell them apart.
    boxes: Cell<u32>,
    relative: bool,
}

/// Fits a picture of `width`×`height` into the room it has, without enlarging it. An
/// unknown size gets a small box.
fn fit(width: u32, height: u32, max_width: f32, max_height: f32) -> (f32, f32) {
    if width == 0 || height == 0 {
        return (max_width.min(220.), max_height.min(60.));
    }
    let (width, height) = (width as f32, height as f32);
    let scale = (max_width / width).min(max_height / height).min(1.);
    (
        (width * scale).round().max(24.),
        (height * scale).round().max(18.),
    )
}

fn file_name(address: &str) -> &str {
    let path = address.split(['?', '#']).next().unwrap_or("");
    path.rsplit('/').next().unwrap_or("")
}

fn has_address(media: &Media) -> bool {
    !media.url.is_empty() || !media.proxy_url.is_empty()
}

/// An embed that is nothing but its picture or video.
fn is_bare(embed: &Embed) -> bool {
    embed.title.is_empty()
        && embed.body.is_empty()
        && embed.author.is_empty()
        && embed.footer.is_empty()
        && embed.fields.is_empty()
        && ["gifv", "image", "video"]
            .iter()
            .any(|kind| embed.kind.eq_ignore_ascii_case(kind))
}

/// Whether the message is one link and the card under it already shows what it names.
fn hides_link_text(context: &Context, post: &Post) -> bool {
    let settings = context.settings;
    if post.deleted || post.edited || !settings.images || !settings.embeds {
        return false;
    }
    let text = post.text.trim();
    if text.is_empty() || text.contains(char::is_whitespace) {
        return false;
    }
    let same = |other: &str| {
        !other.is_empty()
            && text
                .trim_end_matches('/')
                .eq_ignore_ascii_case(other.trim_end_matches('/'))
    };
    let playable = |media: &Option<Media>| {
        media.as_ref().is_some_and(|media| {
            if post.synthetic {
                Source::file(&media.url).is_some()
            } else {
                embed_source(media).is_some()
            }
        })
    };
    post.embeds.iter().any(|embed| {
        let shows = playable(&embed.video)
            || playable(&embed.image)
            || (is_bare(embed) && playable(&embed.thumbnail));
        shows
            && (same(&embed.url)
                || [&embed.image, &embed.video, &embed.thumbnail]
                    .into_iter()
                    .flatten()
                    .any(|media| same(&media.url)))
    })
}

fn hidden(key: String, label: &'static str, parts: Vec<Part>) -> Part {
    Part::Hidden {
        key: key.into(),
        label,
        parts,
    }
}

impl Converter<'_> {
    fn image_width(&self) -> f32 {
        self.context.settings.image_width as f32
    }

    fn keep(&mut self, written: Written) -> Arc<RichContent> {
        self.relative |= written.relative;
        Arc::new(written.content)
    }

    /// Formatted text of a card or component.
    fn text(&mut self, text: &str) -> Part {
        let written = markdown::write(self.context, self.post, text);
        Part::Text(self.keep(written))
    }

    fn strong(&mut self, text: &str) -> Part {
        let base = SpanStyle {
            semibold: true,
            ..Default::default()
        };
        let written = markdown::write_styled(self.context, self.post, text, base);
        Part::Text(self.keep(written))
    }

    /// A provider, author, title or footer line, linked if it has an address.
    fn caption(&mut self, out: &mut Vec<Part>, text: &str, url: &str, title: bool) {
        if text.is_empty() {
            return;
        }
        let size = if title {
            self.context.settings.size as f32
        } else {
            12.
        };
        let link = web_link(url).map(|_| Link::Url(url.to_string().into()));
        let style = SpanStyle {
            size: Some(size),
            semibold: title,
            tone: match (&link, title) {
                (Some(_), _) => Tone::Accent,
                (None, true) => Tone::Ink,
                (None, false) => Tone::Faint,
            },
            underline: link.is_some(),
            link,
            ..Default::default()
        };
        // A link is written as it is; other captions draw their emoji.
        let content = if style.link.is_some() {
            Arc::new(RichContent::builder().styled(text, style).build())
        } else {
            let written = markdown::plain(self.context, self.post, text, style, size);
            self.keep(written)
        };
        out.push(Part::Text(content));
    }

    /// A local file, only for messages this build made itself.
    fn local(&self, address: &str) -> Option<Source> {
        (self.post.synthetic && !address.is_empty())
            .then(|| Source::file(address))
            .flatten()
    }

    /// A box of fixed size. `remote` has passed the rule for where it came from; a
    /// message this build made itself never fetches anything.
    fn boxed(
        &self,
        kind: MediaKind,
        name: SharedString,
        (width, height): (f32, f32),
        source: Option<Source>,
        remote: Option<String>,
    ) -> MediaBox {
        let settings = self.context.settings;
        let remote = remote.filter(|_| !self.post.synthetic && source.is_none());
        let number = self.boxes.get();
        self.boxes.set(number + 1);
        let from = match &source {
            Some(Source::File(path)) => path.to_string_lossy(),
            _ => remote.as_deref().unwrap_or("").into(),
        };
        MediaBox {
            kind,
            name,
            width,
            height,
            key: format!("{number}:{from}").into(),
            source,
            remote: remote.map(Into::into),
            auto: settings.remote_images && !settings.low_data,
            browse: false,
        }
    }

    fn media_box(
        &self,
        kind: MediaKind,
        name: &str,
        media: &Media,
        max_width: f32,
        max_height: f32,
    ) -> Part {
        let video = matches!(kind, MediaKind::Video | MediaKind::GifVideo);
        let size = if video && (media.width == 0 || media.height == 0) {
            (max_width.min(VIDEO.0), max_height.min(VIDEO.1))
        } else {
            fit(media.width, media.height, max_width, max_height)
        };
        let name = if name.is_empty() {
            file_name(&media.url)
        } else {
            name
        };
        let remote = embed_source(media).map(|url| url.to_string());
        let name = name.to_string().into();
        Part::Media(self.boxed(kind, name, size, self.local(&media.url), remote))
    }

    fn attachment(&self, file: &Attachment) -> Vec<Part> {
        let spoiled = self.spoilers.attachment(file);
        let name: SharedString = if file.name.is_empty() {
            "Attachment".into()
        } else {
            file.name.to_string().into()
        };
        let note = if file.description.is_empty() {
            size_label(file.size)
        } else {
            file.description.to_string()
        };
        let link = (!spoiled && web_link(&file.url).is_some())
            .then(|| SharedString::from(file.url.to_string()));
        let mut parts = vec![Part::File(FileChip {
            name: name.clone(),
            note: note.into(),
            link,
        })];
        let (image, video) = (file.is_image(), file.is_video());
        if self.context.settings.images && (image || video) {
            let source = self.local(&file.url);
            let remote = web_link(&file.url)
                .filter(|url| is_cdn(url) && !self.post.synthetic)
                .map(|url| url.to_string());
            if source.is_some() || remote.is_some() {
                let kind = if video {
                    MediaKind::Video
                } else {
                    MediaKind::Picture
                };
                let size = if video && (file.width == 0 || file.height == 0) {
                    (self.image_width().min(VIDEO.0), VIDEO.1)
                } else {
                    fit(file.width, file.height, self.image_width(), MAX_HEIGHT)
                };
                let mut media = self.boxed(kind, name, size, source, remote);
                media.browse = image && !spoiled;
                parts.push(Part::Media(media));
            }
        }
        if !spoiled {
            return parts;
        }
        let label = if image {
            "Reveal spoiler image"
        } else if video {
            "Reveal spoiler video"
        } else {
            "Reveal spoiler attachment"
        };
        vec![hidden(
            format!("file:{}:{}", file.id, file.url),
            label,
            parts,
        )]
    }

    fn sticker(&self, sticker: &Sticker) -> Part {
        let kind = match sticker.format {
            1 | 2 => "PNG",
            3 => "Lottie",
            4 => "GIF",
            _ => "Unsupported",
        };
        let note = || Part::Note(format!("{kind} sticker · {}", sticker.name).into());
        if !self.context.settings.images || !matches!(sticker.format, 1 | 2 | 4) {
            return note();
        }
        let source = (!sticker.local_path.is_empty())
            .then(|| Source::file(&sticker.local_path))
            .flatten();
        let id: &str = &sticker.id;
        let numeric = !id.is_empty() && id.bytes().all(|b| b.is_ascii_digit());
        let extension = if sticker.format == 4 { "gif" } else { "png" };
        let remote = (numeric && !self.post.synthetic)
            .then(|| format!("https://media.discordapp.net/stickers/{id}.{extension}"));
        if source.is_none() && remote.is_none() && !self.post.synthetic {
            return note();
        }
        let name = sticker.name.to_string().into();
        let size = (STICKER, STICKER);
        Part::Media(self.boxed(MediaKind::Sticker, name, size, source, remote))
    }

    fn embed(&mut self, embed: &Embed) -> Vec<Part> {
        let images = self.context.settings.images;
        let wide = self.image_width();
        let synthetic = self.post.synthetic;
        let shown = |media: &'_ Option<Media>| {
            media
                .as_ref()
                .filter(|media| {
                    images
                        && has_address(media)
                        && if synthetic {
                            Source::file(&media.url).is_some()
                        } else {
                            embed_source(media).is_some()
                        }
                })
                .cloned()
        };
        let thumb = shown(&embed.thumbnail);
        let image = shown(&embed.image);
        let video = shown(&embed.video);
        let gifv = embed.kind.eq_ignore_ascii_case("gifv");
        let title = &*embed.title;

        if is_bare(embed)
            && let Some(media) = video.as_ref().or(image.as_ref()).or(thumb.as_ref())
        {
            let kind = match (video.is_some(), gifv) {
                (true, true) => MediaKind::GifVideo,
                (true, false) => MediaKind::Video,
                (false, true) => MediaKind::Gif,
                (false, false) => {
                    if file_name(&media.url).to_ascii_lowercase().ends_with(".gif") {
                        MediaKind::Gif
                    } else {
                        MediaKind::Picture
                    }
                }
            };
            return vec![self.media_box(kind, title, media, wide, MAX_HEIGHT)];
        }

        let mut copy = Vec::new();
        self.caption(&mut copy, &embed.provider, &embed.provider_url, false);
        self.caption(&mut copy, &embed.author, &embed.author_url, false);
        self.caption(&mut copy, title, &embed.url, true);
        if !embed.body.is_empty() {
            copy.push(self.text(&embed.body));
        }
        let mut inline: Vec<Vec<Part>> = Vec::new();
        for field in &embed.fields {
            let mut column = Vec::new();
            if !field.name.is_empty() {
                column.push(self.strong(&field.name));
            }
            if !field.value.is_empty() {
                column.push(self.text(&field.value));
            }
            if field.inline {
                inline.push(column);
            } else {
                if !inline.is_empty() {
                    copy.push(Part::Columns(std::mem::take(&mut inline)));
                }
                copy.append(&mut column);
            }
        }
        if !inline.is_empty() {
            copy.push(Part::Columns(inline));
        }

        let mut parts = match &thumb {
            Some(thumb) if !gifv => vec![Part::Section {
                body: copy,
                side: vec![self.media_box(MediaKind::Picture, title, thumb, THUMBNAIL, THUMBNAIL)],
            }],
            _ => copy,
        };
        if gifv {
            if let Some(video) = &video {
                parts.push(self.media_box(MediaKind::GifVideo, title, video, wide, MAX_HEIGHT));
            } else if let Some(still) = image.as_ref().or(thumb.as_ref()) {
                parts.push(self.media_box(MediaKind::Gif, title, still, wide, MAX_HEIGHT));
            }
        } else {
            if let Some(image) = &image {
                parts.push(self.media_box(MediaKind::Picture, title, image, wide, MAX_HEIGHT));
            }
            let has_video = embed.video.as_ref().is_some_and(|v| !v.url.is_empty());
            if let Some(video) = &video {
                parts.push(self.media_box(MediaKind::Video, title, video, wide, MAX_HEIGHT));
            } else if (&*embed.kind == "video" || has_video)
                && let Some(watch) = web_link(&embed.url)
            {
                let host = watch.host_str().unwrap_or("the web").to_string();
                self.caption(
                    &mut parts,
                    &format!("▶   Watch on {host}"),
                    &embed.url,
                    false,
                );
            }
        }
        let mut footer = embed.footer.to_string();
        if let Some(at) = embed.timestamp {
            if !footer.is_empty() {
                footer.push_str("   ·   ");
            }
            footer.push_str(&self.context.locale.short_date_time(self.context.local(at)));
        }
        self.caption(&mut parts, &footer, "", false);

        let bar = match embed.color {
            Some(color) if color <= 0xff_ffff => Bar::Color(color),
            _ => Bar::Accent,
        };
        vec![Part::Card { bar, parts }]
    }

    fn control(&self, part: &Component) -> Control {
        let select = part.kind != 2;
        let kind = match (select, part.style) {
            (true, _) => ControlKind::Select,
            (false, 1) => ControlKind::Primary,
            (false, 3) => ControlKind::Success,
            (false, 4) => ControlKind::Danger,
            (false, 5) => ControlKind::Link,
            (false, 6) => ControlKind::Premium,
            _ => ControlKind::Secondary,
        };
        let mut label = part.text.to_string();
        if select && label.is_empty() {
            label = match part.kind {
                5 => "Select users",
                6 => "Select roles",
                7 => "Select users or roles",
                8 => "Select channels",
                _ => "Select an option",
            }
            .to_string();
        }
        if label.is_empty() && part.emoji.is_empty() {
            label = match kind {
                ControlKind::Link => "Open link",
                ControlKind::Premium => "Premium",
                _ => "App action",
            }
            .to_string();
        }
        // A custom emoji is written as its name; its artwork is remote.
        let emoji = (!part.emoji.is_empty()).then(|| {
            match part
                .emoji
                .strip_prefix('<')
                .and_then(|e| e.split(':').nth(1))
            {
                Some(name) => SharedString::from(format!(":{name}:")),
                None => SharedString::from(part.emoji.to_string()),
            }
        });
        // Only link buttons work offline.
        let link = (kind == ControlKind::Link
            && !part.disabled
            && !self.post.deleted
            && web_link(&part.url).is_some())
        .then(|| SharedString::from(part.url.to_string()));
        Control {
            kind,
            label: label.into(),
            emoji,
            link,
        }
    }

    /// A media or file component.
    fn component_media(&mut self, part: &Component, thumbnail: bool) -> Vec<Part> {
        let fallback = if part.text.is_empty() {
            "Media unavailable"
        } else {
            &part.text
        };
        let Some(media) = &part.media else {
            return vec![self.text(fallback)];
        };
        let attachment = self.post.attachments.iter().find(|file| {
            (!file.id.is_empty() && file.id == media.id)
                || (!media.url.is_empty() && file.url == media.url)
                || media.url.strip_prefix("attachment://") == Some(&*file.name)
        });
        // The proxied copy when it is on Discord's own hosts, else the address.
        let rich = cdn_source(media).map(|url| url.to_string());
        let address = rich
            .as_deref()
            .unwrap_or_else(|| attachment.map_or("", |file| &file.url));
        let trusted = web_link(address).is_some_and(|url| is_cdn(&url));
        let local = self.post.synthetic && self.local(&media.url).is_some();
        if (!trusted && !local) || (!self.context.settings.images && part.kind != 13) {
            return vec![self.text(fallback)];
        }
        let file = attachment.cloned().unwrap_or_else(|| Attachment {
            id: media.id.clone(),
            name: file_name(if local { &media.url } else { address }).into(),
            url: if local {
                media.url.clone()
            } else {
                address.into()
            },
            content_type: media.content_type.clone(),
            width: media.width,
            height: media.height,
            ..Default::default()
        });
        if part.kind == 13 {
            return self.attachment(&file);
        }
        let shown = Media {
            url: file.url.clone(),
            width: media.width.max(file.width),
            height: media.height.max(file.height),
            ..media.clone()
        };
        let (width, height) = if thumbnail {
            (THUMBNAIL, THUMBNAIL)
        } else {
            (self.image_width(), MAX_HEIGHT)
        };
        let kind = if file.is_video() {
            MediaKind::Video
        } else {
            MediaKind::Picture
        };
        vec![self.media_box(kind, &part.text, &shown, width, height)]
    }

    /// `path` places the component in the message, for its cover key.
    fn component(&mut self, part: &Component, path: &str, thumbnail: bool) -> Vec<Part> {
        let covered = part.spoiler || self.spoilers.component(self.post, part);
        let inner = self.uncovered(part, path, thumbnail);
        if !covered {
            return inner;
        }
        let address = part.media.as_ref().map_or("", |media| &media.url);
        vec![hidden(
            format!("part:{path}:{address}"),
            "Reveal spoiler",
            inner,
        )]
    }

    fn children(&mut self, children: &[Component], path: &str) -> Vec<Part> {
        children
            .iter()
            .enumerate()
            .flat_map(|(at, child)| self.component(child, &format!("{path}.{at}"), false))
            .collect()
    }

    fn uncovered(&mut self, part: &Component, path: &str, thumbnail: bool) -> Vec<Part> {
        match part.kind {
            1 => {
                let controls = part
                    .children
                    .iter()
                    .filter(|child| matches!(child.kind, 2 | 3 | 5..=8))
                    .map(|child| self.control(child))
                    .collect();
                vec![Part::Controls(controls)]
            }
            2 | 3 | 5..=8 => vec![Part::Controls(vec![self.control(part)])],
            9 => {
                let side = match &part.accessory {
                    Some(accessory) if matches!(accessory.kind, 2 | 11) => {
                        self.component(accessory, &format!("{path}.a"), true)
                    }
                    _ => Vec::new(),
                };
                let body = self.children(&part.children, path);
                if side.is_empty() {
                    body
                } else {
                    vec![Part::Section { body, side }]
                }
            }
            10 => vec![self.text(&part.text)],
            11 | 13 => self.component_media(part, thumbnail),
            12 => self.children(&part.children, path),
            14 => vec![Part::Rule {
                line: part.divider,
                wide: part.spacing == 2,
            }],
            17 | 18 => {
                let mut parts = Vec::new();
                if !part.text.is_empty() {
                    parts.push(self.strong(&part.text));
                }
                parts.extend(self.children(&part.children, path));
                if part.kind == 18 {
                    return parts;
                }
                let bar = match part.color {
                    Some(color) if color <= 0xff_ffff => Bar::Color(color),
                    _ => Bar::None,
                };
                vec![Part::Card { bar, parts }]
            }
            _ => vec![Part::Note("Unsupported app component".into())],
        }
    }

    /// GIF links that have no card of their own. Those inside spoilers stay covered.
    fn gifs(&self) -> Vec<Part> {
        let post = self.post;
        let (width, height) = (self.image_width().min(320.), 180.);
        // A link from a host media may not come from could never be shown.
        let gif = |url: &str, video: bool| {
            let remote = web_link(url)
                .filter(is_embed_media)
                .map(|url| url.to_string());
            if remote.is_none() && !post.synthetic {
                return None;
            }
            let kind = if video {
                MediaKind::GifVideo
            } else {
                MediaKind::Gif
            };
            let name = file_name(url).to_string().into();
            Some(Part::Media(self.boxed(
                kind,
                name,
                (width, height),
                None,
                remote,
            )))
        };
        let mut parts: Vec<Part> = inline_gifs(post)
            .into_iter()
            .filter(|found| !self.spoilers.hides(&found.url) && !spoiler_file(&found.url))
            .filter_map(|found| gif(&found.url, found.video))
            .collect();
        for link in &self.spoilers.links {
            let link_key = link.trim_end_matches('/');
            let carded = post.embeds.iter().any(|embed| {
                embed
                    .url
                    .trim_end_matches('/')
                    .eq_ignore_ascii_case(link_key)
            });
            if carded {
                continue;
            }
            if let Some(url) = resolve_gif(link) {
                let path = url
                    .split(['?', '#'])
                    .next()
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let video = path.ends_with(".mp4") || path.ends_with(".webm");
                if let Some(found) = gif(&url, video) {
                    parts.push(hidden(
                        format!("gif:{link}"),
                        "Reveal spoiler GIF",
                        vec![found],
                    ));
                }
            }
        }
        parts
    }

    fn parts(&mut self) -> Vec<Part> {
        let post = self.post;
        let settings = self.context.settings;
        let mut parts = Vec::new();
        if !post.components_v2() {
            for file in &post.attachments {
                parts.extend(self.attachment(file));
            }
        }
        for sticker in &post.stickers {
            parts.push(self.sticker(sticker));
        }
        for (at, embed) in post.embeds.iter().enumerate() {
            if !settings.embeds && &*embed.kind != "rich" {
                continue;
            }
            let card = self.embed(embed);
            if self.spoilers.embed(post, embed) {
                parts.push(hidden(
                    format!("embed:{at}:{}", embed.url),
                    "Reveal spoiler",
                    card,
                ));
            } else {
                parts.extend(card);
            }
        }
        for (at, component) in post.components.iter().enumerate() {
            parts.extend(self.component(component, &at.to_string(), false));
        }
        if post.components_v2() && post.components.is_empty() && post.text.is_empty() {
            parts.push(Part::Note("App content unavailable".into()));
        }
        if settings.images && settings.embeds {
            parts.extend(self.gifs());
        }
        if let Some(invite) = &post.invite {
            parts.push(Part::Invite(self.invite(invite)));
        }
        parts
    }

    fn invite(&self, invite: &ActivityInvite) -> InviteCard {
        let post = self.post;
        let live = self.context.live;
        let own = post.user_id == *self.context.workspace.id();
        let presence = live.presences.get(&post.user_id);
        let pending = self.context.pending_invites.get(&post.id);
        let icon = (self.context.settings.images && !self.context.settings.low_data)
            .then(|| {
                invite
                    .app_id
                    .as_deref()
                    .and_then(|id| face::app_icon(id, &invite.icon))
            })
            .flatten();
        let format_party = |size: Option<(u32, u32)>| {
            size.filter(|&(_, max)| max > 0)
                .map(|(cur, max)| SharedString::from(format!("{cur} of {max}")))
        };

        match invite.kind {
            InviteKind::Join => {
                let matched = presence.and_then(|p| {
                    p.activities.iter().find(|a| {
                        invite.app_id.as_deref() == Some(&*a.application_id)
                            && !invite.party_id.is_empty()
                            && a.party_id == invite.party_id
                    })
                });
                let title: SharedString = if !invite.name.is_empty() {
                    invite.name.to_string().into()
                } else if let Some(name) = matched.map(|a| &*a.name).filter(|n| !n.is_empty()) {
                    name.to_owned().into()
                } else {
                    "Unknown game".into()
                };
                let party = format_party(matched.and_then(|a| a.party_size));
                let already_in = !invite.party_id.is_empty()
                    && live
                        .own_activities
                        .iter()
                        .any(|a| !a.party_id.is_empty() && a.party_id == invite.party_id);
                let button = if own {
                    InviteButton::Muted("Invite sent".into())
                } else if already_in {
                    InviteButton::Disabled("Joined".into())
                } else if let Some(label) = pending {
                    InviteButton::Disabled(label.clone())
                } else if let Some(activity) = matched {
                    if activity
                        .party_size
                        .is_some_and(|(cur, max)| max > 0 && cur >= max)
                    {
                        InviteButton::Disabled("Full".into())
                    } else if let Some(app_id) = invite.app_id.clone() {
                        InviteButton::Active {
                            label: "Join".into(),
                            action: InviteAction::Join {
                                user_id: post.user_id.clone(),
                                app_id,
                            },
                        }
                    } else {
                        InviteButton::Muted("Ended".into())
                    }
                } else {
                    InviteButton::Muted("Ended".into())
                };
                InviteCard {
                    icon,
                    listen: false,
                    subtitle: "Game invite",
                    title,
                    party,
                    button,
                }
            }
            InviteKind::Listen => {
                let matched =
                    presence.and_then(|p| p.activities.iter().find(|a| a.can_listen_along()));
                let title: SharedString = if !invite.name.is_empty() {
                    invite.name.to_string().into()
                } else {
                    "Spotify".into()
                };
                let party = format_party(matched.and_then(|a| a.party_size));
                let listening_here = live.listening.as_ref() == Some(&post.user_id);
                let button = if own {
                    InviteButton::Muted("Invite sent".into())
                } else if let Some(label) = pending {
                    InviteButton::Disabled(label.clone())
                } else if listening_here {
                    InviteButton::Active {
                        label: "Stop".into(),
                        action: InviteAction::StopListening,
                    }
                } else if matched.is_some() {
                    InviteButton::Active {
                        label: "Listen along".into(),
                        action: InviteAction::ListenAlong {
                            user_id: post.user_id.clone(),
                        },
                    }
                } else {
                    InviteButton::Muted("Ended".into())
                };
                InviteCard {
                    icon,
                    listen: true,
                    subtitle: "Listen along",
                    title,
                    party,
                    button,
                }
            }
            InviteKind::Request => {
                let matched_own = invite.app_id.as_ref().and_then(|app_id| {
                    live.own_activities
                        .iter()
                        .find(|a| a.joinable() && a.app_id.as_ref() == Some(app_id))
                });
                let title: SharedString = if !invite.name.is_empty() {
                    invite.name.to_string().into()
                } else if let Some(name) = matched_own.map(|a| &*a.name).filter(|n| !n.is_empty()) {
                    name.to_owned().into()
                } else {
                    "Unknown game".into()
                };
                let party = format_party(matched_own.and_then(|a| a.party_size));
                let button = if own {
                    InviteButton::Muted("Request sent".into())
                } else if let Some(label) = pending {
                    InviteButton::Disabled(label.clone())
                } else if let Some(app_id) = invite.app_id.clone()
                    && matched_own.is_some()
                {
                    InviteButton::Active {
                        label: "Invite".into(),
                        action: InviteAction::Invite { app_id },
                    }
                } else {
                    InviteButton::Muted("Ended".into())
                };
                InviteCard {
                    icon,
                    listen: false,
                    subtitle: "Wants to join",
                    title,
                    party,
                    button,
                }
            }
        }
    }

    fn reply(&self) -> Option<Reply> {
        let post = self.post;
        let quote = post.quote.as_deref()?;
        let target = post
            .reply_to
            .as_ref()
            .and_then(|id| self.context.room.message(id));
        let mut text = safe_quote(quote);
        // The preview of a file-only message is its file names.
        if let Some(target) = target
            && target.text.is_empty()
            && target.attachments.iter().any(Attachment::is_spoiler)
        {
            let author = quote.split_once("   ").map_or("", |(author, _)| author);
            text = if author.is_empty() {
                SPOILER_PREVIEW.to_string()
            } else {
                format!("{author}   {SPOILER_PREVIEW}")
            };
        }
        Some(Reply {
            message_id: post
                .reply_to
                .as_ref()
                .map_or_else(SharedString::default, |id| id.to_string().into()),
            text: text.into(),
        })
    }

    /// The line of a join, pin, boost and the like.
    fn system(&self) -> (RichContent, System) {
        let post = self.post;
        let (text, author) = (&*post.text, &*post.author);
        let line = match text.find(author).filter(|_| !author.is_empty()) {
            Some(at) => RichContent::builder()
                .text(&text[..at])
                .styled(
                    author,
                    SpanStyle {
                        semibold: true,
                        ..Default::default()
                    },
                )
                .text(&text[at + author.len()..])
                .build(),
            None => RichContent::plain(text),
        };
        let symbol = match post.kind {
            7 => "➜",
            67 => glyph::CONTACT,
            3 => "\u{e717}",
            6 => "\u{e718}",
            8..=11 => "\u{e735}",
            18 => "\u{e8bd}",
            36..=39 | 58..=62 => "\u{e72e}",
            _ => "\u{e946}",
        };
        // System lines are shaped as text, independently of the SVG widgets.
        #[cfg(target_os = "linux")]
        let symbol = match symbol {
            glyph::CONTACT => "+",
            glyph::CALL => "☎",
            glyph::PIN => "•",
            glyph::FAVORITE_FILLED => "★",
            glyph::CHAT => "▤",
            glyph::LOCK => "◆",
            glyph::INFO => "ⓘ",
            other => other,
        };
        (line, {
            System {
                glyph: symbol.into(),
                font: SharedString::default(),
                good: matches!(post.kind, 7 | 67),
            }
        })
    }
}

/// Converts one message of the context's room.
pub fn row(context: &Context, post: &Post, cx: &mut App) -> Converted {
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
    let mut converter = Converter {
        context,
        post,
        spoilers: Spoilers::of(&post.text),
        boxes: Cell::new(0),
        relative: false,
    };

    let system = is_system_message(post.kind);
    let (body, system) = if system {
        let (line, mut system) = converter.system();
        system.font = if system.glyph == "➜" {
            theme(cx).fonts.ui.clone()
        } else {
            theme(cx).fonts.symbols.clone()
        };
        (Arc::new(line), Some(system))
    } else if hides_link_text(context, post) {
        (Arc::new(RichContent::plain("")), None)
    } else {
        let written = markdown::write(context, post, &post.text);
        (converter.keep(written), None)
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

    let mut message = ChatMessage::new(
        post.id.to_string(),
        author.to_string(),
        time,
        RichContent::plain(""),
    );
    message.body = body;
    message.color = art::index(seed);
    message.plain_name = !settings.name_colors;
    if demo && settings.avatars {
        let pixels = (settings.avatar_size as f32 * context.scale).round() as u32;
        message.avatar = art::portrait(cx, seed, pixels);
    }
    if !demo && settings.avatars {
        let guild = context.room.channel.guild_id.as_deref();
        let own = guild.and_then(|guild| {
            let member = workspace.group(guild)?.member(&post.user_id)?;
            face::in_server(guild, &member.id, &member.guild_avatar)
        });
        message.face = own.or_else(|| face::account(&post.user_id, post.avatar.as_deref()?));
    }
    // The store carries no presence yet; the sample shows nico as idle.
    if demo && settings.presence_dots && &*post.author == "nico" {
        message.presence = Some(Presence::Idle);
    }
    message.app = post.bot;
    message.edited = post.edited;
    message.pinned = post.pinned;
    message.deleted = post.deleted;
    message.full_time = context.locale.full(context.local(post.at)).into();
    message.handle = if post.handle.is_empty() {
        post.user_id.to_string().into()
    } else {
        format!("@{}   ·   {}", post.handle, post.user_id).into()
    };
    message.interaction = (!post.interaction_name.is_empty())
        .then(|| format!("{} used /{}", post.interaction_user, post.interaction_name).into());
    message.ephemeral = post.flags & EPHEMERAL != 0;
    message.reply = converter.reply();

    let access = context.room.channel.access;
    if settings.quick_actions && !post.deleted && system.is_none() {
        let own = post.user_id == *workspace.id();
        message.quick = Some(Quick {
            react: access.react,
            reply: access.send,
            edit: own && access.send,
        });
    }

    if !post.deleted {
        if system.is_some() {
            if post.kind == 7 {
                message.parts = vec![Part::Controls(vec![Control {
                    kind: ControlKind::Secondary,
                    label: "Wave to say hi!".into(),
                    emoji: Some("👋".into()),
                    link: None,
                }])];
            }
        } else {
            message.parts = converter.parts();
            if post.landscape && settings.images {
                let width = settings.image_width.min(320) as f32;
                message.picture = Some(Picture {
                    image: Some(art::sunset(cx)),
                    name: "east-platform.png".into(),
                    width: px(width),
                    height: px((width * 144. / 320.).round()),
                });
            }
        }
        if settings.show_reactions {
            message.reactions = post
                .reactions
                .iter()
                .map(|reaction| Reaction {
                    emoji: match &reaction.id {
                        Some(_) => format!(":{}:", reaction.name).into(),
                        None => reaction.name.to_string().into(),
                    },
                    image: None,
                    art: reaction.id.as_ref().and_then(|id| {
                        face::emoji(&aaacord_types::CustomEmoji {
                            name: reaction.name.clone(),
                            id: id.clone(),
                            animated: reaction.animated,
                        })
                    }),
                    count: reaction.count,
                    mine: reaction.mine,
                })
                .collect();
        }
    }
    message.system = system;
    Converted {
        message,
        relative: converter.relative,
    }
}
