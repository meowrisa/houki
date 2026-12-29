//! Hand-written matchers for the message token grammar. Every closing-delimiter
//! search is remembered, so scanning a text from left to right stays linear even
//! when thousands of openers have no closer.

use crate::text::starts_with_ignore_ascii_case;

/// The last forward search, reused while it still answers a later start.
#[derive(Clone, Copy, Default)]
struct Seek {
    from: usize,
    hit: Option<usize>,
    ready: bool,
}

impl Seek {
    fn find(&mut self, from: usize, search: impl FnOnce() -> Option<usize>) -> Option<usize> {
        if !self.ready || from < self.from || self.hit.is_some_and(|hit| hit < from) {
            *self = Self {
                from,
                hit: search(),
                ready: true,
            };
        }
        self.hit
    }
}

fn position(bytes: &[u8], from: usize, matches: impl Fn(u8) -> bool) -> Option<usize> {
    bytes
        .get(from..)?
        .iter()
        .position(|&b| matches(b))
        .map(|i| from + i)
}

fn position_of(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    bytes
        .get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|i| from + i)
}

/// A scanner over one text. Each matcher takes the byte offset of a candidate
/// opener and returns the offset just past the token.
pub(crate) struct Scanner<'a> {
    pub text: &'a str,
    fence: Seek,
    tick: Seek,
    bars: Seek,
    bracket: Seek,
    /// One slot per delimiter and width, so their start offsets never interleave.
    wrapped: [Seek; 5],
    /// Start and end of the last masked-link target run.
    target: (usize, usize),
}

impl<'a> Scanner<'a> {
    pub fn new(text: &'a str) -> Self {
        Self {
            text,
            fence: Seek::default(),
            tick: Seek::default(),
            bars: Seek::default(),
            bracket: Seek::default(),
            wrapped: [Seek::default(); 5],
            target: (usize::MAX, 0),
        }
    }

