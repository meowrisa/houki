//! The bundled Twemoji archive. The caller supplies its bytes; nothing is fetched.

use std::io::{Read, Seek};
use zip::ZipArchive;

/// Larger than any glyph in the pinned archive; a bigger entry is refused.
const MAX_GLYPH_BYTES: u64 = 1024 * 1024;

/// Asset names to try in order: the exact sequence, then without FE0F. Some
/// joined sequences keep FE0F in their file name and keycaps do not.
pub fn twemoji_names(emoji: &str) -> Vec<String> {
    let name = |keep_selector: bool| {
        let points: Vec<String> = emoji
            .chars()
            .filter(|&c| keep_selector || c != '\u{FE0F}')
            .map(|c| format!("{:x}", u32::from(c)))
            .collect();
        format!("{}.png", points.join("-"))
    };
    let mut names = vec![name(true)];
    if emoji.contains('\u{FE0F}') {
        names.push(name(false));
    }
    names
}

#[derive(Debug, thiserror::Error)]
#[error("the emoji archive cannot be read: {0}")]
pub struct TwemojiError(#[from] zip::result::ZipError);

/// The archive with its name index, built once when opened.
pub struct TwemojiArchive<R> {
    archive: ZipArchive<R>,
}

impl<R: Read + Seek> TwemojiArchive<R> {
    /// Takes `Cursor::new(bytes)` or any seekable reader.
    pub fn open(reader: R) -> Result<Self, TwemojiError> {
        Ok(Self {
            archive: ZipArchive::new(reader)?,
        })
    }

    fn index_of(&self, emoji: &str) -> Option<usize> {
        twemoji_names(emoji)
            .iter()
            .find_map(|name| self.archive.index_for_name(name))
    }

    pub fn contains(&self, emoji: &str) -> bool {
        self.index_of(emoji).is_some()
    }

    /// The PNG for one emoji sequence, decompressed on demand.
    pub fn png(&mut self, emoji: &str) -> Option<Vec<u8>> {
        let index = self.index_of(emoji)?;
        let entry = self.archive.by_index(index).ok()?;
        if entry.size() > MAX_GLYPH_BYTES {
            return None;
        }
        let mut bytes = Vec::with_capacity(entry.size() as usize);
        entry.take(MAX_GLYPH_BYTES).read_to_end(&mut bytes).ok()?;
        Some(bytes)
    }
}
