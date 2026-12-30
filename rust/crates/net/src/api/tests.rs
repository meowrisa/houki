use super::*;
use crate::error::{Error, Rejection, Uncertain};
use crate::test_support::{FakeHttp, FakeSockets, ok, session, session_with, status, wire};
use aaacord_types::{Component, ComponentOption, Post};
use serde_json::json;

const MESSAGE: &str = r#"{"id":"251","content":"hello","author":{"id":"1","username":"me"}}"#;

#[tokio::test]
async fn send_and_edit_payloads() {
    let http = FakeHttp::always(MESSAGE);
    let s = session(&http);
    let mut draft = Draft::new("hello");
    draft.reply_to = Some("251".into());
    s.send("87", Some("22"), &draft).await.unwrap();
    let body = http.last().json();
    let nonce = body["nonce"].as_str().unwrap().to_owned();
    assert_eq!(nonce.len(), 24);
    assert_eq!(
        body,
        json!({"content": "hello", "nonce": nonce, "enforce_nonce": true,
            "allowed_mentions": {"parse": [], "replied_user": false},
            "message_reference": {"message_id": "251", "channel_id": "87", "guild_id": "22", "fail_if_not_exists": false}})
    );
    // A retry of the same draft keeps its nonce; a new draft does not.
    s.send("87", Some("22"), &draft).await.unwrap();
    assert_eq!(http.last().json()["nonce"], nonce.as_str());
    s.send("87", Some("22"), &Draft::new("hello"))
        .await
        .unwrap();
    assert_ne!(http.last().json()["nonce"], nonce.as_str());

    let mut dm = Draft::new("hi");
    dm.reply_to = Some("252".into());
    dm.silent = true;
    s.send("88", None, &dm).await.unwrap();
    let body = http.last().json();
    assert_eq!(body["message_reference"]["channel_id"], "88");
    assert!(body["message_reference"].get("guild_id").is_none());
    assert_eq!(body["flags"], 4096);

    s.edit("87", "251", "edited").await.unwrap();
    assert_eq!(
        http.last().json(),
        json!({"content": "edited", "allowed_mentions": {"parse": [], "replied_user": false}})
    );
    let paths: Vec<String> = http
        .sent()
        .iter()
        .map(|r| format!("{} {}", r.method.as_str(), r.path()))
        .collect();
    assert_eq!(paths[0], "POST /api/v9/channels/87/messages");
    assert_eq!(paths[3], "POST /api/v9/channels/88/messages");
    assert_eq!(paths[4], "PATCH /api/v9/channels/87/messages/251");
}

#[test]
fn mention_kinds_follow_the_text() {
    let parse = |text| allowed_mentions(text)["parse"].clone();
    assert_eq!(parse("plain"), json!([]));
    assert_eq!(parse("<@1>"), json!(["users"]));
    assert_eq!(parse("<@&2>"), json!(["roles"]));
    assert_eq!(
        parse("<@&2> <@!3> @here"),
        json!(["users", "roles", "everyone"])
    );
    assert_eq!(parse("@everyone <@"), json!(["users", "everyone"]));
    assert_eq!(allowed_mentions("<@1>")["replied_user"], false);
}

