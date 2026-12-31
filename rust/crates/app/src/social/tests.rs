use super::*;
use crate::{
    social::model::demo,
    theme::{self, Palette},
};
use aaacord_directory::presence::{Activity, Status};
use aaacord_types::{RelationshipKind, UserStatus};
use gpui::TestAppContext;
use std::{cell::RefCell, rc::Rc};

#[test]
fn friends_filtering_sorting_and_pending_badge() {
    let model = demo::friends();
    assert_eq!(model.pending_count(), 2);

    let online: Vec<_> = model
        .online("")
        .into_iter()
        .map(|e| e.name.as_ref())
        .collect();
    // Online (Rowan, Tess) -> Idle (nico) -> DND (Mika); Casey is offline.
    assert_eq!(online, vec!["Rowan", "Tess", "nico", "Mika"]);

    let all: Vec<_> = model
        .all_friends("")
        .into_iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(all, vec!["Rowan", "Tess", "nico", "Mika", "Casey"]);

    let filtered: Vec<_> = model
        .online("shader")
        .into_iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(filtered, vec!["Tess"]);

    let incoming: Vec<_> = model
        .incoming("")
        .into_iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(incoming, vec!["Ari", "Jules"]);

    let incoming_note: Vec<_> = model
        .incoming("studio")
        .into_iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(incoming_note, vec!["Jules"]);

    let outgoing: Vec<_> = model
        .outgoing("")
        .into_iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(outgoing, vec!["Sam"]);

    let blocked: Vec<_> = model
        .blocked("")
        .into_iter()
        .map(|e| e.name.as_ref())
        .collect();
    assert_eq!(blocked, vec!["Vex"]);
}

#[test]
fn add_friend_username_validation_matches_plain_handles() {
    assert_eq!(validate_friend_username("  mika  "), Ok("mika".to_string()));
    assert_eq!(
        validate_friend_username("name#1234"),
        Ok("name#1234".to_string())
    );
    assert_eq!(
        validate_friend_username("   "),
        Err("Enter a Discord username.")
    );
    assert_eq!(
        validate_friend_username(""),
        Err("Enter a Discord username.")
    );
    let too_long = "a".repeat(model::MAX_FRIEND_USERNAME + 1);
    assert_eq!(
        validate_friend_username(&too_long),
        Err("Username is too long.")
    );
    assert_eq!(
        validate_friend_username("bad\nname"),
        Err("Enter a valid Discord username.")
    );
}

#[test]
fn custom_status_normalization_and_limits() {
    assert_eq!(
        normalize_custom_status(" ✨ ", " Building "),
        Ok(("✨".to_string(), "Building".to_string()))
    );
    assert_eq!(
        normalize_custom_status("", "  "),
        Ok((String::new(), String::new()))
    );
    let long = "x".repeat(model::MAX_CUSTOM_STATUS + 1);
    assert!(normalize_custom_status("", &long).is_err());
    assert!(normalize_custom_status("", "bad\x07text").is_err());
}

#[test]
fn notifications_spoiler_safety_and_filtering() {
    let model = demo::notifications();
    assert_eq!(model.list(NotificationsTab::ForYou, "").len(), 3);
    assert_eq!(model.list(NotificationsTab::Broad, "").len(), 2);
    assert_eq!(model.list(NotificationsTab::Broad, "batcher").len(), 1);
    assert_eq!(model.list(NotificationsTab::Bookmarks, "palette").len(), 1);

    let spoiler = model
        .activity
        .iter()
        .find(|m| m.text.contains("||"))
        .expect("spoiler item");
    assert_eq!(
        spoiler.preview(),
        "Contains a spoiler   ·   Jump to reveal in chat"
    );

    // Only favorite servers. Direct messages belong to none and stay.
    let mut chosen = model.clone();
    chosen.favorites_only = true;
    let shown = chosen.list(NotificationsTab::ForYou, "");
    assert_eq!(shown.len(), 1);
    assert_eq!(shown[0].kind, NotificationKind::Direct);
    assert!(chosen.list(NotificationsTab::Broad, "").is_empty());
    chosen.favorite_servers = ["studio".into()].into();
    assert_eq!(chosen.list(NotificationsTab::ForYou, "").len(), 3);
    let shown = chosen.list(NotificationsTab::Broad, "");
    assert_eq!(shown.len(), 1);
    assert_eq!(&*shown[0].guild, "studio");

    let unloaded = NotificationEntry {
        room: "99".into(),
        guild: "".into(),
        message: "123".into(),
        group: "".into(),
        room_label: "".into(),
        author: "".into(),
        text: "".into(),
        at: None,
        kind: NotificationKind::Bookmark,
        loaded: false,
        face: None,
    };
    assert_eq!(unloaded.title(), "Unloaded channel");
    assert_eq!(unloaded.preview(), "Message 123   ·   Jump to load");
}

