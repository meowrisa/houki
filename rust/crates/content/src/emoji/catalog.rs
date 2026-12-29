//! The picker's Unicode entries, their searchable names, and ranking.

use super::{custom_token, parse_custom};
use crate::text::contains_ignore_case;
use aaacord_types::CustomEmoji;
use std::collections::HashMap;

/// Unicode emoji offered by the picker, in display order.
#[rustfmt::skip]
pub static COMMON: &[&str] = &[
    "😀", "😃", "😄", "😁", "😆", "😅", "😂", "🤣", "😊", "😇", "🙂", "🙃", "😉", "😌", "😍", "🥰",
    "😘", "😗", "😙", "😚", "😋", "😛", "😝", "😜", "🤪", "🤨", "🧐", "🤓", "😎", "🤩", "🥳", "😏",
    "😒", "😞", "😔", "😟", "😕", "🙁", "☹️", "😣", "😖", "😫", "😩", "🥺", "😢", "😭", "😤", "😠",
    "😡", "🤬", "🤯", "😳", "🥵", "🥶", "😱", "😨", "😰", "😥", "😓", "🤗", "🤔", "🤭", "🤫", "🤥",
    "😶", "😐", "😑", "😬", "🙄", "😯", "😦", "😧", "😮", "😲", "🥱", "😴", "🤤", "😪", "😵", "🤐",
    "🥴", "🤢", "🤮", "🤧", "😷", "🤒", "🤕", "🤑", "🤠", "😈", "👿", "👹", "👺", "🤡", "💩", "👻",
    "💀", "👽", "👾", "🤖", "🎃", "😺", "😸", "😹", "😻", "😼", "😽", "🙀", "😿", "😾", "👋", "🤚",
    "🖐️", "✋", "🖖", "👌", "🤌", "🤏", "✌️", "🤞", "🤟", "🤘", "🤙", "👈", "👉", "👆", "👇", "☝️",
    "👍", "👎", "✊", "👊", "🤛", "🤜", "👏", "🙌", "👐", "🤲", "🤝", "🙏", "✍️", "💅", "🤳", "💪",
    "🦾", "🦿", "🦵", "🦶", "👂", "🦻", "👃", "🧠", "🫀", "🫁", "🦷", "🦴", "👀", "👁️", "👅", "👄",
    "💋", "🩸", "❤️", "🧡", "💛", "💚", "💙", "💜", "🖤", "🤍", "🤎", "💔", "❣️", "💕", "💞", "💓",
    "💗", "💖", "💘", "💝", "💟", "✨", "⭐", "🌟", "💫", "⚡", "🔥", "💥", "💯", "🎉", "🎊", "🎈",
    "🎁", "🏆", "🥇", "🥈", "🥉", "🎯", "🎮", "🕹️", "🎲", "🧩", "🎨", "🖌️", "🖍️", "📌", "📍", "📎",
    "✅", "❌", "❓", "❗", "💬", "💭", "👑", "💎", "🔔", "🔕", "🔒", "🔓", "🔑", "🛠️", "⚙️", "🧪",
    "🚀", "🌙", "☀️", "🌈", "☁️", "🌧️", "❄️", "🌊", "🌲", "🌳", "🌴", "🌵", "🍀", "🌸", "🌼", "🌻",
    "🍎", "🍊", "🍋", "🍉", "🍇", "🍓", "🫐", "🍒", "🍑", "🥝", "🍕", "🍔", "🍟", "🌮", "🍣", "🍜",
    "☕", "🍵", "🧋", "🍺", "🍻", "🥂", "🍰", "🍪", "🍫", "🍿", "🎵", "🎶", "🎧", "🎤", "🎸", "🥁",
    "🏠", "🏡", "🏢", "🌆", "🌃", "🌉", "🗺️", "🧭", "⏰", "⌛", "📅", "📝", "📚", "💡", "🔍", "🧲",
    "🐾", "🪱", "🏳️‍🌈", "❤️‍🔥", "1️⃣", "👩‍💻"
];