    fn bytes(&self) -> &'a [u8] {
        self.text.as_bytes()
    }

    fn starts(&self, at: usize, prefix: &[u8]) -> bool {
        self.bytes()
            .get(at..)
            .is_some_and(|rest| rest.starts_with(prefix))
    }

    /// `\*`, `\# `, `\-# `, `\. ` and the other Discord escapes.
    pub fn escape(&self, at: usize) -> Option<usize> {
        if !self.starts(at, b"\\") {
            return None;
        }
        let rest = &self.bytes()[at + 1..];
        let spaced = |skip: usize| (rest.get(skip) == Some(&b' ')).then(|| at + skip + 2);
        match *rest.first()? {
            b'\\' | b'*' | b'_' | b'~' | b'|' | b'`' => Some(at + 2),
            marker @ (b'#' | b'>') => {
                spaced(rest.iter().take(3).take_while(|&&b| b == marker).count())
            }
            b'-' => spaced(if rest.get(1) == Some(&b'#') { 2 } else { 1 }),
            b'.' => spaced(1),
            _ => None,
        }
    }

    /// Three backticks, anything, three backticks.
    pub fn fence(&mut self, at: usize) -> Option<usize> {
        if !self.starts(at, b"```") {
            return None;
        }
        let bytes = self.bytes();
        self.fence
            .find(at + 3, || position_of(bytes, at + 3, b"```"))
            .map(|end| end + 3)
    }

    /// Inline code on one line.
    pub fn code(&mut self, at: usize) -> Option<usize> {
        if !self.starts(at, b"`") {
            return None;
        }
        let bytes = self.bytes();
        let end = self.tick.find(at + 1, || {
            position(bytes, at + 1, |b| b == b'`' || b == b'\n')
        })?;
        (bytes[end] == b'`' && end > at + 1).then_some(end + 1)
    }

    /// `||hidden||`, which may span lines.
    pub fn spoiler(&mut self, at: usize) -> Option<usize> {
        if !self.starts(at, b"||") {
            return None;
        }
        let bytes = self.bytes();
        self.bars
            .find(at + 3, || position_of(bytes, at + 3, b"||"))
            .map(|end| end + 2)
    }

    /// `width` copies of `delimiter` around text on one line without it.
    pub fn wrapped(&mut self, at: usize, delimiter: u8, width: usize) -> Option<usize> {
        let marker = [delimiter; 3];
        if !self.starts(at, &marker[..width]) {
            return None;
        }
        let slot = match (delimiter, width) {
            (b'*', 1..=3) => width - 1,
            (b'_', _) => 3,
            _ => 4,
        };
        let (bytes, from) = (self.bytes(), at + width);
        let end = self.wrapped[slot].find(from, || {
            position(bytes, from, |b| b == delimiter || b == b'\n')
        })?;
        (end > from && self.starts(end, &marker[..width])).then_some(end + width)
    }

    fn run(&self, from: usize, stop: impl Fn(char) -> bool) -> usize {
        self.text[from..]
            .find(stop)
            .map_or(self.text.len(), |i| from + i)
    }

    /// Offset after `http://` or `https://`.
    fn scheme(&self, at: usize, any_case: bool) -> Option<usize> {
        let rest = self.text.get(at..)?;
        ["http://", "https://"].into_iter().find_map(|scheme| {
            let found = if any_case {
                starts_with_ignore_ascii_case(rest, scheme)
            } else {
                rest.starts_with(scheme)
            };
            found.then_some(at + scheme.len())
        })
    }

    /// A bare link, ending at whitespace, angle brackets, a backtick or a bar.
    pub fn url(&self, at: usize) -> Option<usize> {
        let from = self.scheme(at, true)?;
        let end = self.run(from, |c| {
            c.is_whitespace() || matches!(c, '<' | '>' | '`' | '|')
        });
        (end > from).then_some(end)
    }

    /// `[label](http://target)`; returns the end of the label and of the token.
    pub fn masked(&mut self, at: usize, any_case: bool) -> Option<(usize, usize)> {
        if !self.starts(at, b"[") {
            return None;
        }
        let bytes = self.bytes();
        let label_end = self.bracket.find(at + 1, || {
            position(bytes, at + 1, |b| b == b']' || b == b'\n')
        })?;
        if bytes[label_end] != b']' || label_end == at + 1 || !self.starts(label_end + 1, b"(") {
            return None;
        }
        let from = self.scheme(label_end + 2, any_case)?;
        if self.target.0 != from {
            let stop = |c: char| c.is_whitespace() || matches!(c, '(' | ')' | '<' | '>');
            self.target = (from, self.run(from, stop));
        }
        let end = self.target.1;
        (end > from && self.starts(end, b")")).then_some((label_end, end + 1))
    }

    fn digits(&self, from: usize) -> usize {
        self.bytes()[from.min(self.text.len())..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count()
    }

    /// `<@1>`, `<@!1>`, `<@&1>` or `<#1>`; returns the sigil and the end.
    pub fn mention(&self, at: usize) -> Option<(&'static str, usize)> {
        let sigil = ["<@!", "<@&", "<@", "<#"]
            .into_iter()
            .find(|sigil| self.starts(at, sigil.as_bytes()))?;
        let from = at + sigil.len();
        let end = from + self.digits(from);
        (end > from && self.starts(end, b">")).then_some((sigil, end + 1))
    }

    /// `<t:seconds>` or `<t:seconds:style>`.
    pub fn timestamp(&self, at: usize) -> Option<usize> {
        if !self.starts(at, b"<t:") {
            return None;
        }
        let mut end = at + 3 + usize::from(self.starts(at + 3, b"-"));
        let digits = self.digits(end);
        if !(1..=12).contains(&digits) {
            return None;
        }
        end += digits;
        if self.starts(end, b":")
            && self
                .bytes()
                .get(end + 1)
                .is_some_and(|b| b"tTdDfFRsS".contains(b))
        {
            end += 2;
        }
        self.starts(end, b">").then_some(end + 1)
    }

    /// `@here` or `@everyone` not followed by a word character.
    pub fn broadcast(&self, at: usize) -> Option<usize> {
        let word = ["@here", "@everyone"]
            .into_iter()
            .find(|word| self.starts(at, word.as_bytes()))?;
        let end = at + word.len();
        let next = self.text[end..].chars().next();
        (!next.is_some_and(|c| c.is_alphanumeric() || c == '_')).then_some(end)
    }
}
