//! The `LC_TIME` locale's month and day names and date and time patterns, turned into the
//! pictures [`DateLocale`] formats with. Whatever it cannot answer stays as in `en-US`.

use crate::messages::locale::DateLocale;
use libc::nl_item;
use std::ffi::{CStr, CString};

/// The user's locale. `C` and `POSIX` mean nobody chose one.
pub fn read() -> DateLocale {
    let name = ["LC_ALL", "LC_TIME", "LANG"]
        .iter()
        .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()));
    name.and_then(|name| named(&name))
        .unwrap_or_else(DateLocale::en_us)
}

fn named(name: &str) -> Option<DateLocale> {
    let base = name.split(['.', '@']).next().unwrap_or(name);
    if matches!(base, "C" | "POSIX") {
        return None;
    }
    let name = CString::new(name).ok()?;
    // LC_CTYPE decides the encoding the names come back in.
    let mask = libc::LC_TIME_MASK | libc::LC_CTYPE_MASK;
    // SAFETY: the name is NUL-terminated and there is no base locale to take over.
    let locale = unsafe { libc::newlocale(mask, name.as_ptr(), std::ptr::null_mut()) };
    if locale.is_null() {
        return None;
    }
    let read = from_items(|item| {
        // SAFETY: the locale is live, and the string is copied before it is freed.
        let text = unsafe { CStr::from_ptr(libc::nl_langinfo_l(item, locale)) };
        text.to_str().ok().map(str::to_owned)
    });
    // SAFETY: `locale` came from `newlocale` and nothing keeps it.
    unsafe { libc::freelocale(locale) };
    Some(read)
}

fn from_items(get: impl Fn(nl_item) -> Option<String>) -> DateLocale {
    let base = DateLocale::en_us();
    let text = |item: nl_item, fallback: &str| {
        get(item)
            .filter(|text| !text.is_empty())
            .unwrap_or_else(|| fallback.to_string())
    };
    // The month and day items are consecutive.
    let months = |first: nl_item, fallback: &[String; 12]| {
        std::array::from_fn(|at| text(first + at as nl_item, &fallback[at]))
    };
    // POSIX counts days from Sunday; these lists start on Monday.
    let days = |first: nl_item, fallback: &[String; 7]| {
        std::array::from_fn(|at| text(first + (at as nl_item + 1) % 7, &fallback[at]))
    };

    let twelve = get(libc::T_FMT_AMPM).filter(|format| !format.is_empty());
    let time = get(libc::T_FMT)
        .map(|format| match (&twelve, format.as_str()) {
            (Some(twelve), "%r") => twelve.clone(),
            _ => format,
        })
        .and_then(|format| picture(&format));
    let date = get(libc::D_FMT).and_then(|format| picture(&format));
    let (long_time, time_separator) = time.unwrap_or((base.long_time, base.time_separator));
    let (short_date, date_separator) = date.unwrap_or((base.short_date, base.date_separator));

    DateLocale {
        months: months(libc::MON_1, &base.months),
        months_short: months(libc::ABMON_1, &base.months_short),
        days: days(libc::DAY_1, &base.days),
        days_short: days(libc::ABDAY_1, &base.days_short),
        am: text(libc::AM_STR, &base.am),
        pm: text(libc::PM_STR, &base.pm),
        short_time: without_seconds(&long_time),
        long_date: long_date(&short_date),
        long_time,
        time_separator,
        short_date,
        date_separator,
    }
}

/// A time picture without its seconds, or the unit written after them as in `07秒`.
fn without_seconds(time: &str) -> String {
    let Some((before, after)) = time.split_once("ss") else {
        return time.to_string();
    };
    match before.strip_suffix(':') {
        Some(before) => format!("{before}{after}"),
        None => format!(
            "{before}{}",
            after.trim_start_matches(|c: char| !c.is_ascii())
        ),
    }
}

/// The C library has no long date of its own, so it takes the short date's order.
fn long_date(short: &str) -> String {
    match short.chars().find(|c| matches!(c, 'd' | 'M' | 'y')) {
        Some('d') => "dddd d MMMM yyyy",
        Some('y') if short.contains('年') => "yyyy年M月d日 dddd",
        Some('y') => "yyyy MMMM d, dddd",
        _ => "dddd, MMMM d, yyyy",
    }
    .to_string()
}

