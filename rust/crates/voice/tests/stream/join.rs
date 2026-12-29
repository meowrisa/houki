//! The main-gateway half, after `StreamGatewayChecks` and the delete checks.

use crate::harness::{parent, stream_credentials};
use aaacord_voice::gateway::{Credentials, VoiceJoin};
use aaacord_voice::stream::{MAX_VIEWERS, StreamJoin, StreamProgress};
use serde_json::{Value, json};

const MINE: &str = "guild:100:555:101";

fn join(owner: &str) -> StreamJoin {
    StreamJoin::new(&parent("101"), owner.into()).unwrap()
}

fn server(key: &str, token: &str, endpoint: &str) -> Value {
    json!({ "stream_key": key, "token": token, "endpoint": endpoint })
}

fn create(key: &str) -> Value {
    json!({ "stream_key": key, "rtc_server_id": "301", "rtc_channel_id": "302" })
}

fn connect(progress: StreamProgress) -> Credentials {
    match progress {
        StreamProgress::Connect(c) => *c,
        other => panic!("expected credentials, got {other:?}"),
    }
}

fn ended(progress: StreamProgress) -> &'static str {
    match progress {
        StreamProgress::Ended(reason) => reason,
        other => panic!("expected the end, got {other:?}"),
    }
}

/// A watch that already connected.
fn open(owner: &str) -> (StreamJoin, String) {
    let mut stream = join(owner);
    let key = stream.key().to_owned();
    stream.receive("STREAM_CREATE", &create(&key));
    connect(stream.receive(
        "STREAM_SERVER_UPDATE",
        &server(&key, "t", "s.discord.media"),
    ));
    (stream, key)
}

#[test]
fn either_order_gives_the_stream_its_own_identity_once() {
    for flip in [false, true] {
        let mut stream = join("101");
        assert_eq!(stream.key(), MINE);
        assert!(stream.publishing());
        let mut events = [
            ("STREAM_CREATE", create(MINE)),
            (
                "STREAM_SERVER_UPDATE",
                server(MINE, "host", "publish.discord.media"),
            ),
        ];
        if flip {
            events.reverse();
        }
        assert!(matches!(
            stream.receive(events[0].0, &events[0].1),
            StreamProgress::Updated
        ));
        let c = connect(stream.receive(events[1].0, &events[1].1));
        assert_eq!(
            (&*c.server_id, &*c.channel_id, &*c.user_id, c.media_group),
            ("301", "302", "101", 300)
        );
        assert_eq!((&*c.session_id, &*c.token), ("voice-101", "host"));
        assert_eq!(c.endpoint.as_str(), "wss://publish.discord.media/?v=8");
        assert!(!format!("{c:?} {stream:?}").contains("host"));
        // Duplicates are harmless and never connect twice.
        for (kind, data) in &events {
            assert!(matches!(
                stream.receive(kind, data),
                StreamProgress::Updated
            ));
        }
        assert_eq!(stream.ended(), None);
    }
}

#[test]
fn a_missing_rtc_channel_is_the_server_minus_one() {
    let mut stream = join("101");
    stream.receive(
        "STREAM_CREATE",
        &json!({ "stream_key": MINE, "rtc_server_id": "301" }),
    );
    let c = connect(stream.receive(
        "STREAM_SERVER_UPDATE",
        &server(MINE, "t", "s.discord.media"),
    ));
    assert_eq!((&*c.channel_id, c.media_group), ("300", 300));
}

#[test]
fn requests_match_the_client() {
    let mut mine = join("101");
    assert_eq!(
        mine.create_request(),
        json!({ "op": 18, "d": { "type": "guild", "guild_id": "100", "channel_id": "555",
            "preferred_region": null } })
    );
    assert_eq!(
        mine.pause_request(true),
        Some(json!({ "op": 22, "d": { "stream_key": MINE, "paused": true } }))
    );
    let mut theirs = join("108");
    assert!(!theirs.publishing());
    assert_eq!(
        theirs.create_request(),
        json!({ "op": 20, "d": { "stream_key": "guild:100:555:108" } })
    );
    assert_eq!(theirs.pause_request(true), None, "pause only our own");
    assert_eq!(
        theirs.close(),
        Some(json!({ "op": 19, "d": { "stream_key": "guild:100:555:108" } }))
    );
    assert_eq!(theirs.close(), None, "once");
    mine.parent_left();
    assert_eq!(mine.ended(), Some("Left voice."));
    assert_eq!(mine.close(), None, "nothing after leaving voice");
    assert_eq!(mine.pause_request(false), None);
}

