//! Thread and forum checks.

mod common;

use aaacord_directory::threads::*;
use aaacord_types::RoomKind;
use chrono::TimeZone;
use common::*;
use serde_json::json;

#[test]
fn forums_posts_and_threads_are_placed_and_gated() {
    let directory = snapshot(&thread_fixture(true, true, true), "41");
    let rooms = directory.visible(now());
    let (welcome, old, general, hidden, media) = (snow(1), snow(2), snow(3), snow(4), snow(5));
    assert!(rooms.iter().all(|r| &*r.id != "108" && *r.id != *hidden));

    let forum = channel(&rooms, "105");
    assert_eq!(forum.category.as_deref(), Some("Community"));
    assert_eq!(&*forum.topic, "Ask questions");
    let a = forum.access;
    assert!(!a.send && !a.history && !a.join && !a.react && !a.pin);
    assert_eq!(channel(&rooms, "106").kind, RoomKind::MediaForum);

    let info = forum.forum.as_ref().unwrap();
    assert_eq!(
        (info.default_sort, info.default_layout, info.can_post),
        (1, 2, true)
    );
    assert_eq!(info.tags.len(), 2);
    assert_eq!(
        (
            &*info.tags[0].id,
            &*info.tags[0].emoji_name,
            info.tags[0].moderated
        ),
        ("9001", "🐛", false)
    );
    assert_eq!(info.tags[1].emoji_id.as_deref(), Some("555"));
    assert!(info.tags[1].moderated);
    assert_eq!(tag_label(&info.tags[0]), "🐛 Bug");

    assert!(directory.is_forum("105") && directory.is_forum("106") && !directory.is_forum("102"));
    assert!(directory.is_thread(&welcome) && !directory.is_thread("105"));

    let post = channel(&rooms, &welcome);
    assert_eq!(post.category_id.as_deref(), Some("105"));
    assert!(post.access.send && post.access.history && post.access.react);
    let archived = channel(&rooms, &old);
    assert!(!archived.access.send && !archived.access.react && !archived.access.pin);
    assert!(archived.access.history);
    let text = channel(&rooms, &general);
    assert_eq!(text.category_id.as_deref(), Some("101"));
    assert!(text.access.send);
    assert_eq!(channel(&rooms, &media).category_id.as_deref(), Some("106"));
    // Within a category the forum row sorts apart from its own posts.
    assert_eq!(rooms[0].category_id.as_deref(), Some("101"));

    let t = post.thread.as_ref().unwrap();
    assert!(t.joined && !t.archived && !t.locked && !t.private);
    assert_eq!(
        (t.auto_archive_minutes, t.message_count, t.member_count),
        (4320, 4, 2)
    );
    assert_eq!(texts(&t.applied_tags), ["9001"]);
    assert_eq!(
        t.archived_at,
        Some(thread_base() + chrono::Duration::hours(5))
    );
    assert_eq!(post.last_id.as_deref(), Some(snow(5).as_str()));
    let t = archived.thread.as_ref().unwrap();
    assert!(t.archived && t.locked && !t.joined);
    assert_eq!(
        t.archived_at,
        Some(chrono::Utc.with_ymd_and_hms(2026, 12, 1, 3, 0, 0).unwrap())
    );

    let listed = directory.threads_for("105", now());
    assert_eq!(
        ids(&listed),
        [welcome.as_str(), old.as_str()],
        "newest activity first"
    );

    assert!(directory.can_post("105", now()) && !directory.can_post("102", now()));
    assert!(directory.can_create_thread("102", false, now()));
    assert!(directory.can_create_thread("102", true, now()));
    assert!(!directory.can_create_thread("105", false, now()));
    assert!(directory.can_send_in_thread(&welcome, now()));
    assert!(!directory.can_send_in_thread(&old, now()));
    assert_eq!(directory.new_thread_type("102", now()), 11);
}

#[test]
fn thread_and_post_permissions_are_separate() {
    let welcome = snow(1);
    let no_send = snapshot(&thread_fixture(false, true, true), "41");
    assert!(!no_send.can_post("105", now()));
    assert!(!no_send.forum("105", now()).unwrap().can_post);
    assert!(!no_send.can_create_thread("102", false, now()));
    assert!(!no_send.access("102", now()).unwrap().send);

    let no_thread_send = snapshot(&thread_fixture(true, false, true), "41");
    assert!(!no_thread_send.can_send_in_thread(&welcome, now()));
    assert!(!no_thread_send.access(&welcome, now()).unwrap().send);

    let no_create = snapshot(&thread_fixture(true, true, false), "41");
    assert!(no_create.can_create_thread("102", true, now()));
    assert!(!no_create.can_create_thread("102", false, now()));
}