#[test]
fn activity_clock_and_timing_edge_cases() {
    assert_eq!(clock(0), "0:00");
    assert_eq!(clock(-10), "0:00");
    assert_eq!(clock(i64::MIN), "0:00");
    assert_eq!(clock(53), "0:53");
    assert_eq!(clock(186), "3:06");
    assert_eq!(clock(5025), "1:23:45");

    let start = 1_700_000_000_000i64;
    let end = start + 186_000;
    let now = start + 53_000;
    let timing = activity_timing(Some(start), Some(end), now).expect("timing");
    assert_eq!(timing.elapsed, "0:53");
    assert_eq!(timing.total, "3:06");
    assert!((timing.progress - 53_000.0 / 186_000.0).abs() < 1e-6);

    assert_eq!(activity_timing(None, Some(end), now), None);
    assert_eq!(activity_timing(Some(-1), Some(end), now), None);

    let future = activity_timing(Some(start), Some(end), start - 10_000).expect("future");
    assert_eq!(future.elapsed, "0:00");
    assert_eq!(future.progress, 0.0);

    let finished = activity_timing(Some(start), Some(end), end + 10_000).expect("finished");
    assert_eq!(finished.elapsed, "3:06");
    assert_eq!(finished.progress, 1.0);

    let elapsed_only = activity_timing(Some(start), None, now).expect("elapsed");
    assert_eq!(elapsed_only.total, "");
    assert_eq!(elapsed_only.elapsed, "0:53");

    let activity = Activity {
        kind: 2,
        name: "Spotify".into(),
        details: "Song".into(),
        state: "Artist".into(),
        ..Activity::default()
    };
    assert_eq!(activity_header(&activity), "Listening to Spotify");
}

#[test]
fn profile_mutual_labels_and_role_sorting() {
    let mut profile = demo::profile();
    assert_eq!(
        profile.mutual_servers_label().as_deref(),
        Some("1 mutual server")
    );
    assert_eq!(
        profile.mutual_friends_label().as_deref(),
        Some("2 mutual friends")
    );

    profile.roles.push(ProfileRole {
        id: "ev".into(),
        name: "@everyone".into(),
        color: None,
        position: 99,
        unicode_emoji: "".into(),
    });
    for i in 0..15 {
        profile.roles.push(ProfileRole {
            id: format!("r{i}").into(),
            name: format!("Role {i:02}").into(),
            color: None,
            position: i,
            unicode_emoji: "".into(),
        });
    }
    let roles = profile.sorted_roles();
    assert_eq!(roles.len(), model::MAX_ROLES);
    assert_eq!(roles[0].name.as_ref(), "Role 14");
    assert!(roles.iter().all(|r| r.name.as_ref() != "@everyone"));

    assert_eq!(validate_quick_message("   "), None);
    assert_eq!(
        validate_quick_message("  hello mika  "),
        Some("hello mika".to_string())
    );
}

