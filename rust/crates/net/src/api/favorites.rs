//! Bounds-checked readers for Discord's custom status and frecency settings.
//! Malformed input yields what was readable, never a panic.

use base64::{Engine as _, engine::general_purpose::STANDARD};
use sha2::{Digest, Sha256};

const MAX_READ: usize = 500;
const MAX_FAVORITES: usize = 200;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FavoriteGif {
    /// First 12 hex digits of the URL's SHA-256.
    pub id: String,
    pub title: String,
    pub url: String,
    pub preview_url: String,
    pub width: u32,
    pub height: u32,
}

enum Field<'a> {
    Varint(u64),
    Fixed(u64),
    Bytes(&'a [u8]),
    Skipped,
}

fn varint(data: &[u8], pos: &mut usize) -> Option<u64> {
    let mut value = 0u64;
    for shift in (0..64).step_by(7) {
        let byte = *data.get(*pos)?;
        *pos += 1;
        value |= u64::from(byte & 0x7F) << shift;
        if byte & 0x80 == 0 {
            return Some(value);
        }
    }
    None
}

fn next<'a>(data: &'a [u8], pos: &mut usize) -> Option<(u64, Field<'a>)> {
    let tag = varint(data, pos)?;
    let field = tag >> 3;
    if field == 0 {
        return None;
    }
    let value = match tag & 7 {
        0 => Field::Varint(varint(data, pos)?),
        2 => {
            let length = usize::try_from(varint(data, pos)?).ok()?;
            let end = pos.checked_add(length)?;
            let slice = data.get(*pos..end)?;
            *pos = end;
            Field::Bytes(slice)
        }
        wire @ (1 | 5) => {
            let end = *pos + if wire == 1 { 8 } else { 4 };
            let slice = data.get(*pos..end)?;
            *pos = end;
            match slice.try_into() {
                Ok(bytes) => Field::Fixed(u64::from_le_bytes(bytes)),
                Err(_) => Field::Skipped,
            }
        }
        _ => return None,
    };
    Some((field, value))
}

fn fields(data: &[u8]) -> impl Iterator<Item = (u64, Field<'_>)> {
    let mut pos = 0;
    std::iter::from_fn(move || next(data, &mut pos))
}

fn safe_url(value: &str) -> Option<String> {
    let text = value.trim();
    if text.is_empty() || text.len() > 2048 || text.chars().any(char::is_control) {
        return None;
    }
    let url = url::Url::parse(text).ok()?;
    let safe = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some_and(|h| !h.is_empty());
    safe.then(|| url.into())
}

fn clean_text(value: &str, max: usize) -> String {
    let mut out = String::new();
    let mut count = 0;
    let mut space = false;
    for c in value.chars() {
        if c.is_control() {
            continue;
        }
        if c.is_whitespace() {
            space = count > 0;
            continue;
        }
        if space {
            if count + 1 >= max {
                break;
            }
            out.push(' ');
            count += 1;
            space = false;
        }
        if count >= max {
            break;
        }
        out.push(c);
        count += 1;
    }
    out.trim_end().to_owned()
}

fn title(url: &str) -> String {
    let Ok(url) = url::Url::parse(url) else {
        return "GIF".into();
    };
    let file = url.path().rsplit('/').next().unwrap_or("");
    let stem = file.rsplit_once('.').map_or(file, |(stem, _)| stem);
    let slug = stem.replace(['-', '_'], " ");
    let slug = clean_text(slug.trim(), 120);
    if slug.is_empty() { "GIF".into() } else { slug }
}