/// A `strftime` format as a Windows picture, plus the separator it puts between its first
/// two fields. That separator becomes `/` or `:` so the picture reads it from the locale.
/// `None` for a format this does not understand.
fn picture(format: &str) -> Option<(String, String)> {
    let mut parts = Vec::new();
    // Shorthands are spelled out first, so their separators are seen too.
    let format = format
        .replace("%T", "%H:%M:%S")
        .replace("%R", "%H:%M")
        .replace("%r", "%I:%M:%S %p")
        .replace("%D", "%m/%d/%y")
        .replace("%F", "%Y-%m-%d");
    let mut chars = format.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            parts.push(Err(c));
            continue;
        }
        let mut field = chars.next()?;
        // Padding flags and the `E` and `O` alternatives do not change the field.
        while matches!(field, '-' | '_' | '0' | 'E' | 'O') {
            field = chars.next()?;
        }
        let pictured = match field {
            'd' => "dd",
            'e' => "d",
            'm' => "MM",
            'b' | 'h' => "MMM",
            'B' => "MMMM",
            'y' => "yy",
            'Y' => "yyyy",
            'a' => "ddd",
            'A' => "dddd",
            'H' => "HH",
            'k' => "H",
            'I' | 'l' => "h",
            'M' => "mm",
            'S' => "ss",
            'p' | 'P' => "tt",
            _ => return None,
        };
        parts.push(Ok(pictured));
    }
    let first = parts.iter().position(Result::is_ok)?;
    let separator: String = parts[first + 1..]
        .iter()
        .map_while(|part| part.err())
        .collect();
    let clock = matches!(parts[first], Ok("h" | "H" | "HH" | "tt"));
    let standard = if clock { ':' } else { '/' };
    // Only a plain mark is a separator; words and ideographs stay as written.
    let plain = separator.chars().count() == 1
        && separator
            .chars()
            .all(|c| c.is_ascii_punctuation() && c != '\'');
    let mut out = String::new();
    for part in parts {
        match part {
            Ok(field) => out.push_str(field),
            Err(c) if plain && separator.starts_with(c) => out.push(standard),
            // Letters would be read as fields.
            Err(c) if c.is_ascii_alphabetic() => out.extend(['\'', c, '\'']),
            Err('\'') => {}
            Err(c) => out.push(c),
        }
    }
    let separator = if plain {
        separator
    } else {
        standard.to_string()
    };
    Some((out, separator))
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    /// A German locale, spelled out so the test does not depend on the host's.
    fn german(item: nl_item) -> Option<String> {
        let text = match item {
            libc::D_FMT => "%d.%m.%Y",
            libc::T_FMT => "%T",
            libc::T_FMT_AMPM | libc::AM_STR | libc::PM_STR => "",
            item if item == libc::MON_1 + 11 => "Dezember",
            // Sunday is the first day here.
            libc::DAY_1 => "Sonntag",
            item if item == libc::DAY_1 + 3 => "Mittwoch",
            _ => return None,
        };
        Some(text.to_string())
    }

    #[test]
    fn a_locale_gives_names_order_and_separators() {
        let locale = from_items(german);
        let when = NaiveDate::from_ymd_opt(2026, 12, 23)
            .and_then(|date| date.and_hms_opt(14, 5, 7))
            .expect("a real time");
        assert_eq!(locale.picture(when, &locale.short_date), "23.12.2026");
        assert_eq!(
            locale.picture(when, &locale.long_date),
            "Mittwoch 23 Dezember 2026"
        );
        assert_eq!(locale.picture(when, &locale.long_time), "14:05:07");
        assert_eq!(locale.picture(when, &locale.short_time), "14:05");
        assert_eq!(locale.days[6], "Sonntag");
        // What it does not say stays American.
        assert_eq!(locale.months[0], "January");
        assert_eq!(locale.am, "AM");
    }

    #[test]
    fn formats_become_pictures() {
        let shown = |format| picture(format).expect("understood");
        assert_eq!(shown("%m/%d/%y"), ("MM/dd/yy".into(), "/".into()));
        assert_eq!(shown("%Y-%m-%d"), ("yyyy/MM/dd".into(), "-".into()));
        assert_eq!(shown("%I:%M:%S %p"), ("h:mm:ss tt".into(), ":".into()));
        assert_eq!(shown("%H.%M.%S"), ("HH:mm:ss".into(), ".".into()));
        assert_eq!(shown("%Y年%m月%d日"), ("yyyy年MM月dd日".into(), "/".into()));
        assert_eq!(shown("%Hh%M"), ("HH'h'mm".into(), ":".into()));
        assert_eq!(shown("%T"), ("HH:mm:ss".into(), ":".into()));
        assert_eq!(shown("%F"), ("yyyy/MM/dd".into(), "-".into()));
        assert_eq!(picture("%q"), None);
        assert_eq!(without_seconds("h:mm:ss tt"), "h:mm tt");
        assert_eq!(without_seconds("HH時mm分ss秒"), "HH時mm分");
        assert_eq!(long_date("yyyy年MM月dd日"), "yyyy年M月d日 dddd");
    }

    #[test]
    fn nobody_choosing_a_locale_means_american() {
        for name in ["C", "POSIX", "C.UTF-8"] {
            assert_eq!(named(name), None, "{name}");
        }
        assert_eq!(named("no_SUCH.UTF-8"), None);
    }
}
