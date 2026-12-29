//! GIF links in message text and the media shown for embeds.

use super::{Url, is_cdn, is_embed_media, safe_remote_url, web_link};
use crate::markdown::{self, Block, Inline};
use crate::text::{clean_text, starts_with_ignore_ascii_case};
use aaacord_types::{Embed, Media, Post};
use std::collections::HashSet;

/// A link ending in `.gif` that is safe to save.
pub fn is_gif_url(value: &str) -> bool {
    safe_remote_url(value).is_some_and(|url| has_extension(&url, &[".gif"]))
}

fn has_extension(url: &Url, extensions: &[&str]) -> bool {
    let path = url.path().to_ascii_lowercase();
    extensions.iter().any(|extension| path.ends_with(extension))
}

fn is_giphy_page(url: &Url) -> bool {
    matches!(
        url.host_str(),
        Some("giphy.com" | "www.giphy.com" | "m.giphy.com")
    )
}

fn giphy_id(path: &str) -> Option<&str> {
    let mut parts = path.split('/').filter(|part| !part.is_empty());
    let head = parts.next()?.to_ascii_lowercase();
    let mut id = parts.next()?;
    if !matches!(head.as_str(), "gifs" | "embed" | "media") {
        return None;
    }
    if head == "gifs" {
        id = id.rsplit('-').next()?;
    }
    ((6..=32).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric())).then_some(id)
}

/// A playable address on the embed allowlist. Giphy page links map to their media.
pub fn resolve_gif(value: &str) -> Option<String> {
    let url = safe_remote_url(value)?;
    if is_giphy_page(&url)
        && let Some(id) = giphy_id(url.path())
    {
        return Some(format!("https://media.giphy.com/media/{id}/giphy.gif"));
    }
    (has_extension(&url, &[".gif", ".mp4", ".webm"]) && is_embed_media(&url))
        .then(|| url.to_string())
}

/// Bare links anywhere in the raw text, stopping at whitespace and `<>()`.
fn text_links(text: &str) -> Vec<&str> {
    let mut links = Vec::new();
    let mut at = 0;
    while at < text.len() {
        let rest = &text[at..];
        let scheme = ["http://", "https://"]
            .into_iter()
            .find(|scheme| starts_with_ignore_ascii_case(rest, scheme));
        if let Some(scheme) = scheme {
            let end = rest
                .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '(' | ')'))
                .unwrap_or(rest.len());
            if end > scheme.len() {
                let link = &rest[..end];
                links.push(link.trim_end_matches(['.', ',', ';', ':', '!', '?']));
                at += end;
                continue;
            }
        }
        at += rest.chars().next().map_or(1, char::len_utf8);
    }
    links
}

/// Playable addresses for every GIF link in the text, in order.
pub fn gif_links(text: &str) -> Vec<String> {
    text_links(text)
        .into_iter()
        .filter_map(resolve_gif)
        .collect()
}

/// A GIF link to draw under a message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InlineGif {
    pub url: String,
    /// Play as a silent looping video rather than an animated image.
    pub video: bool,
}

fn embed_shows(embed: &Embed, link: &str) -> bool {
    let media = [&embed.image, &embed.video, &embed.thumbnail]
        .into_iter()
        .flatten()
        .flat_map(|m| [&*m.url, &*m.proxy_url]);
    std::iter::once(&*embed.url)
        .chain(media)
        .any(|shown| !shown.is_empty() && shown.eq_ignore_ascii_case(link))
}

/// Link targets outside spoilers and code. Recursion follows the parser's bounded
/// nesting.
fn inline_links<'a>(inlines: &'a [Inline], links: &mut Vec<&'a str>) {
    for inline in inlines {
        match inline {
            Inline::Link(link) => links.push(&link.url),
            Inline::Bold(inner)
            | Inline::Italic(inner)
            | Inline::Underline(inner)
            | Inline::Strikethrough(inner) => inline_links(inner, links),
            _ => {}
        }
    }
}

fn block_links<'a>(blocks: &'a [Block], links: &mut Vec<&'a str>) {
    for block in blocks {
        match block {
            Block::Paragraph(content)
            | Block::Subtext(content)
            | Block::Heading { content, .. } => inline_links(content, links),
            Block::Quote(inner) => block_links(inner, links),
            Block::List(items) => {
                for item in items {
                    inline_links(&item.content, links);
                }
            }
            Block::CodeBlock { .. } => {}
        }
    }
}

/// Up to three GIF links that no attachment or embed card already shows. Links
/// come from the same parse as the message body, so one hidden in a spoiler or
/// code is never drawn.
pub fn inline_gifs(post: &Post) -> Vec<InlineGif> {
    let mut shown = Vec::new();
    if post.deleted {
        return shown;
    }
    let blocks = markdown::parse(&post.text);
    let mut visible = Vec::new();
    block_links(&blocks, &mut visible);
    let mut seen = HashSet::new();
    for link in visible.into_iter().filter_map(resolve_gif) {
        if shown.len() == 3 {
            break;
        }
        if !seen.insert(link.to_ascii_lowercase())
            || post
                .attachments
                .iter()
                .any(|a| a.url.eq_ignore_ascii_case(&link))
            || post.embeds.iter().any(|embed| embed_shows(embed, &link))
        {
            continue;
        }
        if let Some(url) = web_link(&link) {
            let video = has_extension(&url, &[".mp4", ".webm"]);
            shown.push(InlineGif { url: link, video });
        }
    }
    shown
}

/// A GIF found in a message, ready to be saved as a favorite.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MessageGif {
    pub url: String,
    pub preview_url: String,
    pub title: String,
    pub tags: [&'static str; 2],
    pub width: u32,
    pub height: u32,
}