#[test]
fn flag_badges_are_readable_on_light_palettes() {
    let light = theme::Colors::new(Palette::Relay, true);
    let badges = flag_badges(576);
    assert_eq!(badges.len(), 2);
    for badge in badges {
        let color = theme::color(badge.color.expect("flag color"));
        let readable = theme::readable(color, light.panel, light.ink);
        assert!(theme::contrast(readable, light.panel) >= 4.5);
    }
}

#[gpui::test]
fn friends_view_emits_tab_and_add_friend_events(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Palette::Relay, false);
    });
    let events: Rc<RefCell<Vec<FriendsEvent>>> = Rc::default();
    let seen = events.clone();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let view = FriendsView::new(demo::friends(), window, cx);
        let entity = cx.entity();
        cx.subscribe(&entity, move |_, _, event: &FriendsEvent, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
        view
    });

    view.update_in(cx, |this, window, cx| {
        this.set_tab(FriendsTab::AddFriend, cx);
        this.set_add_username("   ", window, cx);
        this.submit_add_friend(window, cx);
        assert_eq!(
            this.model().notice.as_deref(),
            Some("Enter a Discord username.")
        );
        assert!(this.model().notice_error);

        this.set_add_username("  newfriend  ", window, cx);
        this.submit_add_friend(window, cx);
        assert!(this.model().notice.is_none());

        let mut signed_out = demo::friends();
        signed_out.signed_in = false;
        this.set_model(signed_out, cx);
        this.set_add_username("someone", window, cx);
        this.submit_add_friend(window, cx);
        assert_eq!(
            this.model().notice.as_deref(),
            Some("Sign in to add friends.")
        );
    });

    let recorded = events.borrow();
    assert_eq!(
        *recorded,
        vec![
            FriendsEvent::TabChanged(FriendsTab::AddFriend),
            FriendsEvent::AddFriend("newfriend".into()),
        ]
    );
}

#[gpui::test]
fn friends_model_offline_status_clears_activity(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Palette::Relay, false);
    });
    let rel = aaacord_types::Relationship {
        user: aaacord_types::User {
            id: "u1".into(),
            name: "Casey".into(),
            handle: "casey".into(),
            avatar: "".into(),
            banner: "".into(),
            bio: "".into(),
            pronouns: "".into(),
            accent: None,
            bot: false,
            flags: 0,
            tag: "".into(),
            tag_guild_id: "".into(),
            tag_badge: "".into(),
        },
        kind: RelationshipKind::Friend,
        nickname: "".into(),
        note: "".into(),
        spam: false,
        stranger: false,
        since: None,
    };
    let offline = FriendEntry::from_relationship(&rel, Status::Offline, "Playing something");
    assert_eq!(offline.activity.as_ref(), "");
    let online = FriendEntry::from_relationship(&rel, Status::Online, "Playing something");
    assert_eq!(online.activity.as_ref(), "Playing something");
}

#[gpui::test]
fn self_profile_status_submenu_and_custom_status_events(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Palette::Relay, false);
    });
    let events: Rc<RefCell<Vec<SelfProfileEvent>>> = Rc::default();
    let seen = events.clone();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let view = SelfProfileView::new(demo::self_profile(), window, cx);
        let entity = cx.entity();
        cx.subscribe(&entity, move |_, _, event: &SelfProfileEvent, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
        view
    });

    view.update_in(cx, |this, window, cx| {
        assert!(!this.status_menu_open());
        this.toggle_status_menu(cx);
        assert!(this.status_menu_open());
        this.choose_availability(UserStatus::DoNotDisturb, cx);
        assert!(!this.status_menu_open());
        assert_eq!(this.model().availability, UserStatus::DoNotDisturb);

        this.toggle_custom_editor(cx);
        assert!(this.custom_editor_open());
        assert!(!this.status_menu_open());
        this.choose_custom_emoji("☕", cx);
        this.set_custom_text("  Shipping M3  ", window, cx);
        this.save_custom_status(cx);
        assert!(!this.custom_editor_open());
        assert_eq!(this.model().custom_display(), "☕  Shipping M3");

        this.clear_custom_status(window, cx);
        assert_eq!(this.model().custom_display(), "");
    });

    let recorded = events.borrow();
    assert_eq!(
        *recorded,
        vec![
            SelfProfileEvent::SetAvailability(UserStatus::DoNotDisturb),
            SelfProfileEvent::SetCustomStatus {
                emoji: "☕".into(),
                text: "Shipping M3".into(),
            },
            SelfProfileEvent::ClearCustomStatus,
        ]
    );
}

