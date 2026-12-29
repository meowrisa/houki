//! What a message keeps hidden. A picture, GIF, video or embed is hidden when its
//! link or file sits inside `||spoiler||` marks, when the file is named `SPOILER_…`,
//! or when a component says so. The C# client draws GIF links from inside spoilers;
//! this one must not.
//!
//! When in doubt this hides: an extra "Reveal" button costs a click, a picture shown
//! by mistake cannot be taken back.

use aaacord_content::{
    links::{Url, resolve_gif, trim_url},
    markdown::{self, Block, Inline},
};
use aaacord_types::{Attachment, Component, Embed, Media, Post};
use std::collections::HashSet;

/// The links of one message, split by whether a spoiler covers them.
#[derive(Debug, Default)]
pub struct Spoilers {
    hidden: HashSet<String>,
    shown: HashSet<String>,
    /// Hidden links as written, in order, for the GIFs among them.
    pub links: Vec<String>,
}

/// One address written in different ways compares equal: scheme, `www.`, a final
/// slash and the fragment do not make a different page.
fn key(link: &str) -> String {
    let trimmed = trim_url(link.trim());
    let Ok(url) = Url::parse(trimmed) else {
        return trimmed.to_ascii_lowercase();
    };
    let host = url.host_str().unwrap_or("").to_ascii_lowercase();
    let host = host.strip_prefix("www.").unwrap_or(&host);
    let mut key = format!("{host}{}", url.path().trim_end_matches('/'));
    if let Some(query) = url.query() {
        key.push('?');
        key.push_str(query);
    }
    key
}

/// Every `http` address written anywhere in `text`.
fn addresses(text: &str) -> Vec<&str> {
    let lower = text.to_ascii_lowercase();
    let mut found = Vec::new();
    let mut at = 0;
    while let Some(start) = lower[at..].find("http").map(|i| at + i) {
        let rest = &lower[start..];
        if !(rest.starts_with("http://") || rest.starts_with("https://")) {
            at = start + 4;
            continue;
        }
        let end = text[start..]
            .find(|c: char| c.is_whitespace() || matches!(c, '<' | '>' | '|' | '`' | '"'))
            .map_or(text.len(), |i| start + i);
        found.push(trim_url(&text[start..end]));
        at = end;
    }
    found
}

/// The `||…||` pairs of the raw text, as byte ranges including the marks.
fn pairs(text: &str) -> Vec<(usize, usize)> {
    let bytes = text.as_bytes();
    let mut pairs = Vec::new();
    let mut open = None;
    let mut at = 0;
    while at + 1 < bytes.len() {
        if bytes[at] == b'\\' {
            at += 2;
        } else if bytes[at] == b'|' && bytes[at + 1] == b'|' {
            match open.take() {
                // `||||` hides nothing and stays text.
                Some(from) if at > from + 2 => pairs.push((from, at + 2)),
                Some(from) => open = Some(from),
                None => open = Some(at),
            }
            at += 2;
        } else {
            at += 1;
        }
    }
    pairs
}

/// The text with everything between spoiler marks replaced, for copying and raw views.
pub fn conceal(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut past = 0;
    for (from, to) in pairs(text) {
        out.push_str(&text[past..from]);
        out.push_str("||Spoiler||");
        past = to;
    }
    out.push_str(&text[past..]);
    out
}

/// Whether the file an address names is marked as a spoiler.
pub fn spoiler_file(address: &str) -> bool {
    let path = address.split(['?', '#']).next().unwrap_or("");
    let name = path.rsplit(['/', '\\', ':']).next().unwrap_or("");
    name.get(..8)
        .is_some_and(|start| start.eq_ignore_ascii_case("SPOILER_"))
}

impl Spoilers {
    pub fn of(text: &str) -> Self {
        let mut found = Self::default();
        if !text.contains("http") && !text.to_ascii_lowercase().contains("http") {
            return found;
        }
        found.walk_blocks(&markdown::parse(text));
        // The raw marks too, in case the text was read differently elsewhere.
        for (from, to) in pairs(text) {
            for link in addresses(&text[from..to]) {
                found.hide(link);
            }
        }
        found.shown.retain(|key| !found.hidden.contains(key));
        found
    }

