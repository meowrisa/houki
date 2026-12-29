//! Small string rules shared by the modules.

/// Length as Discord and .NET count it.
pub(crate) fn utf16_len(text: &str) -> usize {
    text.chars().map(char::len_utf16).sum()
}

/// The longest prefix of at most `max` UTF-16 units that ends on a `char` boundary.
pub(crate) fn take_utf16(text: &str, max: usize) -> &str {
    let mut units = 0;
    for (at, c) in text.char_indices() {
        units += c.len_utf16();
        if units > max {
            return &text[..at];
        }
    }
    text
}

/// Drops control characters, collapses whitespace runs and bounds the length.
pub(crate) fn clean_text(value: &str, max: usize) -> String {
    let mut out = String::new();
    let (mut units, mut space) = (0, false);
    for c in value.chars().filter(|c| !c.is_control()) {
        if c.is_whitespace() {
            space = units > 0;
            continue;
        }
        if space {
            if units + 1 >= max {
                break;
            }
            out.push(' ');
            units += 1;
            space = false;
        }
        if units + c.len_utf16() > max {
            break;
        }
        out.push(c);
        units += c.len_utf16();
    }
    out.truncate(out.trim_end().len());
    out
}

pub(crate) fn contains_ignore_case(haystack: &str, lowercase_needle: &str) -> bool {
    haystack.to_lowercase().contains(lowercase_needle)
}

pub(crate) fn starts_with_ignore_ascii_case(text: &str, prefix: &str) -> bool {
    text.as_bytes()
        .get(..prefix.len())
        .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
}
