//! Member roster checks: list identity, sparse ops, threads and the
//! subscription state around failed and late sends.

mod common;

use aaacord_directory::roster::*;
use aaacord_directory::{GuildDirectory, PresenceStore, Status, UserCache};
use aaacord_types::{Id, MemberSubscription};
use common::*;
use serde_json::{Value, json};
use std::time::{Duration, Instant};

fn row(id: &str) -> Value {
    json!({"member": {"user": {"id": id, "username": format!("Person {id}")}}})
}

fn reader(directory: &mut GuildDirectory) -> impl FnMut(&Value) -> Option<Id> + '_ {
    let users = UserCache::default();
    move |member| directory.member(member, &users)
}

fn member_id(roster: &MemberRoster, index: usize) -> &str {
    roster.items().get(&index).map_or("", |e| e.id())
}

fn update(id: &str, ops: Value) -> Value {
    json!({"guild_id": "10000", "id": id, "member_count": 200_000, "online_count": 321,
        "groups": [{"id": "online", "count": 321}], "ops": ops})
}

#[test]
fn list_identity_is_unsigned_murmur3_of_view_overwrites() {
    assert_eq!(list_id(["foo"]), "4138058784");
    assert_eq!(list_id(Vec::<&str>::new()), "0");
    let directory = snapshot(&guild_fixture("41", false, false), "41");
    assert_eq!(directory.member_list_id("104").as_deref(), Some("everyone"));
    assert_eq!(
        directory.member_list_id("102"),
        Some(list_id(["deny:10000", "allow:22", "deny:23"]))
    );
    assert_eq!(directory.member_list_id("201").as_deref(), Some("201"));
    assert_eq!(directory.member_list_id("999"), None);
    let unknown = GuildDirectory::new("1", "41");
    assert_eq!(unknown.member_list_id("10"), None);
}

#[test]
fn sparse_ops_keep_positions() {
    let mut directory = snapshot(&guild_fixture("41", false, false), "41");
    let mut roster = MemberRoster::new("10000", "104", false, Some("everyone".into()));
    let mut apply = |roster: &mut MemberRoster, ops: Value| {
        roster.apply(&update("everyone", ops), &mut reader(&mut directory))
    };
    assert!(
        !apply(&mut roster, json!([{"op": "DELETE", "index": 0}])),
        "no deltas before SYNC"
    );
    assert!(apply(
        &mut roster,
        json!([
            {"op": "SYNC", "range": [0, 99], "items": [{"group": {"id": "online", "count": 321}}, row("49"), row("51")]},
            {"op": "SYNC", "range": [300, 399], "items": [row("320")]}
        ])
    ));
    assert_eq!(
        (roster.len(), roster.total()),
        (322, 200_000),
        "offline rows stay hidden"
    );
    assert_eq!(member_id(&roster, 300), "320");
    assert!(apply(
        &mut roster,
        json!([{"op": "INSERT", "index": 2, "item": row("50")}])
    ));
    assert_eq!(
        (member_id(&roster, 3), member_id(&roster, 301)),
        ("51", "320")
    );
    assert!(apply(
        &mut roster,
        json!([{"op": "DELETE", "index": 1}, {"op": "UPDATE", "index": 2, "item": row("52")}])
    ));
    assert_eq!(
        (
            member_id(&roster, 1),
            member_id(&roster, 2),
            member_id(&roster, 300)
        ),
        ("50", "52", "320")
    );
    assert!(roster.contains("52") && !roster.contains("51") && !roster.contains("49"));
    assert!(apply(
        &mut roster,
        json!([{"op": "INVALIDATE", "range": [1, 99]}])
    ));
    assert_eq!(roster.items().len(), 2);
    assert_eq!(member_id(&roster, 300), "320", "invalidation never splices");
    // Malformed ranges and indexes are ignored.
    assert!(apply(
        &mut roster,
        json!([
            {"op": "INVALIDATE", "range": [5, 1]},
            {"op": "INVALIDATE", "range": [-1, 500]},
            {"op": "INVALIDATE", "range": [0]},
            {"op": "DELETE", "index": -1},
            {"op": "DELETE", "index": 10_000_001}
        ])
    ));
    assert_eq!(roster.items().len(), 2);
    assert!(!roster.apply(&json!({"guild_id": "10000", "id": "other"}), &mut |_| None));
    assert!(!roster.apply(&json!({"guild_id": "9", "id": "everyone"}), &mut |_| None));

    assert!(roster.use_for("10000", "105", false, Some("everyone")));
    assert_eq!(&**roster.channel(), "105");
    assert!(!roster.use_for("10000", "102", false, Some("123")));
    assert!(!roster.use_for("9999", "103", false, Some("everyone")));
    assert!(!roster.use_for("10000", "105", true, Some("everyone")));

    let range = MemberSubscription {
        guild: "10000".into(),
        channel: "104".into(),
        thread: false,
        first_page: 0,
        last_page: 0,
    };
    roster.keep_pages(&[Some(&range)]);
    assert_eq!(
        roster.items().len(),
        1,
        "ranges outside the viewport are released"
    );
    assert!(matches!(roster.items()[&0], RosterEntry::Heading { .. }));
}