    fn hide(&mut self, link: &str) {
        let mut new = self.hidden.insert(key(link));
        if let Some(gif) = resolve_gif(link) {
            new |= self.hidden.insert(key(&gif));
        }
        if new {
            self.links.push(link.to_string());
        }
    }

    fn walk_blocks(&mut self, blocks: &[Block]) {
        for block in blocks {
            match block {
                Block::Paragraph(content)
                | Block::Subtext(content)
                | Block::Heading { content, .. } => self.walk(content, false),
                Block::Quote(inner) => self.walk_blocks(inner),
                Block::List(items) => {
                    for item in items {
                        self.walk(&item.content, false);
                    }
                }
                Block::CodeBlock { .. } => {}
            }
        }
    }

    fn walk(&mut self, inlines: &[Inline], hidden: bool) {
        for inline in inlines {
            match inline {
                Inline::Spoiler(inner) => self.walk(inner, true),
                Inline::Bold(inner)
                | Inline::Italic(inner)
                | Inline::Underline(inner)
                | Inline::Strikethrough(inner) => self.walk(inner, hidden),
                Inline::Link(link) if hidden => self.hide(&link.url),
                Inline::Link(link) => {
                    self.shown.insert(key(&link.url));
                    if let Some(gif) = resolve_gif(&link.url) {
                        self.shown.insert(key(&gif));
                    }
                }
                // Nesting past the parser's limit stays literal, marks and all.
                Inline::Text(text) | Inline::Code(text) if hidden || text.contains("||") => {
                    for link in addresses(text) {
                        self.hide(link);
                    }
                }
                _ => {}
            }
        }
    }

    pub fn any(&self) -> bool {
        !self.hidden.is_empty()
    }

    pub fn hides(&self, address: &str) -> bool {
        !address.is_empty() && (spoiler_file(address) || self.hidden.contains(&key(address)))
    }

    pub fn attachment(&self, file: &Attachment) -> bool {
        file.is_spoiler() || self.hides(&file.url) || self.hides(&file.proxy_url)
    }

    /// Whether a media entry is, or names, a hidden file of `post`.
    pub fn media(&self, post: &Post, media: &Media) -> bool {
        self.hides(&media.url)
            || self.hides(&media.proxy_url)
            || post.attachments.iter().any(|file| {
                self.attachment(file)
                    && (!media.id.is_empty() && media.id == file.id
                        || !media.url.is_empty()
                            && (media.url == file.url
                                || media.url.strip_prefix("attachment://") == Some(&*file.name)))
            })
    }

    /// Whether the whole card is hidden: any of its addresses is, or the message hides
    /// a link and this card was made from a link that is not visibly written (sites
    /// redirect, so a hidden link's card need not carry the address as typed).
    pub fn embed(&self, post: &Post, embed: &Embed) -> bool {
        let media = [&embed.image, &embed.thumbnail, &embed.video]
            .into_iter()
            .flatten();
        if self.hides(&embed.url) || media.clone().any(|m| self.media(post, m)) {
            return true;
        }
        if !self.any() {
            return false;
        }
        let shown = std::iter::once(&*embed.url)
            .chain(media.flat_map(|m| [&*m.url, &*m.proxy_url]))
            .any(|address| !address.is_empty() && self.shown.contains(&key(address)));
        // A bot's own card has no address of its own.
        !shown && !(&*embed.kind == "rich" && embed.url.is_empty())
    }

    /// Whether a media component is hidden, apart from its own spoiler flag.
    pub fn component(&self, post: &Post, part: &Component) -> bool {
        part.media
            .as_ref()
            .is_some_and(|media| self.media(post, media))
    }
}

