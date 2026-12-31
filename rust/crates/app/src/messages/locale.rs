//! Dates and times formatted according to the user's locale: month and day
//! names, date patterns and the AM/PM designators come from `GetLocaleInfoEx` on Windows
//! and from `LC_TIME` on Linux.

use aaacord_content::times::{TimestampStyle, relative_time};
use chrono::{DateTime, Datelike as _, NaiveDateTime, Timelike as _, Utc};
use std::sync::OnceLock;

#[derive(Clone, Debug, PartialEq)]
pub struct DateLocale {
    pub months: [String; 12],
    pub months_short: [String; 12],
    /// Monday first.
    pub days: [String; 7],
    pub days_short: [String; 7],
    pub am: String,
    pub pm: String,
    pub time_separator: String,
    pub date_separator: String,
    /// Windows date pictures such as `M/d/yyyy`.
    pub short_date: String,
    pub long_date: String,
    /// Windows time pictures such as `h:mm:ss tt`.
    pub long_time: String,
    pub short_time: String,
}

impl DateLocale {
    pub fn en_us() -> Self {
        let list =
            |names: &[&str]| -> Vec<String> { names.iter().map(|n| n.to_string()).collect() };
        let months = [
            "January",
            "February",
            "March",
            "April",
            "May",
            "June",
            "July",
            "August",
            "September",
            "October",
            "November",
            "December",
        ];
        let days = [
            "Monday",
            "Tuesday",
            "Wednesday",
            "Thursday",
            "Friday",
            "Saturday",
            "Sunday",
        ];
        let short: Vec<&str> = months.iter().map(|m| &m[..3]).collect();
        let short_days: Vec<&str> = days.iter().map(|d| &d[..3]).collect();
        Self {
            months: list(&months).try_into().unwrap_or_default(),
            months_short: list(&short).try_into().unwrap_or_default(),
            days: list(&days).try_into().unwrap_or_default(),
            days_short: list(&short_days).try_into().unwrap_or_default(),
            am: "AM".into(),
            pm: "PM".into(),
            time_separator: ":".into(),
            date_separator: "/".into(),
            short_date: "M/d/yyyy".into(),
            long_date: "dddd, MMMM d, yyyy".into(),
            long_time: "h:mm:ss tt".into(),
            short_time: "h:mm tt".into(),
        }
    }