#[test]
fn window_draws_holes_headings_and_removed_members() {
    let mut directory = snapshot(&guild_fixture("41", false, false), "41");
    let mut roster = MemberRoster::new("10000", "104", false, Some("everyone".into()));
    assert!(roster.apply(
        &json!({"guild_id": "10000", "id": "everyone", "member_count": 9, "online_count": 3,
            "groups": [{"id": "22", "count": 3}, {"id": "offline", "count": 2}],
            "ops": [{"op": "SYNC", "range": [0, 99], "items":
                [{"group": {"id": "22", "count": 1}}, row("45"), row("46"), row("45")]}]}),
        &mut reader(&mut directory)
    ));
    assert_eq!(roster.len(), 7, "headings plus group counts");
    assert!(roster.is_offline_index(6) && !roster.is_offline_index(1));
    roster.remove_member("46");
    let (rows, waiting) = roster.window(0, 7, 0);
    assert!(waiting);
    assert_eq!(
        rows,
        vec![
            RosterRow::Heading {
                id: "22".into(),
                count: 3
            },
            RosterRow::Member {
                id: "45".into(),
                offline: false
            },
            RosterRow::Space(1),
            RosterRow::Loading,
            RosterRow::Space(2),
        ]
    );
    assert_eq!(heading_label("22", directory.role("22")), "Staff");
    assert_eq!(heading_label("offline", None), "Offline");
    assert_eq!(heading_label("77", None), "Members");
}

#[test]
fn thread_rosters_keep_payload_order() {
    let mut directory = snapshot(&guild_fixture("41", false, false), "41");
    let mut thread = MemberRoster::new("10000", "201", true, Some("201".into()));
    let joins = json!({"guild_id": "10000", "id": "201", "removed_member_ids": ["51"], "added_members": [row("50")]});
    assert!(!thread.apply_thread("THREAD_MEMBERS_UPDATE", &joins, &mut reader(&mut directory)));
    assert!(thread.apply_thread(
        "THREAD_MEMBER_LIST_UPDATE",
        &json!({"guild_id": "10000", "thread_id": "201", "members": [row("49"), row("51")]}),
        &mut reader(&mut directory)
    ));
    assert_eq!(
        (thread.len(), member_id(&thread, 0), member_id(&thread, 1)),
        (2, "49", "51")
    );
    assert!(thread.apply_thread("THREAD_MEMBERS_UPDATE", &joins, &mut reader(&mut directory)));
    assert!(thread.contains("50") && !thread.contains("51"));
    assert_eq!((member_id(&thread, 0), member_id(&thread, 1)), ("49", "50"));
    assert!(thread.apply_thread(
        "THREAD_MEMBERS_UPDATE",
        &json!({"guild_id": "10000", "id": "201", "added_members": [{"user_id": "45", "member": {"nick": "Fox"}}]}),
        &mut reader(&mut directory)
    ));
    assert!(thread.contains("45"));
    assert_eq!(&**directory.find_member("45").unwrap().display(), "Fox");
}

#[test]
fn thread_rosters_also_accept_guild_list_updates_for_their_list() {
    let mut directory = snapshot(
        &json!({
            "id": "10000", "roles": [{"id": "10000", "name": "@everyone", "permissions": "1024"}],
            "members": [{"user": {"id": "41", "username": "self"}, "roles": []}],
            "channels": [{"id": "106", "name": "announcements", "type": 5},
                {"id": "107", "name": "Patch notes", "type": 10, "parent_id": "106"}]
        }),
        "41",
    );
    assert_eq!(directory.member_list_id("107").as_deref(), Some("everyone"));
    let sync = |id: &str| {
        json!({"guild_id": "10000", "id": id, "member_count": 2, "online_count": 2,
        "groups": [{"id": "online", "count": 2}],
        "ops": [{"op": "SYNC", "range": [0, 99], "items": [{"group": {"id": "online", "count": 2}}, row("45")]}]})
    };
    for (expected, sent) in [
        ("everyone", "everyone"),
        ("201", "201"),
        ("everyone", "107"),
    ] {
        let mut roster = MemberRoster::new("10000", "107", true, Some(expected.into()));
        assert!(
            roster.apply(&sync(sent), &mut reader(&mut directory)),
            "{expected} {sent}"
        );
        assert!(roster.contains("45") && roster.len() == 3);
    }
}

