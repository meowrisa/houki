//! Message text as a block and inline tree for the UI to draw.
//!
//! The grammar is Discord's common constructs as the C# client reads them. Bold,
//! italic, underline and strikethrough stay on one line and cannot contain their
//! own delimiter; code blocks and spoilers may span lines. Tokens are case
//! sensitive except the `http` scheme.
//!
//! Scanning is linear for any input and nesting is bounded by [`MAX_NESTING`]
//! and [`MAX_QUOTE_DEPTH`], so hostile messages cannot stall or overflow.

mod blocks;
mod inline;

use crate::links::DiscordLink;
use crate::times::TimestampStyle;
use aaacord_types::{CustomEmoji, Id};

pub use crate::emoji::only_emoji;

/// Deepest nesting of styled spans; deeper content stays plain text.
pub const MAX_NESTING: u32 = 8;
/// Most `> ` markers read on one line; further ones stay literal.
pub const MAX_QUOTE_DEPTH: u8 = 8;

#[derive(Clone, Debug, PartialEq)]
pub enum Block {
    /// Consecutive plain lines, joined by [`Inline::LineBreak`]. Empty for a
    /// blank line between other blocks.
    Paragraph(Vec<Inline>),
    Heading {
        /// 1 to 3.
        level: u8,
        content: Vec<Inline>,
    },
    /// `-# small print`.
    Subtext(Vec<Inline>),
    Quote(Vec<Block>),
    /// Adjacent list lines. Nesting is in each item's `depth`.
    List(Vec<ListItem>),
    CodeBlock {
        language: Option<String>,
        code: String,
    },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum LineStyle {
    #[default]
    Normal,
    Heading(u8),
    Subtext,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ListItem {
    /// Nesting level, one per two spaces of indentation, at most 10.
    pub depth: u8,
    /// The number as written; `None` for a bullet.
    pub number: Option<u32>,
    pub style: LineStyle,
    pub content: Vec<Inline>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Link {
    /// The normalized address to open. Confirm with the user before opening.
    pub url: String,
    /// What to show.
    pub text: String,
    /// `[text](url)`, where the text may not match the address.
    pub masked: bool,
    /// Set for Discord channel and message links. For a bare one the UI may show
    /// the room's name in place of the address.
    pub discord: Option<DiscordLink>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Inline {
    Text(String),
    LineBreak,
    Bold(Vec<Inline>),
    Italic(Vec<Inline>),
    Underline(Vec<Inline>),
    Strikethrough(Vec<Inline>),
    /// Hidden until clicked. Links inside must not be clickable while hidden.
    Spoiler(Vec<Inline>),
    Code(String),
    Link(Link),
    UserMention(Id),
    RoleMention(Id),
    ChannelMention(Id),
    Everyone,
    Here,
    CustomEmoji(CustomEmoji),
    /// One Unicode emoji sequence.
    Emoji(String),
    Timestamp {
        /// Seconds since the Unix epoch, within years 1 to 9999.
        unix: i64,
        style: TimestampStyle,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Options {
    /// When off, styling stays literal. Mentions, emoji, timestamps, bare links
    /// and spoilers still apply.
    pub markdown: bool,
    /// Headings, subtext, quotes and lists.
    pub blocks: bool,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            markdown: true,
            blocks: true,
        }
    }
}

/// Parses message text with every construct enabled.
pub fn parse(text: &str) -> Vec<Block> {
    parse_with(text, Options::default())
}

pub fn parse_with(text: &str, options: Options) -> Vec<Block> {
    blocks::parse(text, options)
}
