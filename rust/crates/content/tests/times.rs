//! Timestamp formatting and grouping checks.

use aaacord_content::times::*;
use chrono::{DateTime, FixedOffset, TimeDelta, TimeZone, Utc};

fn now() -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 23, 12, 0, 0).unwrap()
}

#[test]
fn relative_boundaries() {
    let at = |seconds: i64| relative_time(now() + TimeDelta::seconds(seconds), now());
    let cases: &[(i64, &str)] = &[
        (0, "now"),
        (-4, "now"),
        (4, "now"),
        (-5, "5 seconds ago"),
        (5, "in 5 seconds"),
        (59, "in 59 seconds"),
        (-60, "1 minute ago"),
        (60, "in 1 minute"),
        (-120, "2 minutes ago"),
        (-59 * 60, "59 minutes ago"),
        (-3600, "1 hour ago"),
        (3 * 3600, "in 3 hours"),
        (-23 * 3600, "23 hours ago"),
        (-86_400, "1 day ago"),
        (2 * 86_400, "in 2 days"),
        (-6 * 86_400, "6 days ago"),
        (-7 * 86_400, "1 week ago"),
        (14 * 86_400, "in 2 weeks"),
        (-30 * 86_400, "4 weeks ago"),
        (-31 * 86_400, "1 month ago"),
        (61 * 86_400, "in 2 months"),
        (-2_629_800, "1 month ago"),
        (-2_629_799, "4 weeks ago"),
        (-365 * 86_400, "11 months ago"),
        (-366 * 86_400, "1 year ago"),
        (731 * 86_400, "in 2 years"),
        (-31_557_600, "1 year ago"),
        (-31_557_599, "11 months ago"),
        (-3650 * 86_400, "9 years ago"),
    ];
    for &(seconds, expected) in cases {
        assert_eq!(at(seconds), expected, "{seconds}");
    }
    assert_eq!(
        relative_time(DateTime::from_timestamp(-1, 0).unwrap(), now()),
        "56 years ago"
    );
    assert_eq!(
        relative_time(now() - TimeDelta::milliseconds(4999), now()),
        "now"
    );
    assert_eq!(
        relative_time(now() - TimeDelta::milliseconds(5000), now()),
        "5 seconds ago"
    );
    assert_eq!(
        relative_refresh(now() - TimeDelta::seconds(10), now()).as_secs(),
        1
    );
    assert_eq!(
        relative_refresh(now() - TimeDelta::seconds(120), now()).as_secs(),
        15
    );
}

#[test]
fn timestamp_styles() {
    let zone = FixedOffset::east_opt(2 * 3600).unwrap();
    let show = |letter, clock24| {
        let style = TimestampStyle::from_char(letter).unwrap();
        format_timestamp(1_700_000_000, style, now(), &zone, clock24).unwrap()
    };
    assert_eq!(show('t', false), "12:13 AM");
    assert_eq!(show('T', true), "00:13:20");
    assert_eq!(show('d', false), "11/15/2023");
    assert_eq!(show('D', false), "November 15, 2023");
    assert_eq!(show('f', false), "November 15, 2023 at 12:13 AM");
    assert_eq!(show('F', true), "Wednesday, November 15, 2023 at 00:13");
    assert_eq!(show('s', false), "11/15/2023, 12:13 AM");
    assert_eq!(show('S', true), "11/15/2023, 00:13:20");
    assert_eq!(show('R', false), "3 years ago");
    assert_eq!(TimestampStyle::from_char('r'), None);
    for unix in [*TimestampStyle::RANGE.start(), *TimestampStyle::RANGE.end()] {
        assert!(
            format_timestamp(unix, TimestampStyle::ShortDateTime, now(), &zone, false).is_some()
        );
    }
    assert!(
        format_timestamp(
            253_402_300_800,
            TimestampStyle::ShortTime,
            now(),
            &zone,
            false
        )
        .is_none()
    );
}

#[test]
fn row_labels() {
    let zone = FixedOffset::east_opt(13 * 3600).unwrap();
    let today = now() - TimeDelta::minutes(5);
    assert_eq!(day_label(today, now(), &Utc), None);
    assert_eq!(message_time(today, now(), &Utc, true, false), "11:55");
    assert_eq!(message_time(today, now(), &Utc, false, true), "11:55:00 AM");
    let earlier = now() - TimeDelta::days(20);
    assert_eq!(day_label(earlier, now(), &Utc).as_deref(), Some("Dec 3"));
    assert_eq!(
        message_time(earlier, now(), &Utc, false, false),
        "Dec 3   12:00 PM"
    );
    // The zone decides the calendar day.
    let two_hours_ago = now() - TimeDelta::hours(2);
    assert_eq!(day_label(two_hours_ago, now(), &Utc), None);
    assert_eq!(
        day_label(two_hours_ago, now(), &zone).as_deref(),
        Some("Dec 23")
    );
    assert_eq!(
        full_time(now(), &Utc),
        "Wednesday, December 23, 2026 12:00:00 PM"
    );
    assert_eq!(short_date_time(now(), &Utc), "12/23/2026 12:00 PM");
}
