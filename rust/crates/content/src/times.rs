//! Discord timestamps, relative text and row time labels.
//!
//! The current time and the zone are always arguments. Month and day names are
//! English (`en-US` layout), whatever the system locale.

use chrono::{DateTime, TimeZone, Utc};
use std::fmt::Display;
use std::ops::RangeInclusive;
use std::time::Duration;

/// The letter of a `<t:seconds:style>` token.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TimestampStyle {
    /// `t`
    ShortTime,
    /// `T`
    LongTime,
    /// `d`
    ShortDate,
    /// `D`
    LongDate,
    /// `f`, and the default.
    #[default]
    ShortDateTime,
    /// `F`
    LongDateTime,
    /// `s`
    CompactDateTime,
    /// `S`
    CompactDateTimeSeconds,
    /// `R`
    Relative,
}

impl TimestampStyle {
    /// Unix seconds of years 1 to 9999; anything outside stays literal text.
    pub const RANGE: RangeInclusive<i64> = -62_135_596_800..=253_402_300_799;

    pub fn from_char(letter: char) -> Option<Self> {
        Some(match letter {
            't' => Self::ShortTime,
            'T' => Self::LongTime,
            'd' => Self::ShortDate,
            'D' => Self::LongDate,
            'f' => Self::ShortDateTime,
            'F' => Self::LongDateTime,
            's' => Self::CompactDateTime,
            'S' => Self::CompactDateTimeSeconds,
            'R' => Self::Relative,
            _ => return None,
        })
    }
}

fn format<Tz: TimeZone>(at: DateTime<Utc>, zone: &Tz, pattern: &str) -> String
where
    Tz::Offset: Display,
{
    at.with_timezone(zone).format(pattern).to_string()
}

fn clock_pattern(clock24: bool, seconds: bool) -> &'static str {
    match (clock24, seconds) {
        (true, false) => "%H:%M",
        (true, true) => "%H:%M:%S",
        (false, false) => "%-I:%M %p",
        (false, true) => "%-I:%M:%S %p",
    }
}

/// The text of a timestamp token. `None` outside [`TimestampStyle::RANGE`].
pub fn format_timestamp<Tz: TimeZone>(
    unix: i64,
    style: TimestampStyle,
    now: DateTime<Utc>,
    zone: &Tz,
    clock24: bool,
) -> Option<String>
where
    Tz::Offset: Display,
{
    if !TimestampStyle::RANGE.contains(&unix) {
        return None;
    }
    let at = DateTime::from_timestamp(unix, 0)?;
    let date = |pattern| format(at, zone, pattern);
    let time = |seconds| date(clock_pattern(clock24, seconds));
    use TimestampStyle as S;
    Some(match style {
        S::ShortTime => time(false),
        S::LongTime => time(true),
        S::ShortDate => date("%-m/%-d/%Y"),
        S::LongDate => date("%B %-d, %Y"),
        S::ShortDateTime => format!("{} at {}", date("%B %-d, %Y"), time(false)),
        S::LongDateTime => format!("{} at {}", date("%A, %B %-d, %Y"), time(false)),
        S::CompactDateTime => format!("{}, {}", date("%-m/%-d/%Y"), time(false)),
        S::CompactDateTimeSeconds => format!("{}, {}", date("%-m/%-d/%Y"), time(true)),
        S::Relative => relative_time(at, now),
    })
}

/// Seconds from `now` to `target`, with sub-second precision.
fn distance(target: DateTime<Utc>, now: DateTime<Utc>) -> f64 {
    let delta = target - now;
    delta
        .num_microseconds()
        .map_or(delta.num_seconds() as f64, |us| us as f64 / 1e6)
}

/// Unit name and length in seconds for a distance of at least five seconds.
fn unit(absolute: f64) -> (&'static str, f64) {
    const UNITS: [(f64, &str, f64); 6] = [
        (60.0, "second", 1.0),
        (3600.0, "minute", 60.0),
        (86_400.0, "hour", 3600.0),
        (604_800.0, "day", 86_400.0),
        (2_629_800.0, "week", 604_800.0),
        (31_557_600.0, "month", 2_629_800.0),
    ];
    UNITS
        .iter()
        .find(|(limit, ..)| absolute < *limit)
        .map_or(("year", 31_557_600.0), |&(_, name, scale)| (name, scale))
}

/// `now`, `5 seconds ago`, `in 2 days`.
pub fn relative_time(target: DateTime<Utc>, now: DateTime<Utc>) -> String {
    let seconds = distance(target, now);
    if seconds.abs() < 5.0 {
        return "now".to_owned();
    }
    let (name, scale) = unit(seconds.abs());
    let count = (seconds.abs() / scale) as i64;
    let plural = if count == 1 { "" } else { "s" };
    if seconds < 0.0 {
        format!("{count} {name}{plural} ago")
    } else {
        format!("in {count} {name}{plural}")
    }
}

/// How long until relative text could change enough to redraw: a second while
/// the instant is within 75 seconds, otherwise 15.
pub fn relative_refresh(target: DateTime<Utc>, now: DateTime<Utc>) -> Duration {
    Duration::from_secs(if distance(target, now).abs() < 75.0 {
        1
    } else {
        15
    })
}

/// `Dec 23` for a message from another day, `None` for today.
pub fn day_label<Tz: TimeZone>(at: DateTime<Utc>, now: DateTime<Utc>, zone: &Tz) -> Option<String>
where
    Tz::Offset: Display,
{
    (at.with_timezone(zone).date_naive() != now.with_timezone(zone).date_naive())
        .then(|| format(at, zone, "%b %-d"))
}

/// The time beside a message: `14:05`, or `Dec 23   2:05 PM` for another day.
pub fn message_time<Tz: TimeZone>(
    at: DateTime<Utc>,
    now: DateTime<Utc>,
    zone: &Tz,
    clock24: bool,
    seconds: bool,
) -> String
where
    Tz::Offset: Display,
{
    let clock = format(at, zone, clock_pattern(clock24, seconds));
    match day_label(at, now, zone) {
        Some(day) => format!("{day}   {clock}"),
        None => clock,
    }
}

/// The hover text: `Wednesday, December 23, 2026 2:05:00 PM`.
pub fn full_time<Tz: TimeZone>(at: DateTime<Utc>, zone: &Tz) -> String
where
    Tz::Offset: Display,
{
    format(at, zone, "%A, %B %-d, %Y %-I:%M:%S %p")
}

/// `12/23/2026 2:05 PM`, for result lists and embed footers.
pub fn short_date_time<Tz: TimeZone>(at: DateTime<Utc>, zone: &Tz) -> String
where
    Tz::Offset: Display,
{
    format(at, zone, "%-m/%-d/%Y %-I:%M %p")
}