#[derive(Default)]
struct Found {
    gifs: Vec<MessageGif>,
    seen: HashSet<String>,
}

impl Found {
    fn add(&mut self, url: &str, title: &str, kind: &'static str, preview: &str, size: (u32, u32)) {
        let Some(url) = safe_remote_url(url) else {
            return;
        };
        let url = url.to_string();
        if !self.seen.insert(url.to_ascii_lowercase()) {
            return;
        }
        let mut title = clean_text(title, 120);
        if title.is_empty() {
            title = "GIF".into();
        }
        let preview_url =
            safe_remote_url(preview).map_or_else(|| url.clone(), |preview| preview.to_string());
        self.gifs.push(MessageGif {
            url,
            preview_url,
            title,
            tags: ["discord", kind],
            width: size.0,
            height: size.1,
        });
    }
}

fn file_stem(path: &str) -> &str {
    let name = path.rsplit(['/', '\\']).next().unwrap_or(path);
    name.rsplit_once('.').map_or(name, |(stem, _)| stem)
}

fn link_title(link: &str) -> String {
    let Some(url) = web_link(link) else {
        return String::new();
    };
    let mut name = file_stem(url.path());
    let parts: Vec<&str> = url.path().split('/').filter(|p| !p.is_empty()).collect();
    if is_giphy_page(&url) && parts.len() >= 2 && parts[0].eq_ignore_ascii_case("gifs") {
        name = match parts[1].rfind('-') {
            Some(dash) if dash > 0 => &parts[1][..dash],
            _ => parts[1],
        };
    }
    name.replace(['-', '_'], " ").trim().to_owned()
}

/// GIF attachments, embeds and links of a message, without duplicates.
pub fn message_gifs(post: &Post) -> Vec<MessageGif> {
    let mut found = Found::default();
    for file in &post.attachments {
        let gif = &*file.content_type == "image/gif"
            || file.name.to_ascii_lowercase().ends_with(".gif")
            || is_gif_url(&file.url);
        if gif {
            let size = (file.width, file.height);
            found.add(&file.url, file_stem(&file.name), "attachment", "", size);
        }
    }
    for embed in &post.embeds {
        fn url_of(media: &Option<Media>) -> &str {
            media.as_ref().map_or("", |m| &m.url)
        }
        fn proxy_of(media: &Option<Media>) -> &str {
            media.as_ref().map_or("", |m| &m.proxy_url)
        }
        let mut url = [
            url_of(&embed.image),
            url_of(&embed.video),
            url_of(&embed.thumbnail),
            proxy_of(&embed.thumbnail),
            proxy_of(&embed.image),
            &*embed.url,
        ]
        .into_iter()
        .find(|candidate| is_gif_url(candidate));
        let mut preview = "";
        if url.is_none() && embed.kind.eq_ignore_ascii_case("gifv") {
            preview = [
                url_of(&embed.thumbnail),
                proxy_of(&embed.thumbnail),
                proxy_of(&embed.image),
                url_of(&embed.image),
            ]
            .into_iter()
            .find(|candidate| safe_remote_url(candidate).is_some())
            .unwrap_or("");
            url = if safe_remote_url(&embed.url).is_some() {
                Some(&embed.url)
            } else {
                Some(preview).filter(|p| !p.is_empty())
            };
        }
        if let Some(url) = url {
            let title = [&*embed.title, &*embed.provider]
                .into_iter()
                .find(|title| !title.is_empty())
                .unwrap_or("GIF");
            found.add(url, title, "embed", preview, (0, 0));
        }
    }
    for link in text_links(&post.text) {
        let media = if is_gif_url(link) {
            Some(link.to_owned())
        } else {
            resolve_gif(link)
        };
        if let Some(media) = media {
            let title = link_title(link);
            let title = if title.is_empty() { "GIF link" } else { &title };
            found.add(&media, title, "link", "", (0, 0));
        }
    }
    found.gifs
}

/// The Discord-hosted address of a piece of embed or component media, preferring
/// the proxy.
pub fn cdn_source(media: &Media) -> Option<Url> {
    [&media.proxy_url, &media.url]
        .into_iter()
        .filter_map(|link| web_link(link))
        .find(is_cdn)
}

/// [`cdn_source`], falling back to the Tenor and Giphy media hosts.
pub fn embed_source(media: &Media) -> Option<Url> {
    cdn_source(media).or_else(|| {
        [&media.proxy_url, &media.url]
            .into_iter()
            .filter_map(|link| web_link(link))
            .find(is_embed_media)
    })
}

/// An embed that is only media, to be drawn without a card.
pub fn is_bare_media_embed(embed: &Embed) -> bool {
    embed.title.is_empty()
        && embed.body.is_empty()
        && embed.author.is_empty()
        && embed.footer.is_empty()
        && embed.fields.is_empty()
        && ["gifv", "image", "video"]
            .iter()
            .any(|kind| embed.kind.eq_ignore_ascii_case(kind))
}

/// Whether the message is only the link that one of its embeds already shows. The
/// caller also requires images and embeds to be enabled.
pub fn hides_link_text(post: &Post) -> bool {
    if post.deleted || post.edited {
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
    let playable = |media: &Option<Media>| media.as_ref().and_then(embed_source).is_some();
    post.embeds.iter().any(|embed| {
        let shows = playable(&embed.video)
            || playable(&embed.image)
            || is_bare_media_embed(embed) && playable(&embed.thumbnail);
        shows
            && (same(&embed.url)
                || [&embed.image, &embed.video, &embed.thumbnail]
                    .into_iter()
                    .flatten()
                    .any(|media| same(&media.url)))
    })
}