#[gpui::test]
fn notifications_view_tab_and_filter_state(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Palette::Relay, false);
    });
    let events: Rc<RefCell<Vec<NotificationsEvent>>> = Rc::default();
    let seen = events.clone();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let view = NotificationsView::new(demo::notifications(), window, cx);
        let entity = cx.entity();
        cx.subscribe(&entity, move |_, _, event: &NotificationsEvent, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
        view
    });

    view.update_in(cx, |this, window, cx| {
        assert_eq!(this.tab(), NotificationsTab::ForYou);
        this.set_tab(NotificationsTab::Bookmarks, cx);
        this.set_search("palette", window, cx);
        assert_eq!(this.search_text(cx).as_ref(), "palette");
        assert_eq!(this.model().list(this.tab(), "palette").len(), 1);
    });

    assert_eq!(
        *events.borrow(),
        vec![NotificationsEvent::TabChanged(NotificationsTab::Bookmarks)]
    );
}

#[gpui::test]
fn profile_view_quick_message_events(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Palette::Relay, false);
    });
    let events: Rc<RefCell<Vec<ProfileEvent>>> = Rc::default();
    let seen = events.clone();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let view = ProfileView::new(demo::profile(), window, cx);
        let entity = cx.entity();
        cx.subscribe(&entity, move |_, _, event: &ProfileEvent, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
        view
    });

    view.update_in(cx, |this, window, cx| {
        this.set_draft("   ", window, cx);
        this.send_quick_message(window, cx);
        this.set_draft("  hi Mika!  ", window, cx);
        this.send_quick_message(window, cx);
    });

    assert_eq!(
        *events.borrow(),
        vec![ProfileEvent::SendMessage {
            user_id: "mika".into(),
            text: "hi Mika!".into(),
        }]
    );
}

#[test]
fn activity_state_line_and_own_activity_conversion() {
    use aaacord_types::activity::{OwnActivity, kind};

    let mut game = Activity {
        state: "In a match".into(),
        party_size: Some((2, 4)),
        ..Activity::default()
    };
    assert_eq!(model::activity_state_line(&game), "In a match (2 of 4)");
    game.state = "".into();
    assert_eq!(model::activity_state_line(&game), "2 of 4");
    game.party_size = None;
    assert_eq!(model::activity_state_line(&game), "");

    let spotify = OwnActivity {
        kind: kind::LISTENING,
        details: "Rain on the Roof".into(),
        state: "Lo-Fi Radio".into(),
        sync_id: "track-1".into(),
        ..OwnActivity::default()
    };
    let converted = model::activity_from_own(&spotify);
    assert_eq!(&*converted.name, "Spotify");
    assert_eq!(&*converted.details, "Rain on the Roof");
    assert_eq!(&*converted.state, "Lo-Fi Radio");
}

