use aaacord_content::compose::*;
use aaacord_content::search::{MessageFilter, SearchRoom};
use aaacord_types::{
    Attachment, Channel, CustomEmoji, Embed, Member, Post, Reaction, Role, RoomKind,
};
use chrono::{FixedOffset, TimeZone, Utc};

#[test]
fn filters() {
    let room = SearchRoom {
        id: "7",
        label: "#general",
        group: "Studio",
        dm: false,
    };
    let mut post = Post::new(
        "1",
        "12",
        "Mika",
        "Please read https://e.org 日本",
        Utc.with_ymd_and_hms(2026, 5, 2, 23, 0, 0).unwrap(),
    );
    post.embeds.push(Embed::default());
    post.reactions.push(Reaction {
        name: "🔥".into(),
        id: None,
        animated: false,
        count: 1,
        mine: false,
    });
    post.attachments.push(Attachment {
        name: "Plan.PDF".into(),
        content_type: "application/pdf".into(),
        ..Default::default()
    });
    post.mentions.push(("demo".into(), "Me".into()));
    let matches = |query: &str| MessageFilter::new(query, "demo").matches(room, &post, &Utc);
    for yes in [
        "",
        "from:miKa has:embed has:reaction \"please read\"",
        "from:12",
        "in:GENERAL in:studio in:7",
        "mentions:me mentions:demo",
        "has:file has:link",
        "plan.pdf",
        "日本",
        "on:2026-05-02",
        "before:2026-05-03 after:2026-05-01",
        "\"from:mi\"ka",
        "read \"Please",
    ] {
        assert!(matches(yes), "{yes}");
    }
    for no in [
        "from:me",
        "from:tess",
        "has:image",
        "has:reply",
        "has:nothing",
        "is:pinned",
        "is:dm",
        "before:2026-05-02",
        "on:2026-5-2",
        "on:soon",
        "\"please   read\"",
        "unknown:key",
    ] {
        assert!(!matches(no), "{no}");
    }
    let east = FixedOffset::east_opt(3 * 3600).unwrap();
    assert!(MessageFilter::new("on:2026-05-03", "demo").matches(room, &post, &east));
    post.mentioned_everyone = true;
    assert!(MessageFilter::new("mentions:someone", "demo").matches(room, &post, &Utc));
    assert!(MessageFilter::new("  \"\" ", "demo").is_empty());
}

#[test]
fn only_visible_mentions_may_ping() {
    let parse = |text: &str| allowed_mentions(text)["parse"].clone();
    assert_eq!(parse("plain text"), serde_json::json!([]));
    assert_eq!(parse("hello <@123>"), serde_json::json!(["users"]));
    assert_eq!(parse("hello <@!123>"), serde_json::json!(["users"]));
    assert_eq!(parse("@here"), serde_json::json!(["everyone"]));
    assert_eq!(parse("@everyone"), serde_json::json!(["everyone"]));
    assert_eq!(parse("<@&456>"), serde_json::json!(["roles"]));
    assert_eq!(
        parse("<@123> @here"),
        serde_json::json!(["users", "everyone"])
    );
    assert_eq!(
        allowed_mentions("x")["replied_user"],
        serde_json::json!(false)
    );
}

#[test]
fn completion_detection() {
    let at = |text: &str| completion_at(text, text.len(), false);
    let found = at("こんにちは 👋 @テス").unwrap();
    assert_eq!(
        (found.trigger, found.query.as_str()),
        (Trigger::Mention, "テス")
    );
    assert_eq!(&"こんにちは 👋 @テス"[found.start..found.end], "@テス");
    assert_eq!(at("(#gen").unwrap().trigger, Trigger::Channel);
    assert_eq!(at("[:jo").unwrap().trigger, Trigger::Emoji);
    assert_eq!(at("@").unwrap().query, "");
    for none in [":j", "a@b", "@a b", "`@x", "<@12", "12:30", "", "plain"] {
        assert!(at(none).is_none(), "{none}");
    }
    assert!(completion_at("@a", 2, true).is_none());
    assert!(completion_at("é@", 1, false).is_none() && completion_at("@", 9, false).is_none());
}