    /// The user's locale, read once per process. Anything the system cannot answer stays
    /// as in `en-US`.
    pub fn system() -> &'static DateLocale {
        static SYSTEM: OnceLock<DateLocale> = OnceLock::new();
        SYSTEM.get_or_init(read_system)
    }

    /// Formats a Windows date or time picture: `d`, `M`, `y`, `h`, `H`, `m`, `s`, `t`
    /// runs, `'quoted'` text, and `/` and `:` as the locale's separators.
    pub fn picture(&self, at: NaiveDateTime, picture: &str) -> String {
        let mut out = String::new();
        let chars: Vec<char> = picture.chars().collect();
        let mut at_index = 0;
        let month = at.month0() as usize;
        let weekday = at.weekday().num_days_from_monday() as usize;
        let hour12 = match at.hour() % 12 {
            0 => 12,
            hour => hour,
        };
        while at_index < chars.len() {
            let letter = chars[at_index];
            let count = chars[at_index..]
                .iter()
                .take_while(|&&c| c == letter)
                .count();
            let number = |out: &mut String, value: u32| {
                if count >= 2 {
                    out.push_str(&format!("{value:02}"));
                } else {
                    out.push_str(&value.to_string());
                }
            };
            match letter {
                'd' if count >= 4 => out.push_str(&self.days[weekday]),
                'd' if count == 3 => out.push_str(&self.days_short[weekday]),
                'd' => number(&mut out, at.day()),
                'M' if count >= 4 => out.push_str(&self.months[month]),
                'M' if count == 3 => out.push_str(&self.months_short[month]),
                'M' => number(&mut out, at.month()),
                'y' if count >= 3 => out.push_str(&at.year().to_string()),
                'y' => number(&mut out, at.year().rem_euclid(100) as u32),
                'h' => number(&mut out, hour12),
                'H' => number(&mut out, at.hour()),
                'm' => number(&mut out, at.minute()),
                's' => number(&mut out, at.second()),
                't' => {
                    let mark = if at.hour() < 12 { &self.am } else { &self.pm };
                    if count >= 2 {
                        out.push_str(mark);
                    } else {
                        out.extend(mark.chars().take(1));
                    }
                }
                // The era, which only matters for calendars this client does not draw.
                'g' => {}
                '\'' => {
                    let end = chars[at_index + 1..]
                        .iter()
                        .position(|&c| c == '\'')
                        .map_or(chars.len(), |found| at_index + 1 + found);
                    out.extend(&chars[at_index + 1..end]);
                    at_index = end + 1;
                    continue;
                }
                '/' => {
                    out.push_str(&self.date_separator);
                    at_index += 1;
                    continue;
                }
                ':' => {
                    out.push_str(&self.time_separator);
                    at_index += 1;
                    continue;
                }
                other => {
                    out.push(other);
                    at_index += 1;
                    continue;
                }
            }
            at_index += count;
        }
        out.trim().to_string()
    }

    /// The clock the settings ask for: `HH:mm[:ss]` or `h:mm[:ss] tt`.
    pub fn clock(&self, at: NaiveDateTime, clock24: bool, seconds: bool) -> String {
        let picture = match (clock24, seconds) {
            (true, false) => "HH:mm",
            (true, true) => "HH:mm:ss",
            (false, false) => "h:mm tt",
            (false, true) => "h:mm:ss tt",
        };
        self.picture(at, picture)
    }

    /// The time beside a message: the clock, preceded by `Dec 23` on another day.
    pub fn message_time(
        &self,
        at: NaiveDateTime,
        now: NaiveDateTime,
        clock24: bool,
        seconds: bool,
    ) -> String {
        let clock = self.clock(at, clock24, seconds);
        if at.date() == now.date() {
            clock
        } else {
            format!("{}   {clock}", self.picture(at, "MMM d"))
        }
    }

    /// The hover text, .NET's `F`: long date and long time.
    pub fn full(&self, at: NaiveDateTime) -> String {
        format!(
            "{} {}",
            self.picture(at, &self.long_date),
            self.picture(at, &self.long_time)
        )
    }

    /// Embed footers, .NET's `g`: short date and short time.
    pub fn short_date_time(&self, at: NaiveDateTime) -> String {
        format!(
            "{} {}",
            self.picture(at, &self.short_date),
            self.picture(at, &self.short_time)
        )
    }

    /// Formats a `<t:…>` timestamp token. `utc` and `now`
    /// only matter for the relative style.
    pub fn timestamp(
        &self,
        at: NaiveDateTime,
        style: TimestampStyle,
        clock24: bool,
        utc: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> String {
        use TimestampStyle as S;
        let time = || self.clock(at, clock24, false);
        let seconds = || self.clock(at, clock24, true);
        let short = || self.picture(at, &self.short_date);
        let long = || self.picture(at, "MMMM d, yyyy");
        match style {
            S::ShortTime => time(),
            S::LongTime => seconds(),
            S::ShortDate => short(),
            S::LongDate => long(),
            S::ShortDateTime => format!("{} at {}", long(), time()),
            S::LongDateTime => format!("{} at {}", self.picture(at, &self.long_date), time()),
            S::CompactDateTime => format!("{}, {}", short(), time()),
            S::CompactDateTimeSeconds => format!("{}, {}", short(), seconds()),
            S::Relative => relative_time(utc, now),
        }
    }
}

#[cfg(windows)]
fn read_system() -> DateLocale {
    use windows::Win32::Globalization as g;

    fn read(kind: u32, fallback: &str) -> String {
        let mut buffer = [0u16; 96];
        // SAFETY: a null name means the user's default locale, and the buffer length is
        // passed with the buffer.
        let length =
            unsafe { g::GetLocaleInfoEx(windows::core::PCWSTR::null(), kind, Some(&mut buffer)) };
        match usize::try_from(length) {
            Ok(length) if length > 1 => String::from_utf16_lossy(&buffer[..length - 1]),
            _ => fallback.to_string(),
        }
    }
    // The month and day constants are consecutive.
    fn names<const N: usize>(first: u32, fallback: &[String; N]) -> [String; N] {
        std::array::from_fn(|at| read(first + at as u32, &fallback[at]))
    }

    let base = DateLocale::en_us();
    DateLocale {
        months: names(g::LOCALE_SMONTHNAME1, &base.months),
        months_short: names(g::LOCALE_SABBREVMONTHNAME1, &base.months_short),
        days: names(g::LOCALE_SDAYNAME1, &base.days),
        days_short: names(g::LOCALE_SABBREVDAYNAME1, &base.days_short),
        am: read(g::LOCALE_S1159, &base.am),
        pm: read(g::LOCALE_S2359, &base.pm),
        time_separator: read(g::LOCALE_STIME, &base.time_separator),
        date_separator: read(g::LOCALE_SDATE, &base.date_separator),
        short_date: read(g::LOCALE_SSHORTDATE, &base.short_date),
        long_date: read(g::LOCALE_SLONGDATE, &base.long_date),
        long_time: read(g::LOCALE_STIMEFORMAT, &base.long_time),
        short_time: read(g::LOCALE_SSHORTTIME, &base.short_time),
    }
}