#[gpui::test]
fn profile_and_self_profile_activity_buttons_emit_events(cx: &mut TestAppContext) {
    use aaacord_types::activity::{flag, kind};

    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::init(cx);
        theme::install(cx, Palette::Relay, false);
    });

    // Other-user profile with joinable game + Spotify + custom buttons.
    let mut profile_model = demo::profile();
    profile_model.activities.push(Activity {
        kind: kind::LISTENING,
        name: "Spotify".into(),
        details: "Rain on the Roof".into(),
        party_id: "spotify:mika".into(),
        sync_id: "track-1".into(),
        flags: flag::SYNC,
        ..Activity::default()
    });
    let events: Rc<RefCell<Vec<ProfileEvent>>> = Rc::default();
    let seen = events.clone();
    let (view, cx) = cx.add_window_view(|window, cx| {
        let view = ProfileView::new(profile_model, window, cx);
        let entity = cx.entity();
        cx.subscribe(&entity, move |_, _, event: &ProfileEvent, _| {
            seen.borrow_mut().push(event.clone());
        })
        .detach();
        view
    });
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));

    // Real clicks on "Ask to join", first custom button, and "Listen along".
    let join_pos = cx
        .debug_bounds("profile-activity-0-join")
        .expect("Ask to join button")
        .center();
    cx.simulate_click(join_pos, gpui::Modifiers::default());
    let custom_pos = cx
        .debug_bounds("profile-activity-0-btn-0")
        .expect("custom activity button")
        .center();
    cx.simulate_click(custom_pos, gpui::Modifiers::default());
    let listen_pos = cx
        .debug_bounds("profile-activity-1-listen")
        .expect("Listen along button")
        .center();
    cx.simulate_click(listen_pos, gpui::Modifiers::default());
    cx.run_until_parked();

    assert_eq!(
        *events.borrow(),
        vec![
            ProfileEvent::AskToJoin {
                user_id: "mika".into(),
                app_id: "100000000000000001".into(),
            },
            ProfileEvent::OpenActivityButton {
                user_id: "mika".into(),
                app_id: "100000000000000001".into(),
                index: 0,
            },
            ProfileEvent::ListenAlong {
                user_id: "mika".into(),
            },
        ]
    );
    events.borrow_mut().clear();

    // Full party disables Ask to join; listening_to switches button to Stop.
    view.update_in(cx, |this, window, cx| {
        let mut full = this.model().clone();
        full.activities[0].party_size = Some((4, 4));
        full.listening_to = Some("mika".into());
        this.set_model(full, window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    let full_pos = cx
        .debug_bounds("profile-activity-0-join")
        .expect("Full button")
        .center();
    cx.simulate_click(full_pos, gpui::Modifiers::default());
    let stop_pos = cx
        .debug_bounds("profile-activity-1-listen")
        .expect("Stop button")
        .center();
    cx.simulate_click(stop_pos, gpui::Modifiers::default());
    cx.run_until_parked();
    assert_eq!(*events.borrow(), vec![ProfileEvent::StopListening]);
    events.borrow_mut().clear();

    // Bots show no action buttons.
    view.update_in(cx, |this, window, cx| {
        let mut bot = this.model().clone();
        bot.user.bot = true;
        this.set_model(bot, window, cx);
    });
    cx.update(|window, cx| window.draw(cx).clear(cx));
    assert!(cx.debug_bounds("profile-activity-0-join").is_none());

    // Self profile with listening_with renders cleanly and emits StopListening on click.
    let mut self_model = demo::self_profile();
    self_model.listening_with = Some("nico".into());
    let self_events: Rc<RefCell<Vec<SelfProfileEvent>>> = Rc::default();
    let self_seen = self_events.clone();
    let (_self_view, cx2) = cx.cx.add_window_view(|window, cx| {
        let view = SelfProfileView::new(self_model, window, cx);
        let entity = cx.entity();
        cx.subscribe(&entity, move |_, _, event: &SelfProfileEvent, _| {
            self_seen.borrow_mut().push(event.clone());
        })
        .detach();
        view
    });
    cx2.run_until_parked();
    cx2.update(|window, cx| window.draw(cx).clear(cx));
    let self_stop = cx2
        .debug_bounds("self-stop-listening")
        .expect("self Stop button")
        .center();
    cx2.simulate_click(self_stop, gpui::Modifiers::default());
    cx2.run_until_parked();
    assert_eq!(*self_events.borrow(), vec![SelfProfileEvent::StopListening]);
}