#[test]
fn payloads_clear_the_guild_left_behind() {
    let sub = |guild: &str, channel: &str, thread, first_page, last_page| MemberSubscription {
        guild: guild.into(),
        channel: channel.into(),
        thread,
        first_page,
        last_page,
    };
    let payload = subscription_payload(
        Some(&sub("G1", "A", false, 0, 0)),
        Some(&sub("G2", "B", false, 3, 4)),
    );
    assert_eq!(payload["op"], 37);
    let subscriptions = &payload["d"]["subscriptions"];
    assert_eq!(
        subscriptions["G1"],
        json!({"typing": false, "activities": false, "threads": false,
        "channels": {}, "thread_member_lists": []})
    );
    assert_eq!(
        subscriptions["G2"],
        json!({"typing": true, "activities": true, "threads": true,
        "channels": {"B": [[0, 99], [300, 399], [400, 499]]}, "thread_member_lists": []})
    );
    let thread = subscription_payload(
        Some(&sub("G1", "A", false, 0, 0)),
        Some(&sub("G1", "T", true, 0, 0)),
    );
    assert_eq!(thread["d"]["subscriptions"]["G1"]["channels"], json!({}));
    assert_eq!(
        thread["d"]["subscriptions"]["G1"]["thread_member_lists"],
        json!(["T"])
    );
    assert_eq!(visible_rows(100.0 * 42.0, 420.0, 42.0, 1000), (100, 111));
    assert_eq!(visible_rows(1e9, 0.0, 42.0, 5), (0, 5));
}

/// A panel over one guild, driven the way the UI drives it.
struct Pane {
    panel: MemberPanel,
    directory: GuildDirectory,
    presence: PresenceStore,
    now: Instant,
}

impl Pane {
    fn new() -> Self {
        Self {
            panel: MemberPanel::new(),
            directory: snapshot(
                &json!({
                    "id": "10100", "owner_id": "99",
                    "roles": [{"id": "10100", "permissions": "68608", "name": "@everyone"},
                        {"id": "22", "name": "Moderators", "hoist": true, "permissions": "0"}],
                    "members": [{"user_id": "44", "roles": ["22"]}],
                    "channels": [{"id": "111", "type": 0, "name": "lobby"},
                        {"id": "115", "type": 0, "name": "public"},
                        {"id": "112", "type": 0, "name": "staff", "permission_overwrites":
                            [rule("10100", 0, 0, 1024), rule("22", 0, 1024, 0)]},
                        {"id": "113", "type": 11, "name": "lobby thread", "parent_id": "111"}]
                }),
                "44",
            ),
            presence: PresenceStore::default(),
            now: Instant::now(),
        }
    }

    /// Show a room scrolled to `first`, and return the schedule.
    fn show(&mut self, room: &str, first: usize) -> (bool, Schedule) {
        self.now += Duration::from_secs(1);
        let list = self.directory.member_list_id(room);
        self.panel.show(
            "10100",
            room,
            self.directory.is_thread(room),
            list.as_deref(),
            self.directory.instance(),
            first,
            first + 10,
            self.now,
        )
    }

    fn send(&mut self) -> SendTicket {
        self.panel.begin_send(self.now).expect("a send is due")
    }

    fn event(&mut self, kind: &str, data: Value) -> Option<RosterChange> {
        let users = UserCache::default();
        self.panel
            .apply(kind, &data, &mut self.directory, &users, &mut self.presence)
    }

    fn sync(&mut self, list: &str, start: u32, names: &[&str]) -> Option<RosterChange> {
        let items: Vec<Value> = names.iter().map(|n| row(n)).collect();
        self.event(
            "GUILD_MEMBER_LIST_UPDATE",
            json!({
                "guild_id": "10100", "id": list, "member_count": 1000, "online_count": 1000,
                "groups": [{"id": "22", "count": 1000}],
                "ops": [{"op": "SYNC", "range": [start, start + 99], "items": items}]
            }),
        )
    }