/// A reply line that gives nothing away. `quote` is `author   preview`.
pub fn safe_quote(quote: &str) -> String {
    let (author, preview) = quote.split_once("   ").unwrap_or(("", quote));
    let preview = if preview.contains("||") || preview.to_ascii_uppercase().contains("SPOILER_") {
        aaacord_content::plain::SPOILER_PREVIEW.to_string()
    } else {
        aaacord_content::plain::safe_preview(preview)
    };
    if author.is_empty() {
        preview
    } else {
        format!("{author}   {preview}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn embed(kind: &str, url: &str) -> Embed {
        Embed {
            kind: kind.into(),
            url: url.into(),
            ..Default::default()
        }
    }

    fn post(text: &str) -> Post {
        Post::new("1", "u", "nico", text, chrono::DateTime::UNIX_EPOCH)
    }

    #[test]
    fn links_in_spoilers_are_hidden_however_they_are_written() {
        for text in [
            "||https://media.tenor.com/a/cat.gif||",
            "look ||**https://media.tenor.com/a/cat.gif**|| here",
            "||\nhttps://media.tenor.com/a/cat.gif\n||",
            "> ||https://media.tenor.com/a/cat.gif||",
            "- ||see <https://media.tenor.com/a/cat.gif>||",
            "||[cat](https://media.tenor.com/a/cat.gif)||",
            "||`https://media.tenor.com/a/cat.gif`||",
            "# ||HTTPS://media.tenor.com/a/cat.gif||",
            "|| https://media.tenor.com/a/cat.gif || and https://media.tenor.com/a/cat.gif",
        ] {
            let found = Spoilers::of(text);
            assert!(found.hides("https://media.tenor.com/a/cat.gif"), "{text}");
        }
        let clear = Spoilers::of("||a|| https://media.tenor.com/a/cat.gif");
        assert!(!clear.hides("https://media.tenor.com/a/cat.gif"));
        assert!(!clear.any());
    }

    #[test]
    fn a_giphy_page_in_a_spoiler_hides_the_media_it_stands_for() {
        let found = Spoilers::of("||https://giphy.com/gifs/funny-cat-AbCdEf123456||");
        assert!(found.hides("https://media.giphy.com/media/AbCdEf123456/giphy.gif"));
        assert_eq!(found.links.len(), 1);
    }

    #[test]
    fn cards_of_hidden_links_are_hidden_even_after_a_redirect() {
        let message = post("||https://x.invalid/post/1|| https://ok.invalid/page");
        let found = Spoilers::of(&message.text);
        assert!(found.embed(&message, &embed("link", "https://x.invalid/post/1/")));
        assert!(found.embed(&message, &embed("rich", "https://elsewhere.invalid/post/1")));
        assert!(!found.embed(&message, &embed("article", "https://www.ok.invalid/page")));
        assert!(!found.embed(&message, &embed("rich", "")));
        let plain = post("https://ok.invalid/page");
        assert!(!Spoilers::of(&plain.text).embed(&plain, &embed("link", "https://other.invalid")));
    }

    #[test]
    fn spoiler_files_hide_the_cards_and_components_that_show_them() {
        let mut message = post("");
        message.attachments = vec![Attachment {
            id: "9".into(),
            name: "SPOILER_end.png".into(),
            url: "https://cdn.discordapp.com/attachments/1/2/SPOILER_end.png?ex=1".into(),
            ..Default::default()
        }];
        let found = Spoilers::of("");
        let file = &message.attachments[0];
        assert!(found.attachment(file));
        for media in [
            Media {
                url: "attachment://SPOILER_end.png".into(),
                ..Default::default()
            },
            Media {
                id: "9".into(),
                ..Default::default()
            },
            Media {
                url: file.url.clone(),
                ..Default::default()
            },
        ] {
            assert!(found.media(&message, &media), "{media:?}");
            let mut card = embed("rich", "");
            card.image = Some(media);
            assert!(found.embed(&message, &card));
        }
    }

    #[test]
    fn copies_and_reply_lines_give_nothing_away() {
        assert_eq!(
            conceal("a ||secret https://x.invalid/a.gif|| b ||two|| c \\|| d"),
            "a ||Spoiler|| b ||Spoiler|| c \\|| d"
        );
        assert_eq!(conceal("unpaired || marks"), "unpaired || marks");
        assert_eq!(
            safe_quote("nico   SPOILER_end.png"),
            "nico   Contains a spoiler"
        );
        assert_eq!(safe_quote("nico   ||gone||"), "nico   Contains a spoiler");
        assert_eq!(safe_quote("nico   **hi** there"), "nico   hi there");
    }
}
