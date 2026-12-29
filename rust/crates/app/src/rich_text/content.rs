//! Styled message text as plain data: runs of text, fixed-size inline pictures and breaks.
//! Colors are named by role, so the same content survives a theme switch.

use crate::media::Source;
use gpui::{RenderImage, SharedString};
use std::{collections::HashSet, ops::Range, sync::Arc};

/// What a click on a span means. The owner decides what to do with it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Link {
    Url(SharedString),
    User(SharedString),
    Channel(SharedString),
    /// A message id, for reply lines.
    Message(SharedString),
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Tone {
    #[default]
    Ink,
    Faint,
    Accent,
    Danger,
    Good,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fill {
    /// Mentions.
    Selection,
    /// Code.
    Base,
    Hover,
    /// Timestamps.
    Bar,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct SpanStyle {
    pub bold: bool,
    pub semibold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strike: bool,
    /// Code font on the inset color.
    pub code: bool,
    pub tone: Tone,
    pub fill: Option<Fill>,
    /// Overrides the base font size, for headers and small print.
    pub size: Option<f32>,
    pub link: Option<Link>,
    pub spoiler: Option<u32>,
    /// What copying this run yields instead of what is drawn, such as `> ` for a quote bar.
    pub copy_as: Option<&'static str>,
}

#[derive(Clone, Debug)]
pub enum RunKind {
    Text,
    /// A custom or Unicode emoji picture.
    Image {
        /// A picture the caller already has.
        image: Option<Arc<RenderImage>>,
        /// Otherwise it is looked up when drawn, so only visible emoji are decoded.
        source: Option<Source>,
        /// Drawn while there is no picture: the emoji itself, or a custom one's initial.
        label: Option<SharedString>,
        width: f32,
        height: f32,
    },
    Break,
}

#[derive(Clone, Debug)]
pub struct Run {
    pub kind: RunKind,
    /// Byte range in `RichContent::text`.
    pub range: Range<usize>,
    pub style: SpanStyle,
}

/// Immutable message text. `text` is what copying yields; an emoji contributes its name.
#[derive(Clone, Debug, Default)]
pub struct RichContent {
    text: String,
    runs: Vec<Run>,
}

impl RichContent {
    pub fn builder() -> Builder {
        Builder::default()
    }

    /// Unstyled text; newlines become breaks.
    pub fn plain(text: &str) -> Self {
        Self::builder().text(text).build()
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn runs(&self) -> &[Run] {
        &self.runs
    }

    /// A copy with faint small print after the last word, such as "(edited)".
    pub fn with_mark(&self, mark: &str) -> Self {
        Builder {
            content: self.clone(),
        }
        .styled(
            mark,
            SpanStyle {
                tone: Tone::Faint,
                size: Some(11.),
                ..Default::default()
            },
        )
        .build()
    }

    pub fn len(&self) -> usize {
        self.text.len()
    }

    pub fn is_empty(&self) -> bool {
        self.runs.is_empty()
    }

    /// The byte range covered by one spoiler.
    pub fn spoiler_range(&self, id: u32) -> Option<Range<usize>> {
        let mut runs = self.runs.iter().filter(|run| run.style.spoiler == Some(id));
        let first = runs.next()?.range.clone();
        let end = runs.next_back().map_or(first.end, |run| run.range.end);
        Some(first.start..end)
    }

    /// The text a selection copies. Spoilers that are still hidden stay hidden.
    pub fn copy(&self, range: Range<usize>, revealed: &HashSet<u32>) -> String {
        let mut out = String::new();
        let mut hidden_done = None;
        for run in &self.runs {
            let start = run.range.start.max(range.start);
            let end = run.range.end.min(range.end);
            if start >= end {
                continue;
            }
            if let Some(id) = run.style.spoiler
                && !revealed.contains(&id)
            {
                if hidden_done != Some(id) {
                    out.push_str("Spoiler");
                    hidden_done = Some(id);
                }
                continue;
            }
            match run.kind {
                _ if run.style.copy_as.is_some() => {
                    out.push_str(run.style.copy_as.unwrap_or_default());
                }
                // A picture is copied whole or not at all.
                RunKind::Image { .. } => out.push_str(&self.text[run.range.clone()]),
                _ => out.push_str(self.text.get(start..end).unwrap_or_default()),
            }
        }
        out
    }
}

#[derive(Default)]
pub struct Builder {
    content: RichContent,
}

impl Builder {
    fn push(&mut self, kind: RunKind, text: &str, style: SpanStyle) {
        if text.is_empty() {
            return;
        }
        let start = self.content.text.len();
        self.content.text.push_str(text);
        self.content.runs.push(Run {
            kind,
            range: start..self.content.text.len(),
            style,
        });
    }

    /// Appends styled text, turning newlines into breaks.
    pub fn styled(mut self, text: &str, style: SpanStyle) -> Self {
        for (index, line) in text.split('\n').enumerate() {
            if index > 0 {
                self = self.newline();
            }
            self.push(RunKind::Text, line.trim_end_matches('\r'), style.clone());
        }
        self
    }

    pub fn text(self, text: &str) -> Self {
        self.styled(text, SpanStyle::default())
    }

    pub fn bold(self, text: &str) -> Self {
        self.styled(
            text,
            SpanStyle {
                bold: true,
                ..Default::default()
            },
        )
    }

    pub fn code(self, text: &str) -> Self {
        self.styled(
            text,
            SpanStyle {
                code: true,
                fill: Some(Fill::Base),
                ..Default::default()
            },
        )
    }

    pub fn url(self, label: &str, url: impl Into<SharedString>) -> Self {
        self.styled(
            label,
            SpanStyle {
                tone: Tone::Accent,
                underline: true,
                link: Some(Link::Url(url.into())),
                ..Default::default()
            },
        )
    }

    /// `@name`, `@here` or a role: accent on the selection color.
    pub fn mention(self, label: &str, link: Option<Link>) -> Self {
        self.styled(
            label,
            SpanStyle {
                tone: Tone::Accent,
                fill: Some(Fill::Selection),
                semibold: link.is_none(),
                link,
                ..Default::default()
            },
        )
    }

    pub fn image(
        mut self,
        alt: &str,
        image: Option<Arc<RenderImage>>,
        width: f32,
        height: f32,
    ) -> Self {
        self.push(
            RunKind::Image {
                image,
                source: None,
                label: None,
                width,
                height,
            },
            alt,
            SpanStyle::default(),
        );
        self
    }

    /// A square picture resolved when it is drawn.
    pub fn picture(
        mut self,
        alt: &str,
        source: Option<Source>,
        label: impl Into<SharedString>,
        size: f32,
    ) -> Self {
        self.push(
            RunKind::Image {
                image: None,
                source,
                label: Some(label.into()),
                width: size,
                height: size,
            },
            alt,
            SpanStyle::default(),
        );
        self
    }

    /// A square inline emoji.
    pub fn emoji(self, alt: &str, image: Option<Arc<RenderImage>>, size: f32) -> Self {
        self.image(alt, image, size, size)
    }

    pub fn newline(mut self) -> Self {
        self.push(RunKind::Break, "\n", SpanStyle::default());
        self
    }

    /// Marks everything `inner` appends as one spoiler.
    pub fn spoiler(mut self, id: u32, inner: impl FnOnce(Builder) -> Builder) -> Self {
        let first = self.content.runs.len();
        self = inner(self);
        for run in &mut self.content.runs[first..] {
            run.style.spoiler = Some(id);
        }
        self
    }

    /// How many runs are written, to mark what follows with [`Self::hide_from`].
    pub fn mark(&self) -> usize {
        self.content.runs.len()
    }

    /// Marks everything appended since `first` as one spoiler.
    pub fn hide_from(mut self, first: usize, id: u32) -> Self {
        for run in self.content.runs.iter_mut().skip(first) {
            run.style.spoiler = Some(id);
        }
        self
    }

    pub fn build(self) -> RichContent {
        self.content
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn newlines_become_breaks_and_text_round_trips() {
        let content = RichContent::plain("one\r\ntwo\n\nthree");
        assert_eq!(content.text(), "one\ntwo\n\nthree");
        let breaks = content
            .runs()
            .iter()
            .filter(|run| matches!(run.kind, RunKind::Break))
            .count();
        assert_eq!(breaks, 3);
    }

    #[test]
    fn copy_keeps_hidden_spoilers_hidden() {
        let content = RichContent::builder()
            .text("see ")
            .spoiler(1, |b| b.text("the ").bold("end"))
            .text(" now")
            .build();
        let all = 0..content.len();
        assert_eq!(
            content.copy(all.clone(), &HashSet::new()),
            "see Spoiler now"
        );
        assert_eq!(content.copy(all, &HashSet::from([1])), "see the end now");
        assert_eq!(content.spoiler_range(1), Some(4..11));
    }

    #[test]
    fn copy_takes_partial_text_and_whole_emoji() {
        let content = RichContent::builder()
            .text("hi ")
            .emoji(":wave:", None, 18.)
            .text(" there")
            .build();
        assert_eq!(content.copy(1..3, &HashSet::new()), "i ");
        assert_eq!(content.copy(3..5, &HashSet::new()), ":wave:");
    }
}