/// The name of the [`COMMON`] entry at the same index.
#[rustfmt::skip]
static NAMES: &[&str] = &[
    "grinning", "grinning big eyes", "grinning smiling eyes", "beaming", "squinting", "sweat smile", "joy", "rofl", "blush", "halo", "slight smile", "upside down", "wink", "relieved", "heart eyes", "smiling hearts",
    "kiss heart", "kissing", "kissing smiling eyes", "kissing closed eyes", "yum", "tongue", "squinting tongue", "winking tongue", "zany", "raised eyebrow", "monocle", "nerd", "sunglasses", "star struck", "partying", "smirk",
    "unamused", "disappointed", "pensive", "worried", "confused", "slight frown", "frowning", "persevering", "confounded", "tired", "weary", "pleading", "cry", "sob", "triumph", "angry",
    "rage", "cursing", "exploding head", "flushed", "hot", "cold", "scream", "fearful", "anxious", "sad relieved", "downcast sweat", "hug", "thinking", "hand over mouth", "shushing", "lying",
    "no mouth", "neutral", "expressionless", "grimacing", "rolling eyes", "hushed", "frowning open mouth", "anguished", "open mouth", "astonished", "yawning", "sleeping", "drooling", "sleepy", "dizzy", "zipper mouth",
    "woozy", "nauseated", "vomiting", "sneezing", "mask", "thermometer", "head bandage", "money mouth", "cowboy", "smiling devil", "angry devil", "ogre", "goblin", "clown", "poop", "ghost",
    "skull", "alien", "space invader", "robot", "pumpkin", "smiley cat", "grinning cat", "joy cat", "heart eyes cat", "smirk cat", "kissing cat", "weary cat", "crying cat", "pouting cat", "wave", "raised back hand",
    "hand splayed", "raised hand", "vulcan", "ok hand", "pinched fingers", "pinching hand", "victory", "crossed fingers", "love you", "horns", "call me", "left", "right", "up", "down", "index up",
    "thumbs up", "thumbs down", "fist", "punch", "left fist", "right fist", "clap", "raised hands", "open hands", "palms up", "handshake", "pray", "writing", "nail polish", "selfie", "muscle",
    "mechanical arm", "mechanical leg", "leg", "foot", "ear", "ear hearing aid", "nose", "brain", "heart organ", "lungs", "tooth", "bone", "eyes", "eye", "tongue", "lips",
    "kiss", "blood", "red heart", "orange heart", "yellow heart", "green heart", "blue heart", "purple heart", "black heart", "white heart", "brown heart", "broken heart", "heart exclamation", "two hearts", "revolving hearts", "beating heart",
    "growing heart", "sparkling heart", "heart arrow", "heart gift", "heart decoration", "sparkles", "star", "glowing star", "dizzy", "zap", "fire", "boom", "hundred", "tada", "confetti", "balloon",
    "gift", "trophy", "first", "second", "third", "dart", "video game", "joystick", "dice", "puzzle", "art", "paintbrush", "crayon", "pushpin", "round pushpin", "paperclip",
    "check", "cross", "question", "exclamation", "speech", "thought", "crown", "gem", "bell", "no bell", "lock", "unlock", "key", "hammer wrench", "gear", "test tube",
    "rocket", "moon", "sun", "rainbow", "cloud", "rain", "snowflake", "wave", "evergreen", "tree", "palm", "cactus", "clover", "blossom", "flower", "sunflower",
    "apple", "orange", "lemon", "watermelon", "grapes", "strawberry", "blueberries", "cherries", "peach", "kiwi", "pizza", "burger", "fries", "taco", "sushi", "noodles",
    "coffee", "tea", "bubble tea", "beer", "beers", "clink", "cake", "cookie", "chocolate", "popcorn", "note", "notes", "headphones", "microphone", "guitar", "drum",
    "house", "garden", "office", "cityscape", "night", "bridge", "map", "compass", "alarm", "hourglass", "calendar", "memo", "books", "bulb", "search", "magnet",
    "paw prints", "worm", "rainbow flag", "heart on fire", "keycap 1", "woman technologist"
];

/// One pickable emoji.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct EmojiEntry {
    /// What is inserted into a message: the Unicode sequence or a custom token.
    pub token: String,
    pub name: String,
    pub custom: Option<CustomEmoji>,
}

impl EmojiEntry {
    /// The name as typed between colons.
    pub fn shortcode(&self) -> String {
        self.name.replace(' ', "_")
    }

    /// Picker search: the token contains the query, or the name has every word.
    pub fn matches(&self, query: &str) -> bool {
        contains_ignore_case(&self.token, &query.to_lowercase())
            || query
                .split(' ')
                .filter(|term| !term.is_empty())
                .all(|term| contains_ignore_case(&self.name, &term.to_lowercase()))
    }
}

/// The catalog name of a Unicode emoji, or the token itself when unknown.
pub fn name_of(token: &str) -> &str {
    COMMON
        .iter()
        .position(|&candidate| candidate == token)
        .and_then(|index| NAMES.get(index).copied())
        .unwrap_or(token)
}

pub fn common_entries() -> Vec<EmojiEntry> {
    COMMON
        .iter()
        .zip(NAMES)
        .map(|(&token, &name)| EmojiEntry {
            token: token.into(),
            name: name.into(),
            custom: None,
        })
        .collect()
}

fn entry_of_custom(emoji: CustomEmoji) -> EmojiEntry {
    EmojiEntry {
        token: custom_token(&emoji),
        name: emoji.name.to_string(),
        custom: Some(emoji),
    }
}

/// The entry for a stored token, as used by favorites and frequently used.
pub fn entry_for(token: &str) -> EmojiEntry {
    match parse_custom(token) {
        Some(emoji) => entry_of_custom(emoji),
        None => EmojiEntry {
            token: token.into(),
            name: name_of(token).into(),
            custom: None,
        },
    }
}

/// A guild's emoji sorted by name.
pub fn custom_entries(emojis: &[CustomEmoji]) -> Vec<EmojiEntry> {
    let mut entries: Vec<_> = emojis.iter().cloned().map(entry_of_custom).collect();
    entries.sort_by_cached_key(|entry| entry.name.to_uppercase());
    entries
}

/// The 32 most used tokens, most used first.
pub fn frequent_entries(usage: &HashMap<String, u32>) -> Vec<EmojiEntry> {
    let mut used: Vec<_> = usage.iter().filter(|&(_, &count)| count > 0).collect();
    used.sort_by(|a, b| b.1.cmp(a.1).then_with(|| a.0.cmp(b.0)));
    used.into_iter()
        .take(32)
        .map(|(token, _)| entry_for(token))
        .collect()
}

/// Counts one use, keeping the 200 most used tokens.
pub fn record_usage(usage: &mut HashMap<String, u32>, token: &str) {
    let count = usage.entry(token.to_owned()).or_default();
    *count = count.saturating_add(1);
    if usage.len() <= 200 {
        return;
    }
    let mut stale: Vec<_> = usage.iter().map(|(t, &c)| (c, t.clone())).collect();
    stale.sort();
    for (_, token) in stale.into_iter().take(usage.len() - 200) {
        usage.remove(&token);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_entry_has_a_name() {
        assert_eq!(COMMON.len(), NAMES.len());
        assert!(COMMON.len() > 100);
        assert!(
            COMMON
                .iter()
                .all(|e| crate::emoji::read_emoji(e, 0) == Some(e.len()))
        );
    }
}