#[tokio::test]
async fn refused_sends_never_leave_the_machine() {
    let http = FakeHttp::always(MESSAGE);
    let s = session(&http);
    let file = || Upload::bytes("a.txt", vec![1, 2, 3]).unwrap();
    let memo = || {
        Upload::voice_memo(
            vec![1],
            VoiceMemo {
                seconds: 1.0,
                waveform: vec![0],
            },
        )
        .unwrap()
    };
    let mut drafts = vec![
        Draft::new(""),
        Draft::new("  \n "),
        Draft::new("x".repeat(2001)),
        Draft::new("😀".repeat(1001)),
    ];
    let mut sticker = Draft::new("");
    sticker.sticker = Some("9".into());
    sticker.uploads = vec![file()];
    drafts.push(sticker);
    let mut many = Draft::new("x");
    many.uploads = (0..11).map(|_| file()).collect();
    drafts.push(many);
    let mut heavy = Draft::new("x");
    heavy.uploads = (0..2)
        .map(|_| Upload::bytes("big", vec![0; 13 * 1024 * 1024]).unwrap())
        .collect();
    drafts.push(heavy);
    for extra in [("text", vec![memo()]), ("", vec![memo(), file()])] {
        let mut draft = Draft::new(extra.0);
        draft.uploads = extra.1;
        drafts.push(draft);
    }
    let mut bad_reply = Draft::new("x");
    bad_reply.reply_to = Some("demo".into());
    drafts.push(bad_reply);
    for draft in drafts {
        let error = s.send("87", None, &draft).await.unwrap_err();
        assert!(matches!(error, Error::Invalid(_)), "{error:?}");
        assert!(!error.may_have_been_delivered());
    }
    assert!(Upload::bytes("big", vec![0; 20 * 1024 * 1024 + 1]).is_err());
    assert!(s.edit("87", "251", " ").await.is_err());
    assert_eq!(http.calls(), 0);
    let mut only_sticker = Draft::new("");
    only_sticker.sticker = Some("9".into());
    s.send("87", None, &only_sticker).await.unwrap();
    assert_eq!(http.last().json()["sticker_ids"], json!(["9"]));
    // 2,000 UTF-16 units exactly is allowed.
    s.send("87", None, &Draft::new("😀".repeat(1000)))
        .await
        .unwrap();
}

#[tokio::test]
async fn multipart_uploads() {
    let http = FakeHttp::always(MESSAGE);
    let s = session(&http);
    let mut draft = Draft::new("with file");
    let mut upload = Upload::bytes("a \"b\".png", vec![1, 2, 3]).unwrap();
    upload.spoiler = true;
    upload.description = "alt".into();
    draft.uploads = vec![upload];
    s.send("87", None, &draft).await.unwrap();
    let sent = http.last();
    assert_eq!(sent.parts.len(), 2);
    assert_eq!(
        (sent.parts[0].name.as_str(), sent.parts[0].content_type),
        ("payload_json", "application/json; charset=utf-8")
    );
    assert_eq!(sent.parts[1].name, "files[0]");
    assert_eq!(
        sent.parts[1].file_name.as_deref(),
        Some("SPOILER_a _b_.png")
    );
    assert_eq!(
        (sent.parts[1].content_type, sent.parts[1].data.as_slice()),
        ("application/octet-stream", &[1u8, 2, 3][..])
    );
    assert_eq!(
        sent.json()["attachments"],
        json!([{"id": 0, "filename": "SPOILER_a \"b\".png", "description": "alt"}])
    );

    let mut memo = Draft::new("");
    memo.silent = true;
    memo.uploads = vec![
        Upload::voice_memo(
            vec![9],
            VoiceMemo {
                seconds: 2.5,
                waveform: vec![1, 2, 3],
            },
        )
        .unwrap(),
    ];
    s.send("87", None, &memo).await.unwrap();
    let sent = http.last();
    let body = sent.json();
    assert!(body.get("content").is_none());
    assert_eq!(body["flags"], 4096 | 8192);
    assert_eq!(
        body["attachments"],
        json!([{"id": 0, "filename": "voice-message.ogg", "duration_secs": 2.5, "waveform": "AQID"}])
    );
    assert_eq!(sent.parts[1].content_type, "audio/ogg");
}

#[tokio::test]
async fn disk_uploads_are_checked_on_send() {
    let dir = std::env::temp_dir().join(format!("aaacord-net-{}", uuid::Uuid::new_v4().simple()));
    std::fs::create_dir_all(&dir).unwrap();
    let path = dir.join("note.txt");
    std::fs::write(&path, b"one").unwrap();
    let http = FakeHttp::always(MESSAGE);
    let s = session(&http);
    let mut draft = Draft::new("");
    draft.uploads = vec![Upload::file(&path).unwrap()];
    s.send("87", None, &draft).await.unwrap();
    assert_eq!(http.last().parts[1].data, b"one");
    std::fs::write(&path, b"changed").unwrap();
    assert_eq!(
        s.send("87", None, &draft).await,
        Err(Error::Invalid(
            "An attachment changed. Remove it and select it again."
        ))
    );
    assert_eq!(http.calls(), 1);
    assert!(Upload::file(dir.join("missing")).is_err());
    std::fs::write(dir.join("empty"), b"").unwrap();
    assert!(Upload::file(dir.join("empty")).is_err());
    std::fs::remove_dir_all(&dir).unwrap();
}