#[test]
fn updates_refresh_metadata_and_partial_ones_keep_it() {
    let welcome = snow(1);
    let mut directory = snapshot(&thread_fixture(true, true, true), "41");
    directory.put(&json!({
        "id": welcome, "name": "Renamed post",
        "thread_metadata": {"archived": true, "locked": true, "auto_archive_duration": 60,
            "archive_timestamp": "2026-12-02T00:00:00Z"},
        "applied_tags": ["9002"], "message_count": 9, "member_count": 5,
        "last_message_id": snow(7), "owner_id": "46"
    }));
    let room = directory.channel(&welcome, now()).unwrap();
    assert!(&*room.name == "Renamed post" && !room.access.send && !room.access.react);
    let info = room.thread.unwrap();
    assert!(info.archived && info.locked && &*info.owner_id == "46");
    assert_eq!(
        (
            info.auto_archive_minutes,
            info.message_count,
            info.member_count
        ),
        (60, 9, 5)
    );

    directory.put(&json!({"id": welcome, "name": "Partial rename"}));
    let info = directory.channel(&welcome, now()).unwrap().thread.unwrap();
    assert!(info.archived && info.message_count == 9 && info.joined);
    assert_eq!(texts(&info.applied_tags), ["9002"]);

    directory.put(&json!({"id": welcome, "thread_metadata": {"archived": false, "locked": false}}));
    assert!(directory.access(&welcome, now()).unwrap().send);
}

#[test]
fn thread_membership_events_track_the_signed_in_user() {
    let welcome = snow(1);
    let mut directory = snapshot(&thread_fixture(true, true, true), "41");
    let joined = |d: &aaacord_directory::GuildDirectory| {
        let t = d.channel(&welcome, now()).unwrap().thread.unwrap();
        (t.joined, t.member_count)
    };
    directory.apply_thread_members(
        &json!({"id": welcome, "member_count": 7, "removed_member_ids": ["41"], "added_members": []}),
    );
    assert_eq!(joined(&directory), (false, 7));
    directory.apply_thread_members(
        &json!({"id": welcome, "member_count": 8, "added_members": [{"user_id": "41"}]}),
    );
    assert_eq!(joined(&directory), (true, 8));
    directory.apply_thread_member(&json!({"id": welcome, "user_id": "99"}));
    assert_eq!(joined(&directory), (true, 8));
    directory.apply_thread_members(&json!({"id": welcome, "removed_member_ids": ["41"]}));
    directory.apply_thread_member(&json!({"id": welcome, "user_id": "41"}));
    assert_eq!(joined(&directory), (true, 8));
}

#[test]
fn list_sync_replaces_only_active_threads_of_listed_parents() {
    let (welcome, old, general, fresh) = (snow(1), snow(2), snow(3), snow(8));
    let mut directory = snapshot(&thread_fixture(true, true, true), "41");
    directory.sync_threads(&json!({
        "channel_ids": ["105"],
        "threads": [{"id": fresh, "name": "Synced post", "type": 11, "parent_id": "105",
            "thread_metadata": {"archived": false, "locked": false}}],
        "members": [{"id": fresh, "user_id": "41"}]
    }));
    let rooms = directory.visible(now());
    assert!(channel(&rooms, &fresh).thread.as_ref().unwrap().joined);
    assert!(rooms.iter().all(|r| *r.id != *welcome));
    assert!(rooms.iter().any(|r| *r.id == *old) && rooms.iter().any(|r| *r.id == *general));
}

#[test]
fn removing_a_forum_removes_its_posts() {
    let mut directory = snapshot(&thread_fixture(true, true, true), "41");
    directory.remove("105");
    let rooms = directory.visible(now());
    assert!(
        rooms
            .iter()
            .all(|r| &*r.id != "105" && *r.id != *snow(1) && *r.id != *snow(2))
    );
    assert!(directory.forum("105", now()).is_none() && !directory.contains_channel(&snow(1)));
    assert!(rooms.iter().any(|r| *r.id == *snow(3)));
}