fn entry(data: &[u8]) -> Option<(u64, FavoriteGif)> {
    let (mut key, mut src) = (String::new(), String::new());
    let (mut width, mut height, mut order) = (0u64, 0u64, 0u64);
    for (field, value) in fields(data) {
        match (field, value) {
            (1, Field::Bytes(b)) => key = String::from_utf8_lossy(b).into_owned(),
            (2, Field::Bytes(value)) => {
                for (field, value) in fields(value) {
                    match (field, value) {
                        (2, Field::Bytes(b)) => src = String::from_utf8_lossy(b).into_owned(),
                        (3, Field::Varint(v)) => width = v.min(10_000),
                        (4, Field::Varint(v)) => height = v.min(10_000),
                        (5, Field::Varint(v)) => order = v,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    let url = safe_url(&key).or_else(|| safe_url(&src))?;
    let preview_url = safe_url(&src).unwrap_or_else(|| url.clone());
    let digest = Sha256::digest(url.as_bytes());
    let id = digest.iter().take(6).map(|b| format!("{b:02x}")).collect();
    let item = FavoriteGif {
        id,
        title: title(&url),
        preview_url,
        width: width as u32,
        height: height as u32,
        url,
    };
    Some((order, item))
}

/// The custom status in the account settings that READY and `USER_SETTINGS_PROTO_UPDATE`
/// carry as Base64: field 11 (status) -> field 2 (custom) -> {1: text, 2: emoji id,
/// 3: emoji name, 4: when it expires}. `None` when the settings say nothing about it.
pub fn decode_custom_status(settings: &str, now_ms: u64) -> Option<CustomStatus> {
    let data = STANDARD.decode(settings).ok()?;
    let status = fields(&data).find_map(|field| match field {
        (11, Field::Bytes(status)) => Some(status),
        _ => None,
    })?;
    let mut found = CustomStatus::default();
    let custom = fields(status).find_map(|field| match field {
        (2, Field::Bytes(custom)) => Some(custom),
        _ => None,
    });
    let (mut id, mut name) = (0, String::new());
    for field in fields(custom.unwrap_or_default()) {
        match field {
            (1, Field::Bytes(text)) => {
                found.text = clean_text(&String::from_utf8_lossy(text), 128);
            }
            (2, Field::Fixed(value)) => id = value,
            (3, Field::Bytes(value)) => name = clean_text(&String::from_utf8_lossy(value), 32),
            (4, Field::Fixed(at)) if at != 0 && at <= now_ms => {
                return Some(CustomStatus::default());
            }
            _ => {}
        }
    }
    found.emoji = match id {
        0 => name,
        _ => format!("<:{name}:{id}>"),
    };
    Some(found)
}

/// Empty when none is set.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CustomStatus {
    /// A Unicode emoji or a `<:name:id>` token.
    pub emoji: String,
    pub text: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct EmojiFrecencyEntry {
    pub key: String,
    pub total_uses: u32,
    pub recent_uses: Vec<u64>,
    pub frecency: i32,
}

impl EmojiFrecencyEntry {
    /// The weights of the ten newest uses added up, and how many those were.
    fn recent_score(&self, now_ms: u64) -> (u64, u64) {
        let mut uses = self.recent_uses.clone();
        uses.retain(|&ts| ts != 0);
        uses.sort_unstable_by(|a, b| b.cmp(a));
        uses.truncate(10);
        let score = uses
            .iter()
            .map(|&ts| match now_ms.saturating_sub(ts) / 86_400_000 {
                0..=3 => 100,
                4..=15 => 70,
                16..=30 => 50,
                31..=45 => 30,
                46..=80 => 10,
                _ => 1,
            })
            .sum();
        (score, uses.len() as u64)
    }

    // Tolerates odd data: without recent uses, the saved frecency is all there is.
    fn saved_frecency(&self) -> Option<i64> {
        (self.frecency > 0).then(|| self.frecency.into())
    }

    /// Discord's rank of a reaction, `max_total` being the most uses any reaction has.
    pub fn reaction_frecency(&self, now_ms: u64, max_total: u32) -> Option<i64> {
        let (score, count) = self.recent_score(now_ms);
        if count == 0 {
            return self.saved_frecency();
        }
        let share = f64::from(self.total_uses) / f64::from(max_total.max(1));
        Some((1000.0 * (share * 0.2 + score as f64 / 1000.0 * 0.8)) as i64)
    }

    /// The same for an emoji typed into messages.
    pub fn general_frecency(&self, now_ms: u64) -> Option<i64> {
        let (score, count) = self.recent_score(now_ms);
        if count == 0 {
            return self.saved_frecency();
        }
        Some((u64::from(self.total_uses) * score).div_ceil(count) as i64)
    }
}

/// Gateway updates omit unchanged fields. A present, empty field clears its list.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FrecencySettings {
    pub favorite_gifs: Option<Vec<FavoriteGif>>,
    pub favorite_emojis: Option<Vec<String>>,
    pub emoji_frecency: Option<Vec<EmojiFrecencyEntry>>,
    pub emoji_reaction_frecency: Option<Vec<EmojiFrecencyEntry>>,
}

impl FrecencySettings {
    pub fn is_empty(&self) -> bool {
        self.favorite_gifs.is_none()
            && self.favorite_emojis.is_none()
            && self.emoji_frecency.is_none()
            && self.emoji_reaction_frecency.is_none()
    }

    pub fn from_base64(encoded: &str) -> Self {
        STANDARD
            .decode(encoded)
            .map(|bytes| decode_frecency_settings(&bytes))
            .unwrap_or_default()
    }
}

fn emoji_key(data: &[u8]) -> Option<String> {
    let key = std::str::from_utf8(data).ok()?;
    (!key.trim().is_empty() && key.chars().count() <= 128 && !key.chars().any(char::is_control))
        .then(|| key.to_owned())
}

fn emoji_entry(data: &[u8]) -> Option<EmojiFrecencyEntry> {
    const MAX_RECENT: usize = 64;
    let mut item = EmojiFrecencyEntry::default();
    for field in fields(data) {
        match field {
            (1, Field::Bytes(key)) => item.key = emoji_key(key)?,
            (2, Field::Bytes(value)) => {
                for field in fields(value) {
                    match field {
                        (1, Field::Varint(v)) => item.total_uses = v.min(u32::MAX.into()) as u32,
                        (2, Field::Varint(ts)) if item.recent_uses.len() < MAX_RECENT => {
                            item.recent_uses.push(ts)
                        }
                        (2, Field::Bytes(packed)) => {
                            let mut pos = 0;
                            while item.recent_uses.len() < MAX_RECENT {
                                let Some(ts) = varint(packed, &mut pos) else {
                                    break;
                                };
                                item.recent_uses.push(ts);
                            }
                        }
                        (3, Field::Varint(v)) => item.frecency = v as i32,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
    (!item.key.is_empty()).then_some(item)
}

fn append_entries<T>(out: &mut Vec<T>, data: &[u8], limit: usize, decode: fn(&[u8]) -> Option<T>) {
    let remaining = limit.saturating_sub(out.len());
    out.extend(
        fields(data)
            .filter_map(|field| match field {
                (1, Field::Bytes(value)) => decode(value),
                _ => None,
            })
            .take(remaining),
    );
}

pub fn decode_frecency_settings(data: &[u8]) -> FrecencySettings {
    let mut result = FrecencySettings::default();
    let mut gifs = None;
    for field in fields(data) {
        match field {
            (2, Field::Bytes(b)) => {
                append_entries(gifs.get_or_insert_default(), b, MAX_READ, entry)
            }
            (5, Field::Bytes(b)) => append_entries(
                result.favorite_emojis.get_or_insert_default(),
                b,
                250,
                emoji_key,
            ),
            (6, Field::Bytes(b)) => append_entries(
                result.emoji_frecency.get_or_insert_default(),
                b,
                MAX_READ,
                emoji_entry,
            ),
            (13, Field::Bytes(b)) => append_entries(
                result.emoji_reaction_frecency.get_or_insert_default(),
                b,
                MAX_READ,
                emoji_entry,
            ),
            _ => {}
        }
    }
    // Newest first, at most 200.
    result.favorite_gifs = gifs.map(|mut entries| {
        entries.sort_by_key(|a| std::cmp::Reverse(a.0));
        entries
            .into_iter()
            .take(MAX_FAVORITES)
            .map(|(_, item)| item)
            .collect()
    });
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_custom_status_is_read_until_it_expires() {
        // {11: {2: {1: "Sweeping", 3: a broom}}}
        let mut custom = b"\x0a\x08Sweeping\x1a\x04\xf0\x9f\xa7\xb9".to_vec();
        let wrap = |custom: &[u8]| {
            let mut status = vec![0x12, custom.len() as u8];
            status.extend(custom);
            let mut settings = vec![0x5a, status.len() as u8];
            settings.extend(status);
            STANDARD.encode(settings)
        };
        let found = decode_custom_status(&wrap(&custom), 1_000).expect("a status");
        assert_eq!((&*found.text, &*found.emoji), ("Sweeping", "🧹"));

        // 4: when it ends.
        custom.push(0x21);
        custom.extend(2_000u64.to_le_bytes());
        let read = |now| decode_custom_status(&wrap(&custom), now).expect("a status");
        assert_eq!(read(1_000).text, "Sweeping");
        assert_eq!(read(2_000), CustomStatus::default());

        // Cleared is not the same as not mentioned.
        let cleared = STANDARD.encode([0x5a, 0x00]);
        assert_eq!(
            decode_custom_status(&cleared, 0),
            Some(CustomStatus::default())
        );
        assert_eq!(decode_custom_status("", 0), None);
        assert_eq!(decode_custom_status("not base64", 0), None);
        assert_eq!(
            decode_custom_status(&STANDARD.encode([0x5a, 0x7f]), 0),
            None
        );
    }
}