    fn has(&self, user: &str) -> bool {
        self.panel.roster().is_some_and(|r| r.contains(user))
    }

    /// Lobby with pages one and two synced and acknowledged.
    fn two_pages() -> Self {
        let mut pane = Self::new();
        pane.show("111", 0);
        let ticket = pane.send();
        assert!(pane.panel.complete(ticket, true).is_none());
        pane.sync("everyone", 0, &["1", "2"]);
        pane.show("111", 100);
        let ticket = pane.send();
        pane.panel.complete(ticket, true);
        pane.sync("everyone", 100, &["200"]);
        assert!(pane.has("1") && pane.has("200"));
        pane
    }
}

fn ranges(ticket: &SendTicket, channel: &str) -> Vec<u64> {
    ticket.payload["d"]["subscriptions"]["10100"]["channels"][channel]
        .as_array()
        .map(|rows| rows.iter().filter_map(|r| r[0].as_u64()).collect())
        .unwrap_or_default()
}

#[test]
fn first_show_subscribes_the_first_hundred_after_a_pause() {
    let mut pane = Pane::new();
    let (reset, schedule) = pane.show("111", 0);
    assert!(reset);
    assert_eq!(schedule, Schedule::After(Duration::from_millis(80)));
    let ticket = pane.send();
    assert_eq!(ranges(&ticket, "111"), [0]);
    assert!(
        pane.panel.begin_send(pane.now).is_none(),
        "nothing new to send"
    );
    pane.panel.complete(ticket, true);
    assert_eq!(pane.panel.acknowledged(), pane.panel.subscribed());
    // Sends are spaced out: an immediate switch waits for the cooldown.
    let list = pane.directory.member_list_id("112");
    let (_, schedule) = pane.panel.show(
        "10100",
        "112",
        false,
        list.as_deref(),
        pane.directory.instance(),
        0,
        10,
        pane.now,
    );
    assert_eq!(schedule, Schedule::After(Duration::from_millis(750)));
}

#[test]
fn channels_sharing_a_list_keep_rows_and_restricted_ones_do_not() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    let ticket = pane.send();
    pane.panel.complete(ticket, true);
    assert_eq!(
        pane.sync("everyone", 0, &["49"]),
        Some(RosterChange { visible: true })
    );

    let (reset, _) = pane.show("115", 0);
    assert!(reset && pane.has("49"), "same list, no second SYNC");
    let ticket = pane.send();
    assert_eq!(ranges(&ticket, "115"), [0]);
    pane.panel.complete(ticket, true);
    let delta = json!({"guild_id": "10100", "id": "everyone",
        "ops": [{"op": "UPDATE", "index": 0, "item": {"member": {"user_id": "50"}}}]});
    assert!(pane.event("GUILD_MEMBER_LIST_UPDATE", delta).is_some());
    assert!(pane.has("50"));

    pane.show("111", 0);
    assert!(pane.has("50"), "shared list survives a quick tab change");
    let ticket = pane.send();
    pane.panel.complete(ticket, true);

    let restricted = pane.directory.member_list_id("112").unwrap();
    pane.show("112", 0);
    assert!(!pane.has("50"));
    // The old list still updates its own rows until the switch goes out, unseen.
    assert_eq!(
        pane.sync("everyone", 0, &["60"]),
        Some(RosterChange { visible: false })
    );
    assert!(!pane.has("60"));
    let ticket = pane.send();
    assert_eq!(ranges(&ticket, "112"), [0]);
    pane.panel.complete(ticket, true);
    assert_eq!(
        pane.sync("everyone", 0, &["61"]),
        None,
        "late list from the previous room"
    );
    assert!(pane.sync(&restricted, 0, &["70"]).is_some());
    assert!(pane.has("70") && !pane.has("61"));
}

#[test]
fn distant_scrolls_request_bounded_ranges() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    let ticket = pane.send();
    pane.panel.complete(ticket, true);
    pane.sync("everyone", 0, &["1"]);
    assert!(pane.panel.needs_scroll_update(345, 357));
    pane.show("111", 345);
    let ticket = pane.send();
    assert_eq!(ranges(&ticket, "111"), [0, 300]);
    let (first, last) = pane.panel.built_rows();
    assert!(last - first < 75);
    assert!(!pane.panel.needs_scroll_update(346, 356));
}