#[cfg(target_os = "linux")]
fn read_system() -> DateLocale {
    // Tests read American dates whatever the machine running them is set to.
    if cfg!(test) {
        return DateLocale::en_us();
    }
    crate::platform::linux::locale::read()
}

#[cfg(not(any(windows, target_os = "linux")))]
fn read_system() -> DateLocale {
    DateLocale::en_us()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::NaiveDate;

    fn at(month: u32, day: u32, hour: u32, minute: u32) -> NaiveDateTime {
        NaiveDate::from_ymd_opt(2026, month, day)
            .and_then(|date| date.and_hms_opt(hour, minute, 7))
            .expect("a real time")
    }

    #[test]
    fn clocks_follow_the_two_settings() {
        let locale = DateLocale::en_us();
        assert_eq!(locale.clock(at(12, 23, 14, 5), false, false), "2:05 PM");
        assert_eq!(locale.clock(at(12, 23, 0, 5), false, true), "12:05:07 AM");
        assert_eq!(locale.clock(at(12, 23, 9, 5), true, false), "09:05");
        assert_eq!(
            locale.message_time(at(12, 23, 14, 5), at(12, 24, 1, 0), false, false),
            "Dec 23   2:05 PM"
        );
        assert_eq!(
            locale.message_time(at(12, 23, 14, 5), at(12, 23, 23, 0), true, false),
            "14:05"
        );
    }

    #[test]
    fn another_locale_changes_names_order_and_separators() {
        let mut locale = DateLocale::en_us();
        locale.months[11] = "Dezember".into();
        locale.days[2] = "Mittwoch".into();
        locale.time_separator = ".".into();
        locale.date_separator = ".".into();
        locale.short_date = "dd.MM.yyyy".into();
        locale.long_date = "dddd, d. MMMM yyyy".into();
        let when = at(12, 23, 14, 5);
        assert_eq!(locale.clock(when, true, false), "14.05");
        assert_eq!(locale.picture(when, &locale.short_date), "23.12.2026");
        assert_eq!(
            locale.picture(when, &locale.long_date),
            "Mittwoch, 23. Dezember 2026"
        );
        assert_eq!(locale.picture(when, "d' de 'MMMM"), "23 de Dezember");
    }

    #[test]
    fn timestamp_styles_match_the_csharp_client() {
        let locale = DateLocale::en_us();
        let when = at(12, 23, 14, 5);
        let utc = when.and_utc();
        let show = |style| locale.timestamp(when, style, false, utc, utc);
        use TimestampStyle as S;
        assert_eq!(show(S::ShortTime), "2:05 PM");
        assert_eq!(show(S::ShortDate), "12/23/2026");
        assert_eq!(show(S::LongDate), "December 23, 2026");
        assert_eq!(show(S::ShortDateTime), "December 23, 2026 at 2:05 PM");
        assert_eq!(
            show(S::LongDateTime),
            "Wednesday, December 23, 2026 at 2:05 PM"
        );
        assert_eq!(show(S::CompactDateTimeSeconds), "12/23/2026, 2:05:07 PM");
        assert_eq!(show(S::Relative), "now");
        assert_eq!(locale.full(when), "Wednesday, December 23, 2026 2:05:07 PM");
        assert_eq!(locale.short_date_time(when), "12/23/2026 2:05 PM");
    }

    #[test]
    fn the_system_locale_answers_every_field() {
        let locale = DateLocale::system();
        assert!(
            locale
                .months
                .iter()
                .chain(&locale.days)
                .all(|n| !n.is_empty())
        );
        assert!(!locale.short_date.is_empty() && !locale.long_time.is_empty());
    }
}