#[tokio::test]
async fn message_endpoints() {
    let http = FakeHttp::always("[]");
    let s = session(&http);
    s.history("87", Some("5")).await.unwrap();
    s.around("87", "9").await.unwrap();
    s.unread_messages("87", Some("7")).await.unwrap();
    s.unread_messages("87", None).await.unwrap();
    s.react("87", "251", "party:123", false).await.unwrap();
    s.react("87", "251", "👍", true).await.unwrap();
    s.typing("87").await.unwrap();
    s.pin("87", "251", true).await.unwrap();
    s.delete("87", "251").await.unwrap();
    let lines: Vec<String> = http
        .sent()
        .iter()
        .map(|r| {
            format!(
                "{} {}",
                r.method.as_str(),
                r.path().trim_start_matches("/api/v9/")
            )
        })
        .collect();
    assert_eq!(
        lines,
        [
            "GET channels/87/messages?limit=60&before=5",
            "GET channels/87/messages?around=9&limit=50",
            "GET channels/87/messages?limit=50&after=7",
            "GET channels/87/messages?limit=50",
            "DELETE channels/87/messages/251/reactions/party%3A123/@me",
            "PUT channels/87/messages/251/reactions/%F0%9F%91%8D/@me",
            "POST channels/87/typing",
            "PUT channels/87/messages/pins/251",
            "DELETE channels/87/messages/251",
        ]
    );
}

#[tokio::test]
async fn reads_are_told_one_by_one_or_together() {
    let http = FakeHttp::always("{\"token\":null}");
    let s = session(&http);
    let read = |channel: &str, message: &str| (channel.into(), message.into());
    s.mark_read(&[]).await.unwrap();
    assert_eq!(http.calls(), 0);
    s.mark_read(&[read("87", "251")]).await.unwrap();
    let sent = http.last();
    assert_eq!(sent.method.as_str(), "POST");
    assert_eq!(sent.path(), "/api/v9/channels/87/messages/251/ack");
    assert_eq!(sent.json(), serde_json::json!({ "token": null }));
    s.mark_read(&[read("87", "251"), read("88", "252")])
        .await
        .unwrap();
    let sent = http.last();
    assert_eq!(sent.path(), "/api/v9/read-states/ack-bulk");
    assert_eq!(
        sent.json(),
        serde_json::json!({"read_states": [
            {"channel_id": "87", "message_id": "251", "read_state_type": 0},
            {"channel_id": "88", "message_id": "252", "read_state_type": 0},
        ]})
    );
    assert!(matches!(
        s.mark_read(&[read("87", "friends")]).await.unwrap_err(),
        crate::error::Error::Invalid(_)
    ));
    let many = vec![read("87", "251"); crate::api::MAX_READS + 1];
    assert!(matches!(
        s.mark_read(&many).await.unwrap_err(),
        crate::error::Error::Invalid(_)
    ));
    assert_eq!(http.calls(), 2);
}

#[tokio::test]
async fn block_user_sends_type_two_and_rejects_bad_ids() {
    let http = FakeHttp::always("{}");
    let s = session(&http);
    s.block_user("42").await.unwrap();
    let sent = http.last();
    assert_eq!(sent.method.as_str(), "PUT");
    assert_eq!(sent.path(), "/api/v9/users/@me/relationships/42");
    assert_eq!(sent.json(), serde_json::json!({ "type": 2 }));
    assert_eq!(
        s.block_user("bad/id").await.unwrap_err(),
        Error::Invalid(BAD_ID)
    );
    assert_eq!(http.calls(), 1);
}