#[test]
fn a_failed_send_keeps_the_acknowledged_pages() {
    let mut pane = Pane::two_pages();
    let acknowledged = pane.panel.acknowledged().cloned();
    pane.show("111", 0);
    let ticket = pane.send();
    assert_eq!(
        pane.panel.acknowledged(),
        acknowledged.as_ref(),
        "not yet acknowledged"
    );
    // An update arriving while the send is in flight must not evict page two.
    pane.event(
        "GUILD_MEMBER_LIST_UPDATE",
        json!({"guild_id": "10100", "id": "everyone",
        "ops": [{"op": "UPDATE", "index": 0, "item": {"member": {"user_id": "3"}}}]}),
    );
    assert!(pane.panel.complete(ticket, false).is_none());
    assert_eq!(pane.panel.subscribed(), acknowledged.as_ref());
    assert!(pane.panel.failed() && pane.has("200") && pane.has("3"));

    // A retry releases the range first, then renews it.
    let schedule = pane.panel.retry(pane.now);
    assert!(matches!(schedule, Schedule::After(_)));
    let release = pane.send();
    assert!(ranges(&release, "111").is_empty());
    let renew = pane
        .panel
        .complete(release, true)
        .expect("renewal follows the release");
    assert_eq!(ranges(&renew, "111"), [0]);
    pane.panel.complete(renew, true);
    assert!(!pane.panel.failed());
    assert!(
        !pane.has("200"),
        "a successful replacement evicts stale pages"
    );
}

#[test]
fn overlapping_failures_restore_the_acknowledged_range() {
    let mut pane = Pane::two_pages();
    let acknowledged = pane.panel.acknowledged().cloned();
    pane.show("111", 0);
    let first = pane.send();
    pane.show("111", 100);
    let second = pane.send();
    pane.panel.complete(first, false);
    pane.panel.complete(second, false);
    assert_eq!(pane.panel.subscribed(), acknowledged.as_ref());
    assert_eq!(pane.panel.requested(), acknowledged.as_ref());
    assert!(pane.panel.failed() && pane.has("200"));
}

#[test]
fn a_pending_restart_survives_scrolling() {
    let mut pane = Pane::two_pages();
    pane.panel.retry(pane.now);
    pane.show("111", 200);
    let release = pane.send();
    assert!(ranges(&release, "111").is_empty());
    let renew = pane.panel.complete(release, true).unwrap();
    assert!(ranges(&renew, "111").contains(&200));
}

#[test]
fn late_completions_never_resurrect_an_earlier_guild() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    let ticket = pane.send();
    pane.panel.complete(ticket, true);
    let other = snapshot(
        &json!({"id": "10200", "channels": [{"id": "121", "type": 0, "name": "workshop"}]}),
        "44",
    );
    pane.panel.show(
        "10200",
        "121",
        false,
        Some("everyone"),
        other.instance(),
        0,
        10,
        pane.now,
    );
    let annex = pane.send();
    assert_eq!(
        annex.payload["d"]["subscriptions"]["10100"]["typing"],
        false
    );
    pane.show("111", 0);
    let studio = pane.send();
    assert_eq!(
        studio.payload["d"]["subscriptions"]["10200"]["typing"],
        false
    );
    pane.panel.complete(studio, true);
    pane.panel.complete(annex, true);
    assert_eq!(
        &*pane.panel.acknowledged().unwrap().guild,
        "10100",
        "older completion ignored"
    );
    assert!(pane.sync("everyone", 0, &["45"]).is_some());
    let stale = json!({"guild_id": "10200", "id": "everyone",
        "ops": [{"op": "SYNC", "range": [0, 99], "items": [row("72")]}]});
    assert!(pane.event("GUILD_MEMBER_LIST_UPDATE", stale).is_none());
    assert!(pane.has("45") && !pane.has("72"));
}

#[test]
fn threads_use_their_member_list_and_release_channel_ranges() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    let ticket = pane.send();
    pane.panel.complete(ticket, true);
    pane.show("113", 0);
    let ticket = pane.send();
    let sub = &ticket.payload["d"]["subscriptions"]["10100"];
    assert_eq!(
        (&sub["channels"], &sub["thread_member_lists"]),
        (&json!({}), &json!(["113"]))
    );
    pane.panel.complete(ticket, true);
    let list = json!({"guild_id": "10100", "thread_id": "113", "members": [row("45"), row("72")]});
    assert!(pane.event("THREAD_MEMBER_LIST_UPDATE", list).is_some());
    assert!(pane.has("45") && pane.has("72"));
    assert!(pane.sync("everyone", 0, &["49"]).is_none());
    pane.panel.remove_member("10100", "72");
    assert!(!pane.has("72"));
    pane.show("111", 0);
    let back = pane.send();
    assert_eq!(
        back.payload["d"]["subscriptions"]["10100"]["thread_member_lists"],
        json!([])
    );
    assert_eq!(ranges(&back, "111"), [0]);
}