#[test]
fn suggestions_and_insertion() {
    let member = |id: &str, name: &str, handle: &str| Member {
        id: id.into(),
        name: name.into(),
        handle: handle.into(),
        ..Default::default()
    };
    let people = [
        member("demo", "Me", ""),
        member("tess", "Tess", "tess_h"),
        member("42", "Otto", "otto"),
    ];
    let members: Vec<&Member> = people.iter().collect();
    let role = |id: &str, name: &str, mentionable| Role {
        id: id.into(),
        name: name.into(),
        mentionable,
        ..Default::default()
    };
    let all_roles = [
        role("9", "everyone", true),
        role("77", "Testers", true),
        role("78", "Team", false),
    ];
    let roles: Vec<&Role> = all_roles.iter().collect();
    let mut channel = Channel::new("55", "general", RoomKind::Text);
    channel.category = Some("Chat".into());
    let rooms = [
        Channel::new("studio/lounge", "Lounge general", RoomKind::Voice),
        channel,
    ];
    let channels: Vec<&Channel> = rooms.iter().collect();
    let custom = [CustomEmoji {
        name: "joy_party".into(),
        id: "123".into(),
        animated: false,
    }];
    let mut usage = std::collections::HashMap::new();
    usage.insert("😹".to_owned(), 9);
    let sources = CompletionSources {
        channels: &channels,
        members: &members,
        roles: &roles,
        guild: Some(("9", "Studio")),
        custom_emoji: &custom,
        emoji_usage: Some(&usage),
        self_id: "demo",
        mention_everyone: true,
        nicknames: true,
    };
    let list = |text: &str, sources: &CompletionSources| {
        candidates(&completion_at(text, text.len(), false).unwrap(), sources)
    };
    let labels = |text: &str, sources: &CompletionSources| {
        list(text, sources)
            .into_iter()
            .map(|c| c.label)
            .collect::<Vec<_>>()
    };

    assert_eq!(
        labels("@", &sources),
        [
            "Otto", "Tess", "Testers", "Team", "here", "everyone", "time"
        ]
    );
    assert_eq!(labels("@he", &sources), ["here"]);
    let tess = &list("@te", &sources)[0];
    assert_eq!(
        (tess.insert.as_str(), tess.detail.as_str()),
        ("@Tess", "@tess_h")
    );
    assert_eq!(list("@ott", &sources)[0].insert, "<@42>");
    assert_eq!(list("@test", &sources)[0].insert, "<@&77>");
    let restricted = CompletionSources {
        mention_everyone: false,
        ..sources
    };
    assert!(
        !labels("@", &restricted)
            .iter()
            .any(|l| l == "Team" || l == "here")
    );
    assert!(labels("@", &restricted).iter().any(|l| l == "Testers"));
    let direct = CompletionSources {
        guild: None,
        ..sources
    };
    assert_eq!(labels("@", &direct), ["Otto", "Tess", "time"]);

    let found = list("#gen", &sources);
    assert_eq!(
        (found[0].insert.as_str(), found[0].detail.as_str()),
        ("<#55>", "Chat")
    );
    assert_eq!(
        (found[1].insert.as_str(), found[1].detail.as_str()),
        ("#Lounge general", "Voice")
    );

    let found = list(":joy", &sources);
    assert_eq!(found[0].label, "joy", "exact name first");
    assert_eq!(
        (found[1].insert.as_str(), found[1].detail.as_str()),
        ("<:joy_party:123>", "Studio")
    );
    assert_eq!(found[2].insert, "😹");
    assert!(
        list(":joy", &direct)
            .iter()
            .all(|c| c.kind == CandidateKind::Emoji && c.detail.is_empty())
    );

    let time = list("@ti", &sources).pop().unwrap();
    assert_eq!(time.insert_text(1_700_000_000), "<t:1700000000:f>");

    let token = completion_at("hi @he there", 6, false).unwrap();
    assert_eq!(
        apply_completion("hi @he there", &token, "@here", 2000),
        Some(("hi @here there".into(), 8))
    );
    let token = completion_at("@he", 3, false).unwrap();
    assert_eq!(
        apply_completion("@he", &token, "@here", 2000),
        Some(("@here ".into(), 6))
    );
    assert_eq!(apply_completion("@he", &token, "@here", 5), None);
    assert_eq!(apply_completion("é", &token, "@here", 2000), None);
}
