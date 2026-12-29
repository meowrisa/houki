//! Cases from `SafetyPacingChecks` and `HistoryQueueChecks`.

mod common;

use aaacord_state::pacing::{
    Retry, SendPacer, first_send_prompt, retry_pause, send_delay, send_pause, send_signature,
};
use aaacord_types::Id;
use chrono::{DateTime, TimeDelta, Utc};
use common::now;
use std::time::Duration;

fn secs(n: i64) -> TimeDelta {
    TimeDelta::seconds(n)
}

fn burst(now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    [8, 6, 4, 2].map(|s| now - secs(s)).to_vec()
}

fn minute(now: DateTime<Utc>) -> Vec<DateTime<Utc>> {
    (0..15).map(|i| now - secs(i * 3 + 1)).collect()
}

#[test]
fn delays() {
    let now = now();
    let after = |ms| now + TimeDelta::milliseconds(ms);
    assert_eq!(send_delay(None, now, "a", &[]), Duration::ZERO);
    assert_eq!(
        send_delay(Some((now, "a")), after(400), "b", &[]),
        Duration::from_millis(600)
    );
    assert_eq!(
        send_delay(Some((now, "a")), after(400), "a", &[]),
        Duration::from_millis(4600)
    );
    assert_eq!(
        send_delay(Some((now, "a")), now + secs(6), "a", &[]),
        Duration::ZERO
    );
    assert_eq!(
        send_delay(None, now, "fresh", &burst(now)),
        Duration::from_secs(2)
    );
    assert_eq!(
        send_delay(None, now, "fresh", &burst(now)[..3]),
        Duration::ZERO
    );
    assert_eq!(
        send_delay(None, now, "fresh", &minute(now)),
        Duration::from_secs(17)
    );
    assert_eq!(
        send_delay(None, now, "fresh", &minute(now)[..14]),
        Duration::ZERO
    );
}

#[test]
fn pauses() {
    let now = now();
    let half = now + TimeDelta::milliseconds(500);
    assert_eq!(send_pause(None, now, "a", &[]), None);
    assert!(
        send_pause(Some((now, "a")), half, "a", &[])
            .unwrap()
            .contains("Repeated")
    );
    assert!(
        send_pause(Some((now, "a")), half, "b", &[])
            .unwrap()
            .contains("Slow")
    );
    assert_eq!(send_pause(Some((now, "a")), now + secs(6), "a", &[]), None);
    assert!(
        send_pause(None, now, "fresh", &burst(now))
            .unwrap()
            .contains("Too many")
    );
    let shifted: Vec<_> = burst(now).iter().map(|&at| at + secs(6)).collect();
    assert!(
        send_pause(Some((now, "a")), now + secs(6), "a", &shifted)
            .unwrap()
            .contains("Too many")
    );
    assert_eq!(send_pause(None, now, "fresh", &burst(now)[..3]), None);
    assert!(
        send_pause(None, now, "fresh", &minute(now))
            .unwrap()
            .contains("Wait a minute")
    );
    assert_eq!(send_pause(None, now, "fresh", &minute(now)[..14]), None);
    assert!(retry_pause(now, half).unwrap().contains("unconfirmed"));
    assert_eq!(retry_pause(now, now + secs(2)), None);
}

#[test]
fn signatures_identify_the_same_message() {
    let upload = || [("a.png", 3, "", false, None)];
    let signature = send_signature("hello", Some("42"), None, upload());
    assert_eq!(
        signature,
        send_signature("hello", Some("42"), None, upload())
    );
    assert_ne!(
        signature,
        send_signature("hello!", Some("42"), None, upload())
    );
    assert_ne!(
        signature,
        send_signature("hello", Some("43"), None, upload())
    );
    assert_ne!(signature, send_signature("hello", Some("42"), None, []));
    assert_ne!(
        signature,
        send_signature("hello", Some("42"), Some("s"), upload())
    );
}

#[test]
fn a_session_pacer_paces_and_reuses_nonces() {
    let mut pacer = SendPacer::default();
    let start = now();
    let (lobby, other): (Id, Id) = ("1".into(), "2".into());
    assert!(pacer.needs_first_confirmation());
    pacer.confirm_first_send();
    pacer.record(&lobby, start, "hi");
    assert_eq!(pacer.delay(&lobby, start, "hi"), Duration::from_secs(5));
    assert_eq!(
        pacer.delay(&other, start, "hi"),
        Duration::ZERO,
        "the repeat rule is per room"
    );
    for i in 1..4 {
        pacer.record(&other, start + secs(i), "x");
    }
    assert_eq!(
        pacer.delay(&lobby, start + secs(4), "new"),
        Duration::from_secs(6),
        "the burst rule is global"
    );
    assert!(pacer.pause(&lobby, start + secs(4), "new").is_some());

    pacer.record_unconfirmed(&lobby, start, "sig".into(), "nonce".into());
    assert!(matches!(
        pacer.retry(&lobby, start + secs(1), "sig"),
        Retry::Wait(_)
    ));
    assert_eq!(
        pacer.retry(&lobby, start + secs(3), "sig"),
        Retry::Reuse("nonce".into())
    );
    assert_eq!(pacer.retry(&lobby, start + secs(3), "other"), Retry::Fresh);
    assert_eq!(
        pacer.retry(&lobby, start + secs(3), "sig"),
        Retry::Fresh,
        "a different message forgets it"
    );
    pacer.record_unconfirmed(&lobby, start, "sig".into(), "nonce".into());
    assert_eq!(pacer.retry(&lobby, start + secs(60), "sig"), Retry::Fresh);

    pacer.reset();
    assert!(pacer.needs_first_confirmation());
    assert_eq!(pacer.delay(&lobby, start + secs(4), "hi"), Duration::ZERO);
    let prompt = first_send_prompt("Mika", "#lounge");
    assert!(prompt.contains("Mika") && prompt.contains("#lounge"));
}