#[tokio::test]
async fn invalid_ids_send_nothing() {
    let http = FakeHttp::always("{}");
    let s = session(&http);
    let bad = "87/../../users";
    let invalid = |e: Error| assert_eq!(e, Error::Invalid(BAD_ID));
    invalid(s.history(bad, None).await.unwrap_err());
    invalid(s.history("1", Some(bad)).await.unwrap_err());
    invalid(s.delete("1", bad).await.unwrap_err());
    invalid(s.typing("demo").await.unwrap_err());
    invalid(s.user("").await.unwrap_err());
    invalid(s.profile("@me", None).await.unwrap_err());
    invalid(s.create_dm("studio/lounge").await.unwrap_err());
    invalid(s.leave_guild("123456789012345678901").await.unwrap_err());
    invalid(s.guild_channels("-1").await.unwrap_err());
    invalid(s.command_index(Some("x")).await.unwrap_err());
    invalid(s.join_thread("x").await.unwrap_err());
    invalid(s.remove_relationship("x").await.unwrap_err());
    assert_eq!(http.calls(), 0);
}

#[tokio::test]
async fn pins_mentions_and_search() {
    let http = FakeHttp::new(|r, _| {
        let path = r.path();
        if path.contains("/pins") {
            ok(
                r#"{"items":[{"pinned_at":"2026-01-02T00:00:00+00:00","message":{"id":"1"}}],"has_more":true}"#,
            )
        } else if path.contains("/mentions") {
            ok(
                r#"{"items":[{"channel_id":"5","message":{"id":"1","guild_id":"7"}},{"id":"2","channel_id":"6"},{"id":"3"},4]}"#,
            )
        } else if path.contains("content=indexing") {
            status(202, r#"{"retry_after":2}"#)
        } else {
            ok(r#"{"messages":[[{"id":"1","channel_id":"5"}]]}"#)
        }
    });
    let s = session(&http);
    let page = s.pins("87", None).await.unwrap();
    assert_eq!(
        (page.items.len(), page.before.as_deref()),
        (1, Some("2026-01-02T00:00:00+00:00"))
    );
    s.pins("87", page.before.as_deref()).await.unwrap();
    assert!(
        http.last()
            .path()
            .ends_with("&before=2026-01-02T00%3A00%3A00%2B00%3A00")
    );

    let mentions = s.mentions().await.unwrap();
    let found: Vec<_> = mentions
        .iter()
        .map(|m| (&*m.channel, &*m.guild, m.message["id"].as_str().unwrap()))
        .collect();
    assert_eq!(found, [("5", "7", "1"), ("6", "", "2")]);

    let hits = s.search("22", "a b&c", 25).await.unwrap();
    assert_eq!((hits.len(), &*hits[0].channel), (1, "5"));
    assert_eq!(
        http.last().path(),
        "/api/v9/guilds/22/messages/search?content=a%20b%26c&offset=25&limit=25"
    );
    assert_eq!(
        s.search("22", "indexing", 0).await.unwrap_err(),
        Error::Invalid("Discord is indexing this server. Try again later.")
    );
    let calls = http.calls();
    assert!(s.search("22", "", 0).await.is_err());
    assert!(s.search("22", "x", 9976).await.is_err());
    assert_eq!(http.calls(), calls);
}

#[tokio::test]
async fn threads_and_forum_posts() {
    let http = FakeHttp::always("{}");
    let s = session(&http);
    s.create_thread_from_message("87", "251", "  Topic ", 1440)
        .await
        .unwrap();
    assert_eq!(
        http.last().json(),
        json!({"name": "Topic", "auto_archive_duration": 1440})
    );
    s.create_thread("87", "Side", 60, 12).await.unwrap();
    assert_eq!(
        http.last().json(),
        json!({"name": "Side", "auto_archive_duration": 60, "type": 12})
    );
    s.create_forum_post("87", "Post", "body", 10080, &["3", "4"])
        .await
        .unwrap();
    assert_eq!(
        http.last().json(),
        json!({"name": "Post", "auto_archive_duration": 10080, "message": {"content": "body"}, "applied_tags": ["3", "4"]})
    );
    s.archived_threads("87", Some("2026-01-01T00:00:00Z"), 25)
        .await
        .unwrap();
    assert_eq!(
        http.last().path(),
        "/api/v9/channels/87/threads/archived/public?limit=25&before=2026-01-01T00%3A00%3A00Z"
    );
    s.join_thread("9").await.unwrap();
    s.leave_thread("9").await.unwrap();
    s.active_threads("22").await.unwrap();
    assert!(s.thread_members("9").await.unwrap().is_empty());
    let calls = http.calls();
    assert!(s.create_thread("87", "  ", 60, 11).await.is_err());
    assert!(s.create_thread("87", "x", 5, 11).await.is_err());
    assert!(s.create_thread("87", "x", 60, 2).await.is_err());
    assert!(s.create_forum_post("87", "x", " ", 60, &[]).await.is_err());
    assert!(
        s.create_forum_post("87", "x", "y", 60, &["1", "2", "3", "4", "5", "6"])
            .await
            .is_err()
    );
    assert!(s.archived_threads("87", None, 101).await.is_err());
    assert_eq!(http.calls(), calls);
}

#[tokio::test]
async fn social_requests() {
    let http = FakeHttp::always("[]");
    let s = session(&http);
    s.relationships().await.unwrap();
    s.add_friend("mika", Some(""), Some("hi")).await.unwrap();
    assert_eq!(
        http.last().json(),
        json!({"username": "mika", "note": "hi"})
    );
    s.accept_friend("5").await.unwrap();
    assert_eq!(
        (http.last().method.as_str(), http.last().json()),
        ("PUT", json!({}))
    );
    s.remove_relationship("5").await.unwrap();
    s.create_dm("5").await.unwrap();
    assert_eq!(http.last().json(), json!({"recipient_id": "5"}));
    s.profile("5", Some("22")).await.unwrap();
    assert_eq!(
        http.last().path(),
        "/api/v9/users/5/profile?with_mutual_guilds=true&with_mutual_friends=true&with_mutual_friends_count=true&guild_id=22"
    );
    s.profile("5", Some("@friends")).await.unwrap();
    assert!(!http.last().path().contains("guild_id"));
    s.ring("9").await.unwrap();
    assert_eq!(
        (http.last().path(), http.last().json()),
        ("/api/v9/channels/9/call/ring", json!({"recipients": null}))
    );
    s.decline("9").await.unwrap();
    assert_eq!(
        (http.last().path(), http.last().json()),
        ("/api/v9/channels/9/call/stop-ringing", json!({}))
    );
}

#[tokio::test]
async fn directory_order_warning_and_terminal_stop() {
    let http = FakeHttp::new(|r, _| match r.path() {
        "/api/v9/users/@me" => ok(r#"{"id":"1","username":"Mika"}"#),
        "/api/v9/users/@me/guilds?limit=200" => ok(r#"[{"id":"22","name":"g"}]"#),
        _ => status(403, "{}"),
    });
    let s = session(&http);
    let mut stages = Vec::new();
    let directory = s.directory(|stage| stages.push(stage)).await.unwrap();
    assert_eq!(stages, ["Account", "Servers", "Direct messages"]);
    assert_eq!((directory.guilds.len(), directory.dms.len()), (1, 0));
    assert_eq!(directory.warning, Some(crate::error::INBOX_WARNING));
    assert_eq!(s.self_id().as_deref(), Some("1"));

    let http = FakeHttp::new(|r, _| {
        if r.path() == "/api/v9/users/@me" {
            ok(r#"{"id":"1"}"#)
        } else {
            status(403, r#"{"code":50178}"#)
        }
    });
    let s = session(&http);
    assert_eq!(
        s.directory(|_| {}).await.unwrap_err(),
        Error::SessionRejected(Rejection::Verification)
    );
    assert!(s.ended());
    assert_eq!(http.calls(), 2);

    let http = FakeHttp::always(r#"{"id":"abc"}"#);
    assert_eq!(
        session(&http).me().await.unwrap_err(),
        Error::Uncertain(Uncertain::BadResponse)
    );
}

#[test]
fn invite_codes() {
    for good in [
        "abc123",
        " discord.gg/abc123 ",
        "https://discord.com/invite/abc123",
        "https://ptb.discord.com/invite/abc123?x=1",
        "http://discord.gg/abc123/",
    ] {
        assert_eq!(parse_invite_code(good).as_deref(), Some("abc123"), "{good}");
    }
    for bad in [
        "",
        "a",
        "has space",
        "https://example.com/invite/abc",
        "https://discord.com/abc",
        "https://discord.gg.example/abc",
        "discord.gg/",
        "../x",
    ] {
        assert_eq!(parse_invite_code(bad), None, "{bad}");
    }
}

#[tokio::test]
async fn invites_and_servers() {
    let http = FakeHttp::new(|r, _| match (r.method.as_str(), r.path()) {
        ("POST", "/api/v9/invites/abc") => ok(r#"{"code":"abc"}"#),
        ("GET", p) if p.starts_with("/api/v9/invites/abc") => ok(
            r#"{"code":"abc","guild":{"id":"22","name":"G"},"inviter":{"username":"mika"},"approximate_member_count":4}"#,
        ),
        ("POST", "/api/v9/channels/5/invites") => ok(r#"{"code":"new-code"}"#),
        ("POST", "/api/v9/guilds") => ok(r#"{"id":"33","name":"Mine"}"#),
        ("PATCH", "/api/v9/guilds/22/members/@me") => ok(r#"{"nick":"Star"}"#),
        _ => status(404, "{}"),
    });
    let s = session(&http);
    let info = s.accept_invite("discord.gg/abc").await.unwrap();
    assert_eq!(
        (
            &*info.guild_id,
            info.guild_name.as_str(),
            info.members,
            info.inviter.as_str()
        ),
        ("22", "G", 4, "mika")
    );
    assert_eq!(http.sent().len(), 2);
    assert_eq!(http.sent()[0].json(), json!({}));
    assert_eq!(s.create_invite("5").await.unwrap(), "new-code");
    assert_eq!(
        http.last().json(),
        json!({"max_age": 86400, "max_uses": 0, "temporary": false, "unique": true})
    );
    let gone = s.revoke_invite("zz").await.unwrap_err();
    assert_eq!(
        gone.invite_message(),
        "This invite is invalid or has expired."
    );
    assert_eq!(
        gone.server_action_message(),
        "The server, channel or invite is no longer available."
    );
    assert_eq!(s.create_guild(" Mine ").await.unwrap()["id"], "33");
    assert_eq!(http.last().json(), json!({"name": "Mine"}));
    let member = s.set_nickname("22", Some(" Star ")).await.unwrap();
    assert_eq!(member["nick"], "Star");
    assert_eq!(http.last().json(), json!({"nick": "Star"}));
    s.set_nickname("22", None).await.unwrap();
    assert_eq!(http.last().json(), json!({"nick": null}));
    let calls = http.calls();
    assert!(s.set_nickname("22", Some(&"x".repeat(33))).await.is_err());
    assert!(s.create_guild("x").await.is_err());
    assert!(s.revoke_invite("bad code").await.is_err());
    assert!(s.invite("https://example.com/x").await.is_err());
    assert_eq!(http.calls(), calls);
}

#[tokio::test]
async fn gifs_stickers_and_favorites() {
    let http = FakeHttp::always(r#"{"settings":"%%%"}"#);
    let s = session(&http);
    s.gif_search("cat & dog", 500).await.unwrap();
    assert_eq!(
        http.last().path(),
        "/api/v9/gifs/search?q=cat%20%26%20dog&limit=50&media_format=gif"
    );
    s.gif_trending(0).await.unwrap();
    assert_eq!(
        http.last().path(),
        "/api/v9/gifs/trending?limit=1&media_format=gif"
    );
    s.sticker_packs().await.unwrap();
    s.guild_stickers("22").await.unwrap();
    assert!(s.favorite_gifs().await.unwrap().is_empty());
    assert_eq!(
        (http.last().method.as_str(), http.last().path()),
        ("GET", "/api/v9/users/@me/settings-proto/2")
    );
}

fn field(number: u64, wire: u64, payload: &[u8]) -> Vec<u8> {
    let mut out = varint(number << 3 | wire);
    if wire == 2 {
        out.extend(varint(payload.len() as u64));
    }
    out.extend_from_slice(payload);
    out
}

fn varint(mut value: u64) -> Vec<u8> {
    let mut out = Vec::new();
    loop {
        let byte = (value & 0x7F) as u8;
        value >>= 7;
        out.push(byte | if value > 0 { 0x80 } else { 0 });
        if value == 0 {
            return out;
        }
    }
}

fn favorite(key: &str, src: &str, order: u64) -> Vec<u8> {
    let value = [
        field(2, 2, src.as_bytes()),
        field(3, 0, &varint(320)),
        field(4, 0, &varint(99_999)),
        field(5, 0, &varint(order)),
    ]
    .concat();
    field(
        1,
        2,
        &[field(1, 2, key.as_bytes()), field(2, 2, &value)].concat(),
    )
}

#[test]
fn favorite_gif_protobuf() {
    let favorites = [
        favorite(
            "https://tenor.com/view/happy_cat-12.gif",
            "https://media.tenor.com/a.mp4",
            1,
        ),
        favorite("not a url", "https://media.tenor.com/b.gif", 5),
        favorite("javascript:alert(1)", "file:///x", 9),
        field(3, 1, &[0; 8]),
    ]
    .concat();
    let blob = [
        field(1, 0, &varint(7)),
        field(2, 2, &favorites),
        field(9, 5, &[0; 4]),
    ]
    .concat();
    let items = decode_favorite_gifs(&blob);
    assert_eq!(items.len(), 2);
    assert_eq!(items[0].url, "https://media.tenor.com/b.gif");
    assert_eq!(
        (items[1].title.as_str(), items[1].preview_url.as_str()),
        ("happy cat 12", "https://media.tenor.com/a.mp4")
    );
    assert_eq!(
        (items[1].width, items[1].height, items[1].id.len()),
        (320, 10_000, 12)
    );
    for cut in 0..blob.len() {
        decode_favorite_gifs(&blob[..cut]);
    }
    assert!(decode_favorite_gifs(&[0xFF; 64]).is_empty());
    let many: Vec<u8> = (0..600)
        .flat_map(|i| favorite(&format!("https://x.example/{i}.gif"), "", i))
        .collect();
    assert_eq!(decode_favorite_gifs(&field(2, 2, &many)).len(), 200);
}

#[tokio::test]
async fn slash_commands_and_autocomplete() {
    let http = FakeHttp::always("{}");
    let s = session(&http);
    s.command_index(Some("777")).await.unwrap();
    assert_eq!(
        http.last().path(),
        "/api/v9/guilds/777/application-command-index"
    );
    s.command_index(None).await.unwrap();
    assert_eq!(
        http.last().path(),
        "/api/v9/users/@me/application-command-index"
    );

    let command = CommandRef {
        application_id: "555",
        id: "1002",
        name: "tag",
        kind: 1,
        version: "2",
    };
    let target = Target {
        channel: "21",
        guild: Some("777"),
    };
    let path = [
        PathOption {
            name: "admin",
            kind: 2,
        },
        PathOption {
            name: "delete",
            kind: 1,
        },
    ];
    let values = [CommandValue {
        name: "name",
        kind: 3,
        value: json!("bugs"),
    }];
    s.run_command(target, &command, &path, &values, "nonce-1")
        .await
        .unwrap();
    assert_eq!(
        http.last().json(),
        json!({"type": 2, "application_id": "555", "channel_id": "21", "guild_id": "777", "session_id": "", "nonce": "nonce-1",
            "data": {"id": "1002", "name": "tag", "type": 1, "version": "2", "options": [
                {"name": "admin", "type": 2, "options": [{"name": "delete", "type": 1, "options": [{"name": "name", "type": 3, "value": "bugs"}]}]}]}})
    );
    let focused = CommandValue {
        name: "name",
        kind: 3,
        value: json!("bu"),
    };
    s.autocomplete(
        Target {
            channel: "21",
            guild: None,
        },
        &command,
        &[PathOption {
            name: "show",
            kind: 1,
        }],
        &[],
        &focused,
        "n2",
    )
    .await
    .unwrap();
    let body = http.last().json();
    assert_eq!(body["type"], 4);
    assert!(body.get("guild_id").is_none());
    assert_eq!(
        body["data"]["options"][0]["options"][0],
        json!({"name": "name", "type": 3, "value": "bu", "focused": true})
    );
}

#[tokio::test]
async fn components_and_modals_need_a_live_session() {
    let http = FakeHttp::new(|_, _| status(204, ""));
    let s = session_with(&http, &FakeSockets::default());
    let mut post = Post::new("251", "555", "bot", "", chrono::Utc::now());
    post.application_id = Some("555".into());
    post.flags = 64;
    let button = Component {
        kind: 2,
        style: 1,
        custom_id: "go".into(),
        ..Default::default()
    };
    let select = Component {
        kind: 3,
        custom_id: "pick".into(),
        min: 1,
        max: 1,
        options: vec![ComponentOption {
            value: "a".into(),
            ..Default::default()
        }],
        ..Default::default()
    };
    let users = Component {
        kind: 5,
        custom_id: "who".into(),
        min: 1,
        max: 2,
        ..Default::default()
    };
    let target = Target {
        channel: "21",
        guild: Some("777"),
    };
    let modal = ModalSubmit {
        id: "600",
        application_id: "555",
        channel_id: "21",
        guild_id: Some("777"),
        custom_id: "form",
        components: vec![json!({"type": 1})],
    };
    assert!(!s.can_interact(&post, &button));
    assert!(s.interact(target, &post, &button, &[]).await.is_err());
    assert_eq!(
        s.submit_modal(&modal, "n").await.unwrap_err(),
        Error::NotConnected
    );
    assert_eq!(http.calls(), 0);

    let (socket, mut peer) = wire();
    let (tx, mut rx) = crate::gateway::event_channel(8);
    peer.feed(json!({"op": 10, "d": {"heartbeat_interval": 175_000}}));
    peer.feed(json!({"op": 0, "t": "READY", "s": 1, "d": {"session_id": "offline", "resume_gateway_url": "wss://gateway.discord.gg"}}));
    let task = tokio::spawn({
        let s = s.clone();
        async move {
            s.run_gateway(socket, &tx, Some(std::time::Duration::from_secs(150)))
                .await
        }
    });
    peer.expect(2).await;
    assert_eq!(&*rx.recv().await.unwrap().kind, "READY");

    assert!(s.can_interact(&post, &button));
    s.interact(target, &post, &button, &[]).await.unwrap();
    let body = http.last().json();
    assert_eq!(
        (
            &body["type"],
            &body["message_id"],
            &body["message_flags"],
            &body["session_id"]
        ),
        (&json!(3), &json!("251"), &json!(64), &json!("offline"))
    );
    assert_eq!(
        body["data"],
        json!({"component_type": 2, "custom_id": "go"})
    );
    assert!(body["nonce"].as_str().unwrap().parse::<u64>().unwrap() > 1 << 40);
    s.interact(target, &post, &select, &["a"]).await.unwrap();
    assert_eq!(http.last().json()["data"]["values"], json!(["a"]));
    s.interact(target, &post, &users, &["1", "2"])
        .await
        .unwrap();
    let calls = http.calls();
    for (part, values) in [
        (&select, vec!["b"]),
        (&select, vec![]),
        (&users, vec!["1", "1"]),
        (&users, vec!["x"]),
        (&users, vec!["1", "2", "3"]),
    ] {
        assert_eq!(
            s.interact(target, &post, part, &values).await.unwrap_err(),
            Error::Invalid("Invalid selection.")
        );
    }
    let link = Component {
        kind: 2,
        style: 5,
        custom_id: "go".into(),
        ..Default::default()
    };
    let disabled = Component {
        disabled: true,
        ..button.clone()
    };
    let mut deleted = post.clone();
    deleted.deleted = true;
    assert!(
        !s.can_interact(&post, &link)
            && !s.can_interact(&post, &disabled)
            && !s.can_interact(&deleted, &button)
    );
    assert_eq!(http.calls(), calls);

    s.submit_modal(&modal, "nonce-5").await.unwrap();
    assert_eq!(
        http.last().json(),
        json!({"type": 5, "application_id": "555", "channel_id": "21", "guild_id": "777", "session_id": "offline", "nonce": "nonce-5",
            "data": {"id": "600", "custom_id": "form", "components": [{"type": 1}]}})
    );
    s.close();
    task.await.unwrap().unwrap();
}