#[test]
fn hiding_releases_and_reopening_keeps_the_roster() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    let ticket = pane.send();
    pane.panel.complete(ticket, true);
    pane.sync("everyone", 0, &["49"]);
    assert!(matches!(pane.panel.hide(pane.now), Schedule::After(_)));
    let (_, schedule) = pane.show("111", 0);
    assert_eq!(
        schedule,
        Schedule::Cancel,
        "reopened before the release went out"
    );
    assert!(pane.has("49"));
    pane.panel.hide(pane.now);
    let release = pane.send();
    assert_eq!(
        release.payload["d"]["subscriptions"]["10100"]["channels"],
        json!({})
    );
}

#[test]
fn permission_changes_on_the_open_room_reset_the_list() {
    let mut pane = Pane::new();
    let restricted = pane.directory.member_list_id("112").unwrap();
    pane.show("112", 0);
    let ticket = pane.send();
    pane.panel.complete(ticket, true);
    pane.sync(&restricted, 0, &["49"]);
    pane.directory
        .put(&json!({"id": "112", "permission_overwrites": []}));
    let (reset, _) = pane.show("112", 0);
    assert!(reset && !pane.has("49"));
    let release = pane.send();
    assert!(ranges(&release, "112").is_empty());
    let renew = pane.panel.complete(release, true).unwrap();
    assert_eq!(ranges(&renew, "112"), [0]);
}

#[test]
fn a_rebuilt_directory_and_a_lost_gateway_discard_the_roster() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    let ticket = pane.send();
    pane.panel.complete(ticket, true);
    pane.sync("everyone", 0, &["49"]);
    pane.directory = Pane::new().directory;
    let (reset, _) = pane.show("111", 0);
    assert!(reset && !pane.has("49"));
    let pending = pane.send();
    pane.panel.pause();
    assert!(pane.panel.roster().is_none() && pane.panel.requested().is_none());
    assert!(pane.panel.complete(pending, true).is_none());
    assert!(pane.panel.acknowledged().is_none() && pane.panel.subscribed().is_none());
}

#[test]
fn missing_rows_time_out_into_a_retry() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    assert!(!pane.panel.should_time_out(true), "not sent yet");
    let ticket = pane.send();
    assert!(pane.panel.should_time_out(true));
    pane.panel.complete(ticket, true);
    pane.panel.timed_out();
    assert!(pane.panel.failed() && !pane.panel.should_time_out(true));
    pane.sync("everyone", 0, &["49"]);
    assert!(!pane.panel.failed());
}

#[test]
fn member_list_presences_reach_the_store() {
    let mut pane = Pane::new();
    pane.show("111", 0);
    pane.send();
    pane.event(
        "GUILD_MEMBER_LIST_UPDATE",
        json!({"guild_id": "10100", "id": "everyone",
        "ops": [{"op": "SYNC", "range": [0, 99], "items": [{"member": {
            "user": {"id": "49", "username": "Maple"},
            "presence": {"status": "idle", "activities": [{"type": 4, "state": "In the studio"}]}
        }}]}]}),
    );
    assert_eq!(pane.presence.status("49"), Status::Idle);
    assert_eq!(pane.presence.get("49").unwrap().summary(), "In the studio");
}

#[test]
fn local_member_groups_use_hoisted_roles_then_online_and_offline() {
    let directory = snapshot(&guild_fixture("41", false, false), "41");
    let groups = group_members(
        "10000",
        directory.members(),
        directory.roles(),
        |id| {
            if id == "41" {
                Status::Online
            } else {
                Status::Offline
            }
        },
        true,
    );
    let titles: Vec<&str> = groups.iter().map(|g| &*g.title).collect();
    assert_eq!(titles, ["Staff", "Offline"]);
    assert!(groups[1].offline && &*groups[1].members[0].id == "45");
    let everyone_online = group_members(
        "10000",
        directory.members(),
        directory.roles(),
        |_| Status::Online,
        false,
    );
    assert_eq!(
        everyone_online
            .iter()
            .map(|g| &*g.title)
            .collect::<Vec<_>>(),
        ["Staff", "Members"]
    );
}