#[test]
fn a_private_call_has_its_own_key() {
    let mut voice = VoiceJoin::new(None, "710".into(), "107".into());
    voice.receive(
        "VOICE_STATE_UPDATE",
        &json!({ "channel_id": "710", "user_id": "107", "session_id": "dm" }),
    );
    voice.receive(
        "VOICE_SERVER_UPDATE",
        &json!({ "channel_id": "710", "endpoint": "voice.discord.media", "token": "private" }),
    );
    let stream = StreamJoin::new(&voice.credentials().unwrap(), "107".into()).unwrap();
    assert_eq!(stream.key(), "call:710:107");
    let request = stream.create_request();
    assert_eq!(request["d"]["type"], "call");
    assert!(request["d"]["guild_id"].is_null());
    assert!(StreamJoin::new(&parent("101"), "someone".into()).is_none());
    assert!(StreamJoin::new(&parent("101"), "0".into()).is_none());
}

#[test]
fn server_changes_end_the_stream() {
    for (next_server, next_channel) in [("303", "302"), ("301", "304")] {
        let (mut stream, key) = open("108");
        let reason = ended(stream.receive(
            "STREAM_CREATE",
            &json!({ "stream_key": key, "rtc_server_id": next_server,
                "rtc_channel_id": next_channel }),
        ));
        assert_eq!(reason, "The stream server changed.");
    }
    for bad in [
        json!({ "rtc_server_id": "1" }),
        json!({ "rtc_server_id": "abc" }),
        json!({ "rtc_server_id": "301", "rtc_channel_id": "-4" }),
        json!({}),
    ] {
        let mut stream = join("101");
        let mut data = bad;
        data["stream_key"] = json!(MINE);
        assert_eq!(
            ended(stream.receive("STREAM_CREATE", &data)),
            "The stream server changed."
        );
    }
    for (token, endpoint) in [
        ("other", "s.discord.media"),
        ("t", "other.discord.media"),
        ("", "s.discord.media"),
    ] {
        let (mut stream, key) = open("108");
        assert_eq!(
            ended(stream.receive("STREAM_SERVER_UPDATE", &server(&key, token, endpoint))),
            "The stream server changed. Reopen the stream."
        );
        assert!(stream.close().is_some(), "op 19 is still owed");
    }
    let (mut stream, key) = open("108");
    assert_eq!(
        ended(stream.receive(
            "STREAM_SERVER_UPDATE",
            &server(&key, "t", "example.invalid")
        )),
        "The stream server is unavailable."
    );
    // Nothing else is read after the end.
    assert!(matches!(
        stream.receive("STREAM_DELETE", &json!({ "stream_key": key })),
        StreamProgress::Ignored
    ));
}

#[test]
fn deletion_explains_itself() {
    let cases = [
        ("stream_full", false, "This stream is full."),
        (
            "unauthorized",
            false,
            "You don\u{2019}t have permission to use this stream.",
        ),
        (
            "safety_guild_rate_limited",
            false,
            "Try again in a few minutes.",
        ),
        (
            "invalid_channel",
            false,
            "This channel can\u{2019}t host a stream.",
        ),
        ("other", true, "Stream unavailable."),
        ("other", false, "Stream ended."),
    ];
    for (reason, unavailable, text) in cases {
        let (mut stream, key) = open("108");
        let got = ended(stream.receive(
            "STREAM_DELETE",
            &json!({ "stream_key": key, "reason": reason, "unavailable": unavailable }),
        ));
        assert_eq!(got, text);
        assert!(stream.deleted());
        assert_eq!(stream.close(), None, "a deleted stream sends no op 19");
    }
    let (mut stream, _) = open("108");
    assert!(matches!(
        stream.receive(
            "STREAM_DELETE",
            &json!({ "stream_key": "guild:100:555:999" })
        ),
        StreamProgress::Ignored
    ));
    assert!(!stream.deleted());
}

#[test]
fn viewers_are_filtered_and_bounded() {
    let mut stream = join("101");
    let mut ids: Vec<Value> = vec![
        json!("101"),
        json!("108"),
        json!("108"),
        json!(5),
        json!("x"),
        json!("1"),
    ];
    ids.extend((1000..2000).map(|i| json!(i.to_string())));
    stream.receive(
        "STREAM_UPDATE",
        &json!({ "stream_key": MINE, "viewer_ids": ids, "paused": true }),
    );
    assert_eq!(stream.viewers().len(), MAX_VIEWERS);
    assert_eq!(&*stream.viewers()[0], "108");
    assert!(stream.paused());
    stream.receive(
        "STREAM_UPDATE",
        &json!({ "stream_key": MINE, "paused": "no" }),
    );
    assert!(stream.paused(), "a mistyped field changes nothing");
    assert_eq!(stream.viewers().len(), MAX_VIEWERS);
    stream.receive(
        "STREAM_UPDATE",
        &json!({ "stream_key": MINE, "viewer_ids": [], "paused": false }),
    );
    assert!(stream.viewers().is_empty() && !stream.paused());
    assert_eq!(stream_credentials("102").media_group, 12345);
}
