//! Wraps text runs and fixed-size inline boxes together, and maps points to text offsets.
//! Nothing here touches GPUI, so it is tested with a fixed-width measurer.

use super::content::{RichContent, RunKind};
use std::{collections::HashSet, ops::Range};
use unicode_segmentation::UnicodeSegmentation;

/// Shown in place of a spoiler that has not been revealed.
pub const SPOILER_LABEL: &str = "  Spoiler  ";

/// Vertical metrics of one font style inside its own line box.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FontBox {
    /// Distance from the top of the line box to the baseline.
    pub above: f32,
    /// Distance from the baseline to the bottom.
    pub below: f32,
}

pub trait Measure {
    /// Advance width of `text` in the style of run `run`.
    fn width(&mut self, run: usize, text: &str) -> f32;
    /// Advance width of a hidden spoiler label covering run `run`.
    fn cover_width(&mut self, run: usize, text: &str) -> f32 {
        self.width(run, text)
    }
    /// Line box of run `run`; `None` asks for the base style.
    fn font_box(&mut self, run: Option<usize>) -> FontBox;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PieceKind {
    Text,
    Image,
    /// A hidden spoiler: one box, selected and clicked as a whole.
    Spoiler,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Piece {
    pub kind: PieceKind,
    pub run: usize,
    /// Byte range in the content's text.
    pub range: Range<usize>,
    pub x: f32,
    pub width: f32,
}

#[derive(Clone, Debug, Default)]
pub struct Line {
    pub pieces: Vec<Piece>,
    pub top: f32,
    pub height: f32,
    /// From the top of the line.
    pub baseline: f32,
    /// Offsets this line covers, including a trailing break.
    pub range: Range<usize>,
}

#[derive(Clone, Debug, Default)]
pub struct Layout {
    pub lines: Vec<Line>,
    /// Widest line, ignoring hanging spaces.
    pub width: f32,
    pub height: f32,
}

/// How far an inline box of `height` reaches below the baseline, so emoji sit centred on
/// the text rather than on top of it.
pub fn baseline_drop(height: f32) -> f32 {
    (height * 0.2).round()
}

struct Token {
    kind: PieceKind,
    run: usize,
    range: Range<usize>,
    width: f32,
    space: bool,
    /// A line may start before this token.
    breaks: bool,
}

fn is_wide(character: char) -> bool {
    // Scripts written without spaces between words.
    matches!(character as u32,
        0x1100..=0x11FF | 0x2E80..=0x9FFF | 0xA960..=0xA97F | 0xAC00..=0xD7FF
        | 0xF900..=0xFAFF | 0xFF00..=0xFF60 | 0x20000..=0x3FFFF)
}

fn tokenize(
    content: &RichContent,
    revealed: &HashSet<u32>,
    measure: &mut dyn Measure,
) -> Vec<Option<Token>> {
    let mut tokens: Vec<Option<Token>> = Vec::new();
    let mut hidden = None;
    // A break is allowed at the start, after a space, around boxes and between wide letters.
    let mut may_break = true;
    for (index, run) in content.runs().iter().enumerate() {
        if let Some(id) = run.style.spoiler
            && !revealed.contains(&id)
        {
            if hidden != Some(id) {
                hidden = Some(id);
                let range = content
                    .spoiler_range(id)
                    .unwrap_or_else(|| run.range.clone());
                tokens.push(Some(Token {
                    kind: PieceKind::Spoiler,
                    run: index,
                    range,
                    width: measure.cover_width(index, SPOILER_LABEL),
                    space: false,
                    breaks: true,
                }));
                may_break = true;
            }
            continue;
        }
        match run.kind {
            RunKind::Break => {
                tokens.push(None);
                may_break = true;
            }
            RunKind::Image { width, .. } => {
                tokens.push(Some(Token {
                    kind: PieceKind::Image,
                    run: index,
                    range: run.range.clone(),
                    width,
                    space: false,
                    breaks: true,
                }));
                may_break = true;
            }
            RunKind::Text => {
                let text = &content.text()[run.range.clone()];
                let mut start = 0;
                let mut push = |from: usize, to: usize, space: bool, breaks: bool| {
                    if from == to {
                        return;
                    }
                    let width = measure.width(index, &text[from..to]);
                    tokens.push(Some(Token {
                        kind: PieceKind::Text,
                        run: index,
                        range: run.range.start + from..run.range.start + to,
                        width,
                        space,
                        breaks,
                    }));
                };
                let mut current_space = None;
                let mut breaks_here = may_break;
                for (at, character) in text.char_indices() {
                    let space = character == ' ' || character == '\t';
                    let wide = is_wide(character);
                    match current_space {
                        None => current_space = Some(space),
                        Some(was) if was != space || wide => {
                            push(start, at, was, breaks_here);
                            // A word may start after a space; wide letters break anywhere.
                            breaks_here = was || wide;
                            start = at;
                            current_space = Some(space);
                        }
                        Some(_) => {}
                    }
                }
                let last_space = current_space.unwrap_or(false);
                push(start, text.len(), last_space, breaks_here);
                may_break = last_space || text.chars().next_back().is_some_and(is_wide);
            }
        }
    }
    tokens
}

struct Builder {
    lines: Vec<Line>,
    pieces: Vec<Piece>,
    x: f32,
    /// Right edge of the last visible (not space) piece.
    ink: f32,
    width: f32,
    start: usize,
    end: usize,
}

impl Builder {
    fn push(&mut self, token: &Token) {
        let piece = Piece {
            kind: token.kind,
            run: token.run,
            range: token.range.clone(),
            x: self.x,
            width: token.width,
        };
        self.x += token.width;
        if !token.space {
            self.ink = self.x;
        }
        self.end = token.range.end;
        // Neighbouring text of one run is shaped together.
        if let Some(last) = self.pieces.last_mut()
            && last.kind == PieceKind::Text
            && piece.kind == PieceKind::Text
            && last.run == piece.run
            && last.range.end == piece.range.start
        {
            last.range.end = piece.range.end;
            last.width += piece.width;
            return;
        }
        self.pieces.push(piece);
    }

    fn finish(&mut self) {
        self.width = self.width.max(self.ink);
        self.lines.push(Line {
            pieces: std::mem::take(&mut self.pieces),
            range: self.start..self.end,
            ..Default::default()
        });
        self.start = self.end;
        self.x = 0.;
        self.ink = 0.;
    }
}

/// Wraps `content` to `max_width` pixels. `None` means unlimited.
pub fn wrap(
    content: &RichContent,
    max_width: Option<f32>,
    revealed: &HashSet<u32>,
    measure: &mut dyn Measure,
) -> Layout {
    let max = max_width.unwrap_or(f32::INFINITY);
    let tokens = tokenize(content, revealed, measure);
    let mut builder = Builder {
        lines: Vec::new(),
        pieces: Vec::new(),
        x: 0.,
        ink: 0.,
        width: 0.,
        start: 0,
        end: 0,
    };
    let mut at = 0;
    while at < tokens.len() {
        let Some(token) = &tokens[at] else {
            // An explicit break: the newline byte belongs to the line it ends.
            builder.end += 1;
            builder.finish();
            at += 1;
            continue;
        };
        if token.space {
            builder.push(token);
            at += 1;
            continue;
        }
        // Gather the unbreakable cluster starting here.
        let mut last = at + 1;
        while let Some(Some(next)) = tokens.get(last) {
            if next.breaks || next.space {
                break;
            }
            last += 1;
        }
        let cluster: Vec<&Token> = tokens[at..last].iter().flatten().collect();
        let width: f32 = cluster.iter().map(|t| t.width).sum();
        // Half a pixel of slack absorbs shaping round-off when measuring at max-content.
        if builder.x > 0. && builder.x + width > max + 0.5 {
            builder.finish();
        }
        for token in cluster {
            if token.kind != PieceKind::Text || builder.x + token.width <= max + 0.5 {
                builder.push(token);
                continue;
            }
            split_long(content, token, max, measure, &mut builder);
        }
        at = last;
    }
    // Content ending in a break keeps the empty line after it.
    let ends_in_break = matches!(tokens.last(), Some(None));
    if !builder.pieces.is_empty() || ends_in_break {
        builder.finish();
    }

    let mut layout = Layout {
        width: builder.width,
        height: 0.,
        lines: builder.lines,
    };
    let base = measure.font_box(None);
    for line in &mut layout.lines {
        let (mut above, mut below) = (0f32, 0f32);
        for piece in &line.pieces {
            match content.runs()[piece.run].kind {
                RunKind::Image { height, .. } if piece.kind == PieceKind::Image => {
                    let drop = baseline_drop(height);
                    above = above.max(height - drop);
                    below = below.max(drop);
                }
                _ => {
                    let font = measure.font_box(Some(piece.run));
                    above = above.max(font.above);
                    below = below.max(font.below);
                }
            }
        }
        // A line of only pictures still shares the base text's metrics.
        above = above.max(if line.pieces.iter().all(|p| p.kind != PieceKind::Text) {
            base.above
        } else {
            0.
        });
        below = below.max(if line.pieces.iter().all(|p| p.kind != PieceKind::Text) {
            base.below
        } else {
            0.
        });
        line.top = layout.height;
        line.baseline = above;
        line.height = above + below;
        layout.height += line.height;
    }
    layout
}

/// A single word wider than the line breaks between graphemes.
fn split_long(
    content: &RichContent,
    token: &Token,
    max: f32,
    measure: &mut dyn Measure,
    builder: &mut Builder,
) {
    let text = &content.text()[token.range.clone()];
    let mut from = 0;
    while from < text.len() {
        let room = max + 0.5 - builder.x;
        let mut fit = 0;
        let mut width = 0.;
        for (at, grapheme) in text[from..].grapheme_indices(true) {
            let end = at + grapheme.len();
            let next = measure.width(token.run, &text[from..from + end]);
            if next > room && (fit > 0 || builder.x > 0.) {
                break;
            }
            fit = end;
            width = next;
            if next > room {
                break;
            }
        }
        if fit == 0 {
            builder.finish();
            continue;
        }
        builder.push(&Token {
            kind: PieceKind::Text,
            run: token.run,
            range: token.range.start + from..token.range.start + from + fit,
            width,
            space: false,
            breaks: true,
        });
        from += fit;
        if from < text.len() {
            builder.finish();
        }
    }
}

impl Layout {
    /// The line at height `y`, clamped to the first and last.
    pub fn line_at(&self, y: f32) -> Option<&Line> {
        self.lines
            .iter()
            .find(|line| y < line.top + line.height)
            .or_else(|| self.lines.last())
    }

    /// The piece exactly under a point, for links and spoilers.
    pub fn piece_at(&self, x: f32, y: f32) -> Option<&Piece> {
        if y < 0. || y >= self.height {
            return None;
        }
        self.line_at(y)?
            .pieces
            .iter()
            .find(|piece| x >= piece.x && x < piece.x + piece.width)
    }

    /// The nearest text offset to a point. `index_in` maps an x inside a text piece to a
    /// byte index relative to the piece.
    pub fn offset_at(&self, x: f32, y: f32, index_in: &dyn Fn(&Piece, f32) -> usize) -> usize {
        let Some(line) = self.line_at(y) else {
            return 0;
        };
        if y < 0. {
            return line.range.start;
        }
        if y >= self.height {
            return line.range.end;
        }
        let Some(first) = line.pieces.first() else {
            return line.range.start;
        };
        if x <= first.x {
            return first.range.start;
        }
        for piece in &line.pieces {
            if x < piece.x + piece.width {
                return match piece.kind {
                    PieceKind::Text => {
                        piece.range.start + index_in(piece, x - piece.x).min(piece.range.len())
                    }
                    _ if x < piece.x + piece.width / 2. => piece.range.start,
                    _ => piece.range.end,
                };
            }
        }
        line.pieces.last().map_or(line.range.start, |p| p.range.end)
    }
}

/// Byte range of the word at `offset`, for double-click.
pub fn word_at(text: &str, offset: usize) -> Range<usize> {
    let mut last = 0..0;
    for (start, word) in text.split_word_bound_indices() {
        last = start..start + word.len();
        if offset < last.end {
            return last;
        }
    }
    last
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every character is 10 px wide; text boxes are 13 above and 4 below the baseline.
    struct Fixed;

    impl Measure for Fixed {
        fn width(&mut self, _: usize, text: &str) -> f32 {
            text.chars().count() as f32 * 10.
        }
        fn font_box(&mut self, _: Option<usize>) -> FontBox {
            FontBox {
                above: 13.,
                below: 4.,
            }
        }
    }

    fn lay(content: &RichContent, width: f32) -> Layout {
        wrap(content, Some(width), &HashSet::new(), &mut Fixed)
    }

    fn lines(content: &RichContent, layout: &Layout) -> Vec<String> {
        layout
            .lines
            .iter()
            .map(|line| {
                line.pieces
                    .iter()
                    .map(|p| &content.text()[p.range.clone()])
                    .collect()
            })
            .collect()
    }

    fn index(_: &Piece, x: f32) -> usize {
        ((x + 5.) / 10.) as usize
    }

    #[test]
    fn words_wrap_and_trailing_spaces_hang() {
        let content = RichContent::plain("the quick brown fox");
        let layout = lay(&content, 90.);
        assert_eq!(lines(&content, &layout), ["the quick ", "brown fox"]);
        assert_eq!(layout.width, 90.);
        assert_eq!(layout.height, 34.);
    }

    #[test]
    fn a_word_split_across_styles_stays_together() {
        let content = RichContent::builder().text("aaaa foo").bold("bar").build();
        let layout = lay(&content, 90.);
        assert_eq!(lines(&content, &layout), ["aaaa ", "foobar"]);
    }

    #[test]
    fn a_long_word_breaks_between_graphemes() {
        let content = RichContent::plain("ab cdefghijklm");
        let layout = lay(&content, 50.);
        assert_eq!(lines(&content, &layout), ["ab ", "cdefg", "hijkl", "m"]);
    }

    #[test]
    fn explicit_breaks_keep_empty_lines() {
        let content = RichContent::plain("a\n\nb\n");
        let layout = lay(&content, 500.);
        assert_eq!(layout.lines.len(), 4);
        assert_eq!(layout.lines[1].pieces.len(), 0);
        assert_eq!(layout.height, 68.);
        assert_eq!(layout.lines[1].range, 2..3);
    }

    #[test]
    fn inline_boxes_wrap_as_units_and_raise_the_line() {
        let content = RichContent::builder()
            .text("abc ")
            .emoji(":x:", None, 30.)
            .emoji(":y:", None, 30.)
            .build();
        let layout = lay(&content, 70.);
        assert_eq!(layout.lines.len(), 2);
        assert_eq!(layout.lines[0].pieces.len(), 2);
        // 30 px box: 24 above the baseline, 6 below.
        assert_eq!(layout.lines[0].baseline, 24.);
        assert_eq!(layout.lines[0].height, 30.);
        assert_eq!(layout.lines[1].height, 30.);
    }

    #[test]
    fn text_and_boxes_share_a_baseline() {
        let content = RichContent::builder()
            .text("a ")
            .emoji(":x:", None, 18.)
            .build();
        let layout = lay(&content, 500.);
        assert_eq!(layout.lines[0].baseline, 14.);
        assert_eq!(layout.lines[0].height, 18.);
    }

    #[test]
    fn hidden_spoilers_are_one_box_and_reveal_to_text() {
        let content = RichContent::builder()
            .text("x ")
            .spoiler(7, |b| b.text("a very long secret"))
            .build();
        let hidden = lay(&content, 500.);
        let piece = hidden.lines[0].pieces.last().unwrap();
        assert_eq!(piece.kind, PieceKind::Spoiler);
        assert_eq!(piece.width, SPOILER_LABEL.len() as f32 * 10.);
        let shown = wrap(&content, Some(500.), &HashSet::from([7]), &mut Fixed);
        assert_eq!(shown.lines[0].pieces.last().unwrap().kind, PieceKind::Text);
    }

    #[test]
    fn points_map_to_offsets_across_lines() {
        let content = RichContent::plain("the quick brown fox");
        let layout = lay(&content, 90.);
        assert_eq!(layout.offset_at(0., 5., &index), 0);
        assert_eq!(layout.offset_at(42., 5., &index), 4);
        assert_eq!(layout.offset_at(900., 5., &index), 10);
        assert_eq!(layout.offset_at(11., 20., &index), 11);
        assert_eq!(layout.offset_at(5., -3., &index), 0);
        assert_eq!(layout.offset_at(5., 99., &index), content.len());
    }

    #[test]
    fn boxes_split_selection_at_their_middle() {
        let content = RichContent::builder()
            .text("ab")
            .emoji(":x:", None, 20.)
            .text("cd")
            .build();
        let layout = lay(&content, 500.);
        assert_eq!(layout.offset_at(24., 2., &index), 2);
        assert_eq!(layout.offset_at(36., 2., &index), 5);
    }

    #[test]
    fn only_the_piece_under_the_pointer_is_hit() {
        let content = RichContent::builder()
            .text("go ")
            .url("here", "https://example.invalid")
            .build();
        let layout = lay(&content, 500.);
        assert_eq!(layout.piece_at(35., 3.).map(|p| p.run), Some(1));
        assert_eq!(layout.piece_at(10., 3.).map(|p| p.run), Some(0));
        assert!(layout.piece_at(200., 3.).is_none());
        assert!(layout.piece_at(35., 40.).is_none());
    }

    #[test]
    fn wide_scripts_break_between_letters() {
        let content = RichContent::plain("日本語テキスト");
        let layout = lay(&content, 40.);
        assert_eq!(lines(&content, &layout), ["日本語テ", "キスト"]);
    }

    #[test]
    fn double_click_selects_a_word() {
        assert_eq!(word_at("hello, world", 2), 0..5);
        assert_eq!(word_at("hello, world", 8), 7..12);
        assert_eq!(word_at("hello", 99), 0..5);
    }
}