#[test]
fn rest_threads_parse_and_merge() {
    let data = json!({
        "id": "301", "guild_id": "10000", "parent_id": "105", "name": "Parsed", "type": 11, "owner_id": "45",
        "message_count": 3, "member_count": 2, "applied_tags": ["9001"], "last_message_id": "7000",
        "thread_metadata": {"archived": true, "locked": false, "auto_archive_duration": 4320,
            "archive_timestamp": "2026-12-03T00:00:00Z"},
        "member": {"id": "301", "user_id": "41"}
    });
    let parsed = parse_thread(&data, "", None).unwrap();
    let info = parsed.thread.clone().unwrap();
    assert!(info.archived && !info.locked && info.joined);
    assert_eq!((info.message_count, info.member_count), (3, 2));
    assert!(!parsed.access.send && parsed.access.history && !parsed.access.join);
    assert_eq!(&*parsed.topic, "Thread");

    let mut directory = snapshot(&thread_fixture(true, true, true), "41");
    directory.put_thread(&parsed);
    let room = channel(&directory.visible(now()), "301").clone();
    assert_eq!(room.category.as_deref(), Some("help"));
    assert!(!room.access.send);
    assert_eq!(room.thread.unwrap(), info);

    let member = parse_thread_member(
        &json!({"id": "301", "user_id": "41", "join_timestamp": "2026-12-03T00:00:00Z", "flags": 2}),
    );
    assert!(&*member.thread_id == "301" && member.flags == 2 && member.joined_at.is_some());
}

#[test]
fn snowflakes_and_archive_labels() {
    assert_eq!(
        created_at(&snow(24)),
        Some(thread_base() + chrono::Duration::hours(24))
    );
    assert!(created_at("").is_none() && created_at("abc").is_none() && created_at("0").is_none());
    assert_eq!(
        ARCHIVE_DURATIONS.map(archive_label),
        ["1 hour", "1 day", "3 days", "1 week"]
    );
    assert!(valid_archive(1440) && !valid_archive(120));
}

#[test]
fn forum_search_tags_and_sorting() {
    let directory = snapshot(&thread_fixture(true, true, true), "41");
    let forum = directory.forum("105", now()).unwrap();
    let posts = directory.threads_for("105", now());
    let titles = |filter: &ForumFilter| -> Vec<String> {
        forum_posts(&posts, Some(&forum), filter, |post| PostContext {
            author: if &*post.name == "Old post" {
                "Mika"
            } else {
                "Oliver"
            },
            preview: if &*post.name == "Old post" {
                "how to mix"
            } else {
                ""
            },
            loaded_messages: 0,
        })
        .iter()
        .map(|p| p.name.to_string())
        .collect()
    };
    let filter = |query: &str, tag: Option<&str>, sort| ForumFilter {
        query: query.into(),
        tag: tag.map(Into::into),
        sort,
    };
    let latest = ForumSort::Latest;
    assert_eq!(
        titles(&ForumFilter::default()),
        ["Welcome post", "Old post"]
    );
    assert_eq!(
        titles(&filter("  WELCOME ", None, latest)),
        ["Welcome post"]
    );
    assert_eq!(titles(&filter("mika", None, latest)), ["Old post"]);
    assert_eq!(titles(&filter("guide", None, latest)), ["Old post"]);
    assert_eq!(titles(&filter("to mix", None, latest)), ["Old post"]);
    let none = filter("zzz", None, latest);
    assert!(titles(&none).is_empty());
    assert_eq!(none.empty_message(), "No posts match your search.");
    assert_eq!(titles(&filter("", Some("9001"), latest)), ["Welcome post"]);
    assert_eq!(titles(&filter("", Some("9002"), latest)), ["Old post"]);
    assert_eq!(
        titles(&filter("", None, ForumSort::Active)),
        ["Old post", "Welcome post"]
    );
    let info = posts[0].thread.as_ref().unwrap();
    assert_eq!(reply_count(info, 0), 4);
    assert_eq!(reply_count(info, 9), 8);
    assert_eq!(
        (reply_label(1), reply_label(2)),
        ("1 reply".into(), "2 replies".into())
    );
}
