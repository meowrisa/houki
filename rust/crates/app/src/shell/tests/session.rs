//! What a signed-in session shows: slash commands, GIFs, older messages, the order of
//! direct messages and the reader's own profile. All against the fake transport.

use super::*;
use serde_json::{Value, json};

const APP: &str = "900000000000000001";
const DM_OLD: &str = "700000000000000001";
const DM_NEW: &str = "700000000000000002";

fn dispatch(kind: &str, data: Value) -> String {
    json!({"op": 0, "s": 9, "t": kind, "d": data}).to_string()
}

fn message(id: &str, channel: &str, author: &str, text: &str) -> Value {
    json!({"id": id, "channel_id": channel, "content": text, "type": 0,
        "timestamp": "2026-12-29T10:00:00Z",
        "author": {"id": author, "username": "mika", "global_name": "Mika"}})
}

/// Signs in, with `change` applied to the `READY` data first.
pub(super) fn signed_in(
    http: Arc<FakeHttp>,
    change: impl FnOnce(&mut Value),
    cx: &mut TestAppContext,
) -> (
    Entity<Shell>,
    Entity<Store>,
    FakeSocketHandle,
    &mut VisualTestContext,
) {
    let (sockets, ws) = FakeSockets::pair();
    let (shell, store, _, cx) = open_live(http, sockets, cx);
    cx.update(|window, _| window.activate_window());
    store.update(cx, |s, cx| {
        s.live_connect(
            Secret::new("fake-token"),
            "Mika",
            Some(TEST_SELF_ID.into()),
            cx,
        )
        .expect("injected connect");
    });
    let mut ready: Value = serde_json::from_str(&synthetic_ready()).expect("ready");
    change(&mut ready["d"]);
    ws.send_json(synthetic_hello());
    ws.send_json(ready.to_string());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).is_some())
    });
    (shell, store, ws, cx)
}

/// The bodies posted to `interactions` so far.
fn interactions(http: &FakeHttp) -> Vec<Value> {
    http.requests()
        .iter()
        .filter(|r| r.method == Method::Post && r.url.ends_with("/interactions"))
        .map(|r| serde_json::from_slice(&r._body).expect("json"))
        .collect()
}

/// Presses and releases Enter.
fn enter(cx: &mut VisualTestContext) {
    press("enter", cx);
    cx.simulate_event(gpui::KeyUpEvent {
        keystroke: Keystroke::parse("enter").unwrap(),
    });
}

fn notice(store: &Entity<Store>, cx: &mut VisualTestContext) -> String {
    store.read_with(cx, |s, _| {
        let notice = s.live().last_notice.as_ref();
        notice.map(|(text, _)| text.clone()).unwrap_or_default()
    })
}

fn composer(
    shell: &Entity<Shell>,
    room: &str,
    cx: &mut VisualTestContext,
) -> Entity<crate::composer::Composer> {
    let composer = shell.read_with(cx, |s, _| {
        s.rooms
            .get(&Id::from(room))
            .expect("room views")
            .composer
            .clone()
    });
    cx.update(|window, cx| composer.update(cx, |c, cx| c.focus(window, cx)));
    cx.run_until_parked();
    composer
}

#[gpui::test]
fn slash_commands_load_run_autocomplete_and_answer_with_a_form(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        if req.url.contains("application-command-index") {
            let index = json!({
                "applications": [{"id": APP, "name": "PixelBot"}],
                "application_commands": [{
                    "id": "900000000000000010", "application_id": APP, "version": "77",
                    "name": "find", "description": "Find art", "options": [{
                        "type": 1, "name": "palette", "description": "By palette", "options": [
                            {"type": 3, "name": "name", "description": "", "required": true,
                             "autocomplete": true}]}]}]});
            (200, index.to_string())
        } else if req.url.contains("/messages") {
            (200, "[]".into())
        } else if req.url.ends_with("/interactions") {
            (204, String::new())
        } else {
            (200, "{}".into())
        }
    }));
    let (shell, store, ws, cx) = signed_in(http.clone(), |_| {}, cx);
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    let composer = composer(&shell, TEST_CHAN_GENERAL, cx);

    // The commands are asked for once the slash is typed, and then listed.
    cx.simulate_input("/fi");
    wait_until(&store, cx, |cx| {
        composer.read_with(cx, |c, _| c.slash_popup().is_some())
    });
    let asked = || {
        let index = format!("guilds/{TEST_GUILD_ID}/application-command-index");
        (http.requests().iter())
            .filter(|r| r.url.contains(&index))
            .count()
    };
    assert_eq!(asked(), 1);
    enter(cx);

    // The app is asked what fits once typing rests.
    cx.simulate_input("dus");
    assert!(interactions(&http).is_empty());
    cx.executor()
        .advance_clock(std::time::Duration::from_millis(400));
    wait_until(&store, cx, |_| interactions(&http).len() == 1);
    let ask = interactions(&http).remove(0);
    assert_eq!(ask["type"], 4);
    assert_eq!(
        ask["data"]["options"][0]["options"][0],
        json!({"name": "name", "type": 3, "value": "dus", "focused": true})
    );
    let answer = |nonce: &Value, value: &str| {
        dispatch(
            "APPLICATION_COMMAND_AUTOCOMPLETE_RESPONSE",
            json!({"nonce": nonce, "choices": [{"name": "Dusk 16", "value": value}]}),
        )
    };
    ws.send_json(answer(&json!("1"), "stale"));
    ws.send_json(answer(&ask["nonce"], "dusk-16"));
    wait_until(&store, cx, |cx| {
        composer.read_with(cx, |c, _| c.slash_popup().is_some())
    });
    enter(cx);
    enter(cx);
    assert_eq!(notice(&store, cx), "Running /find palette…");
    wait_until(&store, cx, |_| interactions(&http).len() == 2);
    let sent = interactions(&http).remove(1);
    assert_eq!(sent["type"], 2);
    assert_eq!(sent["application_id"], APP);
    assert_eq!(sent["guild_id"], TEST_GUILD_ID);
    assert_eq!(sent["channel_id"], TEST_CHAN_GENERAL);
    assert_eq!(sent["session_id"], "fake-session");
    assert_eq!(
        sent["data"],
        json!({"id": "900000000000000010", "name": "find", "type": 1, "version": "77",
            "options": [{"name": "palette", "type": 1, "options": [
                {"name": "name", "type": 3, "value": "dusk-16"}]}]})
    );

    // The app answers with a form.
    ws.send_json(dispatch(
        "INTERACTION_MODAL_CREATE",
        json!({"id": "900000000000000020", "nonce": sent["nonce"], "title": "Tell us more",
            "application": {"id": APP}, "custom_id": "more", "channel_id": TEST_CHAN_GENERAL,
            "guild_id": TEST_GUILD_ID,
            "components": [
                {"type": 1, "components": [
                    {"type": 4, "style": 1, "custom_id": "why", "label": "Why", "required": true}]},
                {"type": 18, "label": "Where", "component":
                    {"type": 4, "style": 2, "custom_id": "where", "required": false}}]}),
    ));
    wait_until(&store, cx, |cx| {
        composer.read_with(cx, |c, _| c.command_form().is_some())
    });
    let form = composer.read_with(cx, |c, _| c.command_form().unwrap().clone());
    // The caret is in the first field already.
    cx.simulate_input("because");
    form.update(cx, |form, cx| assert!(form.submit(cx)));
    form.update(cx, |form, cx| assert!(!form.submit(cx), "sent once"));
    wait_until(&store, cx, |cx| {
        composer.read_with(cx, |c, _| c.command_form().is_none())
    });
    let modal = interactions(&http).remove(2);
    assert_eq!(modal["type"], 5);
    assert_eq!(modal["application_id"], APP);
    assert_eq!(
        modal["data"]["components"],
        json!([
            {"type": 1, "components": [{"type": 4, "custom_id": "why", "value": "because"}]},
            {"type": 18, "component": {"type": 4, "custom_id": "where", "value": ""}}])
    );
    ws.send_json(dispatch(
        "INTERACTION_SUCCESS",
        json!({"id": "1", "nonce": modal["nonce"]}),
    ));
    wait_until(&store, cx, |cx| notice(&store, cx) == "Form submitted.");

    // A refusal says so and has the commands loaded again.
    ws.send_json(dispatch(
        "INTERACTION_FAILURE",
        json!({"id": "2", "nonce": sent["nonce"], "reason_code": 5}),
    ));
    wait_until(&store, cx, |cx| {
        notice(&store, cx) == "Discord declined the command. (code 5)"
    });
    cx.simulate_input("/f");
    wait_until(&store, cx, |cx| {
        composer.read_with(cx, |c, _| c.slash_popup().is_some())
    });
    assert_eq!(asked(), 2);
}

#[gpui::test]
fn commands_that_fail_to_load_are_not_asked_for_at_every_key(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        if req.url.contains("application-command-index") {
            (500, "{}".into())
        } else if req.url.contains("/messages") {
            (200, "[]".into())
        } else {
            (200, "{}".into())
        }
    }));
    let (shell, store, _ws, cx) = signed_in(http.clone(), |_| {}, cx);
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    composer(&shell, TEST_CHAN_GENERAL, cx);
    cx.simulate_input("/");
    wait_until(&store, cx, |cx| {
        notice(&store, cx) == "Could not load commands."
    });
    let count = || {
        (http.requests().iter())
            .filter(|r| r.url.contains("application-command-index"))
            .count()
    };
    let before = count();
    cx.simulate_input("abc");
    store.update(cx, |s, cx| s.drain_bridge_events(cx));
    assert_eq!(count(), before);
}

#[gpui::test]
fn a_jump_loads_the_history_around_a_message(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        let body = if req.url.contains(&format!("around={TEST_MSG_1}")) {
            json!([message(
                TEST_MSG_1,
                TEST_CHAN_GENERAL,
                TEST_OTHER_ID,
                "long ago"
            )])
        } else if req.url.contains("/messages") {
            // Discord answers a search around a deleted message with its neighbours.
            json!([message(
                TEST_MSG_2,
                TEST_CHAN_GENERAL,
                TEST_OTHER_ID,
                "newest"
            )])
        } else {
            json!({})
        };
        (200, body.to_string())
    }));
    let (shell, store, _ws, cx) = signed_in(http.clone(), |_| {}, cx);
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    let texts = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            let room = s.room(TEST_CHAN_GENERAL).unwrap();
            let texts = room.messages.iter().map(|m| m.text.to_string());
            texts.collect::<Vec<_>>()
        })
    };
    wait_until(&store, cx, |cx| texts(cx) == ["newest"]);

    let room = Id::from(TEST_CHAN_GENERAL);
    store.update(cx, |s, cx| s.reveal(&room, &TEST_MSG_1.into(), cx));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.live().jump.is_none())
    });
    assert!(texts(cx).contains(&"long ago".to_owned()));
    store.read_with(cx, |s, _| {
        let room = s.room(TEST_CHAN_GENERAL).unwrap();
        assert!(!room.at_latest, "newer messages are still to be loaded");
        assert!(!room.loading);
    });

    // One that is gone says so, and what was on screen stays.
    let shown = texts(cx);
    store.update(cx, |s, cx| {
        s.reveal(&room, &"600000000000000099".into(), cx)
    });
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.live().jump.is_none())
    });
    assert_eq!(texts(cx), shown);
    assert!(store.read_with(cx, |s, _| s.live().last_notice.as_ref().unwrap().1));
}

#[gpui::test]
fn a_new_direct_message_moves_to_the_top(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (_shell, store, ws, cx) = signed_in(
        http,
        |ready| {
            let dm = |id: &str, last: &str| {
                json!({"id": id, "type": 1, "last_message_id": last,
                    "recipient_ids": [TEST_OTHER_ID]})
            };
            ready["private_channels"] = json!([
                dm(DM_OLD, "600000000000000010"),
                dm(DM_NEW, "600000000000000020")
            ]);
        },
        cx,
    );
    let order = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            let ids = s.layout().dm_order.iter().map(ToString::to_string);
            ids.collect::<Vec<_>>()
        })
    };
    assert_eq!(order(cx), [DM_NEW, DM_OLD], "newest first after signing in");
    ws.send_json(dispatch(
        "MESSAGE_CREATE",
        message("600000000000000030", DM_OLD, TEST_OTHER_ID, "hey"),
    ));
    wait_until(&store, cx, |cx| order(cx) == [DM_OLD, DM_NEW]);
}

#[gpui::test]
fn gifs_and_the_favorites_of_discords_client_reach_the_picker(cx: &mut TestAppContext) {
    // One favorite, `https://media.tenor.com/abc/broom.gif`.
    const FAVORITES: &str = "EloKWAolaHR0cHM6Ly9tZWRpYS50ZW5vci5jb20vYWJjL2Jyb29tLmdpZhIvEiVodHRwczovL21lZGlhLnRlbm9yLmNvbS9hYmMvYnJvb20uZ2lmGMgBIJYBKAE=";
    let http = Arc::new(FakeHttp::new(|req| {
        let body = if req.url.contains("settings-proto/2") {
            json!({"settings": FAVORITES})
        } else if req.url.contains("gifs/search") {
            json!([{"id": "1", "title": "Sweep", "width": 10, "height": 20,
                "src": "https://media.tenor.com/s.mp4", "gif_src": "https://media.tenor.com/s.gif"}])
        } else if req.url.contains("gifs/trending") {
            json!({"gifs": [{"id": "2", "title": "Fly", "src": "https://media.tenor.com/t.gif"},
                {"id": "3", "title": "Bad", "src": "file:///c:/t.gif"}]})
        } else {
            json!({})
        };
        (200, body.to_string())
    }));
    let (_shell, store, _ws, cx) = signed_in(http.clone(), |_| {}, cx);
    store.update(cx, |s, cx| {
        s.live_sync_frecency(u8::MAX, cx);
        s.live_sync_frecency(u8::MAX, cx);
        s.live_load_gifs(None, cx);
    });
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            !s.live().gifs.is_empty() && !s.live().synced_gifs.is_empty()
        })
    });
    store.read_with(cx, |s, _| {
        let titles: Vec<&str> = s.live().gifs.iter().map(|g| g.title.as_str()).collect();
        assert_eq!(titles, ["Fly"], "only addresses that are safe to fetch");
        assert_eq!(
            crate::live::models::load_gif_favorites(s.settings()),
            ["https://media.tenor.com/abc/broom.gif"]
        );
    });
    let asked = (http.requests().iter())
        .filter(|r| r.url.contains("settings-proto/2"))
        .count();
    assert_eq!(asked, 1);
    store.update(cx, |s, cx| s.live_load_gifs(Some("sweep".into()), cx));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            matches!(&s.live().gif_answer, Some((Some(query), Ok(found)))
                if query == "sweep" && found[0].url == "https://media.tenor.com/s.gif")
        })
    });
}

#[gpui::test]
fn the_own_profile_shows_the_account(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        if req.url.contains(&format!("users/{TEST_SELF_ID}/profile")) {
            let profile = json!({
                "user": {"id": TEST_SELF_ID, "username": "sweeper", "global_name": "Star Witch",
                    "avatar": "abcdef"},
                "user_profile": {"bio": "ordinary magician", "pronouns": "they/them"},
                "badges": [{"id": "hypesquad", "description": "HypeSquad", "icon": "0123abcd"}]});
            (200, profile.to_string())
        } else {
            (200, "{}".into())
        }
    }));
    let (shell, store, _ws, cx) = signed_in(
        http,
        |ready| {
            ready["user"]["username"] = json!("sweeper");
            ready["user"]["global_name"] = json!("Star Witch");
            // A custom status of a broom and "Sweeping".
            ready["user_settings_proto"] = json!("WhISEAoIU3dlZXBpbmcaBPCfp7k=");
        },
        cx,
    );
    let model = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| super::super::overlays::self_profile_model(s))
    };
    let own = model(cx);
    assert_eq!(&*own.display_name, "Star Witch");
    assert_eq!(&*own.handle, "sweeper");
    assert_eq!(&*own.custom_text, "Sweeping");
    assert_eq!(&*own.custom_emoji, "🧹");
    assert!(own.badges.is_empty());

    run(&shell, Cmd::OpenSelfProfile, cx);
    wait_until(&store, cx, |cx| !model(cx).badges.is_empty());
    let own = model(cx);
    assert_eq!(&*own.bio, "ordinary magician");
    assert_eq!(&*own.pronouns, "they/them");
    assert_eq!(&*own.badges[0].description, "HypeSquad");
    assert!(own.badges[0].icon.is_some());
    assert!(own.face.is_some());
}

#[gpui::test]
fn notifications_can_be_kept_to_favorite_servers(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (shell, store, ws, cx) = signed_in(http, |_| {}, cx);
    run(
        &shell,
        Cmd::Open(aaacord_types::NOTIFICATIONS_ID.into()),
        cx,
    );
    let mut ping = message(TEST_MSG_1, TEST_CHAN_GENERAL, TEST_OTHER_ID, "hey");
    ping["guild_id"] = json!(TEST_GUILD_ID);
    ping["mentions"] = json!([{"id": TEST_SELF_ID, "username": "mika"}]);
    ws.send_json(dispatch("MESSAGE_CREATE", ping));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| !s.live().notifications.is_empty())
    });
    let mentions = |cx: &mut VisualTestContext| {
        shell.read_with(cx, |s, cx| {
            let view = s.notifications_view().expect("open").read(cx);
            let tab = crate::social::NotificationsTab::ForYou;
            view.model().list(tab, "").len()
        })
    };
    assert_eq!(mentions(cx), 1);
    let view = shell.read_with(cx, |s, _| s.notifications_view().expect("open").clone());
    view.update(cx, |_, cx| {
        cx.emit(crate::social::NotificationsEvent::TogglePref(
            crate::social::NotificationPrefKey::ListFavoritesOnly,
            true,
        ));
    });
    cx.run_until_parked();
    assert_eq!(mentions(cx), 0);
    run(&shell, Cmd::FavoriteServer(TEST_GUILD_ID.into()), cx);
    assert_eq!(mentions(cx), 1);
    assert!(store.read_with(cx, |s, _| {
        s.settings().notifications_favorites_only.0 && !s.settings().notify_favorites_only.0
    }));
}

#[gpui::test]
fn notifications_separate_what_is_personal_from_the_rest(cx: &mut TestAppContext) {
    use crate::social::{NotificationKind, NotificationsEvent, NotificationsTab};
    use aaacord_state::alerts::Ping;
    const DM: &str = "300000000000000077";
    const QUIET: &str = "300000000000000078";
    let http = Arc::new(FakeHttp::new(|req| {
        let missed = json!([{"id": "600000000000000090", "channel_id": QUIET,
            "guild_id": TEST_GUILD_ID, "content": "while you were out", "type": 0,
            "timestamp": "2026-12-29T09:00:00Z", "mentions": [{"id": TEST_SELF_ID, "username": "mika"}],
            "author": {"id": TEST_OTHER_ID, "username": "mika"}}]);
        let mentions = req.url.contains("/users/@me/mentions");
        (
            200,
            if mentions {
                missed.to_string()
            } else {
                "{}".into()
            },
        )
    }));
    let (shell, store, ws, cx) = signed_in(
        http.clone(),
        |ready| {
            ready["private_channels"] =
                json!([{"id": DM, "type": 1, "recipient_ids": [TEST_OTHER_ID]}]);
            let channels = ready["guilds"][0]["channels"].as_array_mut();
            channels
                .expect("channels")
                .push(json!({"id": QUIET, "type": 0, "name": "quiet", "position": 3}));
        },
        cx,
    );
    // Signing in fetches what was missed, once, so that the sidebar can show it.
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.live().notifications.len() == 1)
    });
    assert_eq!(
        store.read_with(cx, |s, _| s.pings()),
        [(QUIET.into(), 1)].into()
    );
    run(
        &shell,
        Cmd::Open(aaacord_types::NOTIFICATIONS_ID.into()),
        cx,
    );
    let send = |id: &str, channel: &str, change: Value| {
        let mut post = message(id, channel, TEST_OTHER_ID, "hey");
        if channel != DM {
            post["guild_id"] = json!(TEST_GUILD_ID);
        }
        post.as_object_mut()
            .expect("object")
            .extend(change.as_object().expect("object").clone());
        ws.send_json(dispatch("MESSAGE_CREATE", post));
    };
    send("600000000000000101", QUIET, json!({}));
    send("600000000000000102", DM, json!({}));
    send(
        "600000000000000103",
        QUIET,
        json!({"mention_everyone": true}),
    );
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.live().notifications.len() == 2)
    });
    let kinds = |tab, cx: &mut VisualTestContext| {
        shell.read_with(cx, |s, cx| {
            let model = s
                .notifications_view()
                .expect("open")
                .read(cx)
                .model()
                .clone();
            let list = model.list(tab, "");
            list.iter().map(|entry| entry.kind).collect::<Vec<_>>()
        })
    };
    use NotificationKind::{Direct, Everyone, Mention};
    assert_eq!(kinds(NotificationsTab::ForYou, cx), [Direct, Mention]);
    assert_eq!(kinds(NotificationsTab::Broad, cx), [Everyone]);
    assert_eq!(store.read_with(cx, |s, _| s.notification_count()), 2);

    // An alert for a channel whose messages were never loaded.
    let post = aaacord_types::Post::new("1", TEST_OTHER_ID, "Mika", "psst", chrono::Utc::now());
    let alert = |ping, focused, cx: &mut VisualTestContext| {
        shell.read_with(cx, |s, cx| {
            s.alert_for(&QUIET.into(), &post, ping, focused, cx)
        })
    };
    assert!(alert(Some(Ping::You), false, cx).is_some());
    assert!(alert(Some(Ping::You), true, cx).is_none());
    assert!(alert(Some(Ping::Role), false, cx).is_none());
    assert!(alert(None, false, cx).is_none());

    // Only favorite servers: conversations belong to none and stay.
    let view = shell.read_with(cx, |s, _| s.notifications_view().expect("open").clone());
    let emit = |event, cx: &mut VisualTestContext| {
        view.update(cx, |_, cx| cx.emit(event));
        cx.run_until_parked();
    };
    emit(
        NotificationsEvent::TogglePref(crate::social::NotificationPrefKey::ListFavoritesOnly, true),
        cx,
    );
    assert_eq!(kinds(NotificationsTab::ForYou, cx), [Direct]);
    assert!(kinds(NotificationsTab::Broad, cx).is_empty());
    assert_eq!(store.read_with(cx, |s, _| s.notification_count()), 1);
    run(&shell, Cmd::FavoriteServer(TEST_GUILD_ID.into()), cx);
    assert_eq!(kinds(NotificationsTab::ForYou, cx), [Direct, Mention]);

    // Removing a conversation marks it read; clearing leaves the other tab alone.
    emit(
        NotificationsEvent::RemoveItem {
            room: DM.into(),
            message: "600000000000000102".into(),
            kind: Direct,
        },
        cx,
    );
    assert_eq!(kinds(NotificationsTab::ForYou, cx), [Mention]);
    emit(NotificationsEvent::Clear(NotificationsTab::ForYou), cx);
    assert!(kinds(NotificationsTab::ForYou, cx).is_empty());
    assert_eq!(kinds(NotificationsTab::Broad, cx), [Everyone]);

    // Reading the channel is enough for the rest.
    store.update(cx, |s, cx| s.mark_read(&[QUIET.into()], true, cx));
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.live().notifications.is_empty())
    });
    let asked = http.requests();
    let asked = asked.iter().filter(|r| r.url.contains("/mentions"));
    assert_eq!(asked.count(), 1);
}

/// The channels and messages Discord was told have been read, in order.
fn reported(http: &FakeHttp) -> Vec<(String, String)> {
    let mut reads = Vec::new();
    for request in http.requests() {
        if request.url.ends_with("/read-states/ack-bulk") {
            let body: Value = serde_json::from_slice(&request._body).expect("json");
            for state in body["read_states"].as_array().expect("reads") {
                let part = |key: &str| state[key].as_str().expect("an id").to_owned();
                reads.push((part("channel_id"), part("message_id")));
            }
        } else if let Some(path) = request.url.strip_suffix("/ack") {
            let parts: Vec<&str> = path.rsplit('/').collect();
            reads.push((parts[2].into(), parts[0].into()));
        }
    }
    reads
}

#[gpui::test]
fn discord_is_told_what_was_read(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        let list = req.url.contains("/messages?");
        (200, if list { "[]" } else { "{}" }.into())
    }));
    // Read by the reader's other client already, apart from the thread.
    let change = |ready: &mut Value| {
        ready["guilds"][0]["channels"][0]["last_message_id"] = json!("900000000000000001");
        ready["read_state"] = json!([
            {"id": TEST_CHAN_GENERAL, "last_message_id": "900000000000000001"}]);
    };
    let (shell, store, ws, cx) = signed_in(http.clone(), change, cx);
    shell.update(cx, |s, _| s.interactive = true);
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).unwrap().loaded)
    });
    let arrive = |id: &str, cx: &mut VisualTestContext| {
        let mut post = message(id, TEST_CHAN_GENERAL, TEST_OTHER_ID, "hello all");
        post["guild_id"] = json!(TEST_GUILD_ID);
        ws.send_json(dispatch("MESSAGE_CREATE", post));
        wait_until(&store, cx, |cx| {
            store.read_with(cx, |s, _| {
                let room = s.room(TEST_CHAN_GENERAL).unwrap();
                room.messages.last().is_some_and(|p| &*p.id == id)
            })
        });
    };
    let general = |id: &str| (TEST_CHAN_GENERAL.to_owned(), id.to_owned());

    // In front of the reader, together in one request.
    arrive("900000000000000002", cx);
    arrive("900000000000000003", cx);
    wait_until(&store, cx, |_| !reported(&http).is_empty());
    assert_eq!(reported(&http), [general("900000000000000003")]);

    // Not while they are in another window, but once they are back.
    cx.deactivate_window();
    arrive("900000000000000004", cx);
    std::thread::sleep(std::time::Duration::from_millis(3500));
    cx.run_until_parked();
    assert_eq!(reported(&http).len(), 1, "nobody was looking");
    cx.update(|window, _| window.activate_window());
    cx.run_until_parked();
    wait_until(&store, cx, |_| reported(&http).len() == 2);
    assert_eq!(reported(&http)[1], general("900000000000000004"));

    // Nor when it is switched off.
    store.update(cx, |s, cx| s.configure(cx, |s| s.report_read.0 = false));
    arrive("900000000000000005", cx);
    std::thread::sleep(std::time::Duration::from_millis(3500));
    cx.run_until_parked();
    assert_eq!(reported(&http).len(), 2);
}

#[gpui::test]
fn opening_a_channel_takes_its_circle_away(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        let list = req.url.contains("/messages");
        (200, if list { "[]" } else { "{}" }.into())
    }));
    let (shell, store, ws, cx) = signed_in(http, |_| {}, cx);
    run(&shell, Cmd::Open(aaacord_types::FRIENDS_ID.into()), cx);
    let (sidebar, fold) = shell.read_with(cx, |s, cx| {
        let folded = &s.store.read(cx).layout().folded;
        (s.sidebar.clone(), folded.contains(&Id::from(TEST_GUILD_ID)))
    });
    if fold {
        run(&shell, Cmd::ToggleFold(TEST_GUILD_ID.into()), cx);
    }
    let circle = |cx: &mut VisualTestContext| {
        sidebar.read_with(cx, |s, _| {
            let row = s.rows().iter().find(|r| &*r.id == TEST_CHAN_GENERAL);
            row.map(|r| (r.count, r.unread)).expect("a row")
        })
    };
    let unread = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| s.room(TEST_CHAN_GENERAL).expect("room").unread)
    };
    let mut post = message(TEST_MSG_1, TEST_CHAN_GENERAL, TEST_OTHER_ID, "hello all");
    post["guild_id"] = json!(TEST_GUILD_ID);
    ws.send_json(dispatch("MESSAGE_CREATE", post.clone()));
    wait_until(&store, cx, |cx| unread(cx) == 1);
    assert_eq!(circle(cx), (0, true), "nobody was mentioned");
    post["id"] = json!(TEST_MSG_2);
    post["mentions"] = json!([{"id": TEST_SELF_ID, "username": "mika"}]);
    ws.send_json(dispatch("MESSAGE_CREATE", post));
    wait_until(&store, cx, |cx| unread(cx) == 2);
    assert_eq!(circle(cx), (1, true));
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| s.pings().is_empty())
    });
    assert_eq!(circle(cx), (0, false));
}

#[gpui::test]
fn a_typing_line_ends_whatever_room_is_in_front(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        let list = req.url.contains("/messages");
        (200, if list { "[]" } else { "{}" }.into())
    }));
    let (shell, store, ws, cx) = signed_in(http, |_| {}, cx);
    run(&shell, Cmd::Open(TEST_THREAD_ID.into()), cx);
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    let line = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            s.typing_line(TEST_CHAN_GENERAL).map(ToOwned::to_owned)
        })
    };
    let types = |cx: &mut VisualTestContext| {
        ws.send_json(dispatch(
            "TYPING_START",
            json!({"channel_id": TEST_CHAN_GENERAL, "guild_id": TEST_GUILD_ID,
                "user_id": TEST_OTHER_ID, "member": {"user": {"id": TEST_OTHER_ID,
                "username": "mika", "global_name": "Mika"}}}),
        ));
        wait_until(&store, cx, |cx| {
            line(cx).as_deref() == Some("Mika is typing…")
        });
    };

    // The session is busy or says nothing, and another room is in front.
    types(cx);
    run(&shell, Cmd::Open(TEST_THREAD_ID.into()), cx);
    assert_eq!(current(&store, cx), TEST_THREAD_ID);
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(9));
    cx.run_until_parked();
    assert!(line(cx).is_some(), "still within the ten seconds");
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(2));
    cx.run_until_parked();
    assert_eq!(line(cx), None);

    // The message ends it at once.
    types(cx);
    ws.send_json(dispatch(
        "MESSAGE_CREATE",
        message("600000000000000041", TEST_CHAN_GENERAL, TEST_OTHER_ID, "hi"),
    ));
    wait_until(&store, cx, |cx| line(cx).is_none());

    // So does one that the history already brought.
    types(cx);
    ws.send_json(dispatch(
        "MESSAGE_CREATE",
        message("600000000000000041", TEST_CHAN_GENERAL, TEST_OTHER_ID, "hi"),
    ));
    wait_until(&store, cx, |cx| line(cx).is_none());

    // So does closing the tab, and turning the lines off.
    types(cx);
    run(&shell, Cmd::Close(TEST_CHAN_GENERAL.into()), cx);
    wait_until(&store, cx, |cx| line(cx).is_none());
    run(&shell, Cmd::Open(TEST_CHAN_GENERAL.into()), cx);
    types(cx);
    store.update(cx, |s, cx| s.configure(cx, |st| st.show_typing = false));
    wait_until(&store, cx, |cx| line(cx).is_none());
    store.update(cx, |s, cx| s.configure(cx, |st| st.show_typing = true));

    // And losing the connection.
    types(cx);
    ws.close_with(1006, "lost");
    wait_until(&store, cx, |cx| line(cx).is_none());
}

#[gpui::test]
fn voice_participants_appear_in_favorite_server_sidebar_and_lobby(cx: &mut TestAppContext) {
    const VOICE_ID: &str = "300000000000000009";
    const THIRD_ID: &str = "100000000000000003";
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (shell, store, ws, cx) = signed_in(
        http,
        |ready| {
            ready["guilds"][0]["channels"]
                .as_array_mut()
                .expect("channels")
                .push(json!({"id": VOICE_ID, "type": 2, "name": "Lounge", "position": 2}));
        },
        cx,
    );

    // Mark the server as favorite and make sure it is expanded.
    run(&shell, Cmd::FavoriteServer(TEST_GUILD_ID.into()), cx);
    if store.read_with(cx, |s, _| {
        s.layout().folded.contains(&Id::from(TEST_GUILD_ID))
    }) {
        run(&shell, Cmd::ToggleFold(TEST_GUILD_ID.into()), cx);
    }
    assert!(store.read_with(cx, |s, _| {
        s.layout()
            .favorite_servers
            .contains(&Id::from(TEST_GUILD_ID))
    }));

    // Participant arrives via READY_SUPPLEMENTAL.
    ws.send_json(dispatch(
        "READY_SUPPLEMENTAL",
        json!({
            "guilds": [{
                "id": TEST_GUILD_ID,
                "voice_states": [{"channel_id": VOICE_ID, "user_id": TEST_OTHER_ID, "self_stream": true}]
            }],
            "merged_members": [[{"user_id": TEST_OTHER_ID, "nick": "MikaLive", "roles": []}]]
        }),
    ));

    let sidebar = shell.read_with(cx, |s, _| s.sidebar.clone());
    let participant_names = |cx: &mut VisualTestContext| {
        sidebar.read_with(cx, |s, _| {
            s.rows()
                .iter()
                .filter_map(|r| match &r.kind {
                    aaacord_state::sidebar::RowKind::Participant { room, .. }
                        if &**room == VOICE_ID =>
                    {
                        Some((r.id.to_string(), r.label.to_string()))
                    }
                    _ => None,
                })
                .collect::<Vec<_>>()
        })
    };
    let lobby_names = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            crate::calls::model::lobby_people(s, VOICE_ID)
                .into_iter()
                .map(|p| (p.id.to_string(), p.name.to_string()))
                .collect::<Vec<_>>()
        })
    };
    wait_until(&store, cx, |cx| {
        participant_names(cx) == [(TEST_OTHER_ID.to_owned(), "MikaLive".to_owned())]
    });
    assert_eq!(
        lobby_names(cx),
        [(TEST_OTHER_ID.to_owned(), "MikaLive".to_owned())]
    );

    // PASSIVE_UPDATE_V2 with empty `voice_states` keeps MikaLive and adds THIRD_ID.
    ws.send_json(dispatch(
        "PASSIVE_UPDATE_V2",
        json!({
            "guild_id": TEST_GUILD_ID,
            "voice_states": [],
            "updated_voice_states": [{
                "channel_id": VOICE_ID,
                "user_id": THIRD_ID,
                "member": {"user": {"id": THIRD_ID, "username": "rei", "global_name": "Rei"}, "roles": []}
            }],
            "removed_voice_states": []
        }),
    ));
    wait_until(&store, cx, |cx| {
        let names = participant_names(cx);
        names.len() == 2
            && names.contains(&(TEST_OTHER_ID.to_owned(), "MikaLive".to_owned()))
            && names.contains(&(THIRD_ID.to_owned(), "Rei".to_owned()))
    });
    let lobby = lobby_names(cx);
    assert_eq!(lobby.len(), 2);
    assert!(lobby.contains(&(TEST_OTHER_ID.to_owned(), "MikaLive".to_owned())));
    assert!(lobby.contains(&(THIRD_ID.to_owned(), "Rei".to_owned())));

    // Member update changes displayed voice participant name in both sidebar and lobby.
    ws.send_json(dispatch(
        "GUILD_MEMBER_UPDATE",
        json!({
            "guild_id": TEST_GUILD_ID,
            "user_id": TEST_OTHER_ID,
            "nick": "MikaRenamed"
        }),
    ));
    wait_until(&store, cx, |cx| {
        participant_names(cx).contains(&(TEST_OTHER_ID.to_owned(), "MikaRenamed".to_owned()))
    });
    assert!(lobby_names(cx).contains(&(TEST_OTHER_ID.to_owned(), "MikaRenamed".to_owned())));
}

#[gpui::test]
fn ready_loads_reaction_ranks_and_partial_updates_preserve_other_settings(cx: &mut TestAppContext) {
    // A GIF, favorites [sparkles, eyes], general [fire, white_check_mark], then
    // reaction weights in unsorted order including a guild emoji and an unknown ID.
    const FULL: &str = "EiUKIwohaHR0cHM6Ly9leGFtcGxlLmludmFsaWQvYnJvb20uZ2lmKhAKCHNwYXJrbGVzCgRleWVzMiQKCgoEZmlyZRICGB4KFgoQd2hpdGVfY2hlY2tfbWFyaxICGChqWwoJCgNzb2ISAhhQCgoKBGV5ZXMSAhhGChIKDHB1cnBsZV9oZWFydBICGDwKCQoDY2F0EgIYWgoYChIxMjM0NTY3ODkwMTIzNDU2NzgSAhgyCgkKAzk5ORICGGQ=";
    // Only field 13, replacing reaction weights with tada (120) and cat (30).
    const UPDATE: &str = "ahcKCgoEdGFkYRICGHgKCQoDY2F0EgIYHg==";
    let http = Arc::new(FakeHttp::new(|req| {
        if req.url.contains("settings-proto/2") {
            (200, json!({"settings":FULL}).to_string())
        } else if req.url.contains("/messages") {
            (200, "[]".into())
        } else {
            (200, "{}".into())
        }
    }));
    let (_shell, store, ws, cx) = signed_in(
        http.clone(),
        |ready| {
            ready["guilds"][0]["emojis"] =
                json!([{"id":"123456789012345678","name":"party","animated":true}]);
        },
        cx,
    );
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            !s.live().emoji_frecency.reaction_frecency.is_empty()
        })
    });
    let ranked = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            s.quick_react_emojis(Some(&TEST_GUILD_ID.into()), 8)
                .into_iter()
                .map(|e| e.token)
                .collect::<Vec<_>>()
        })
    };
    // Favorites lead; none of these entries has recent uses, so saved frecency ranks them.
    assert_eq!(
        ranked(cx),
        [
            "✨",
            "👀",
            "🐱",
            "😭",
            "💜",
            "<a:party:123456789012345678>",
            "✅",
            "🔥"
        ]
    );
    ws.send_json(dispatch(
        "USER_SETTINGS_PROTO_UPDATE",
        json!({"settings":{"type":2,"proto":UPDATE}}),
    ));
    wait_until(&store, cx, |cx| ranked(cx)[2] == "🎉");
    assert_eq!(&ranked(cx)[..6], ["✨", "👀", "🎉", "🐱", "✅", "🔥"]);
    store.read_with(cx, |s, _| {
        assert_eq!(s.live().emoji_frecency.emoji_frecency.len(), 2);
        assert_eq!(
            s.live().emoji_frecency.favorite_emojis,
            ["sparkles", "eyes"]
        );
        assert_eq!(s.live().synced_gifs.len(), 1);
        assert_eq!(
            crate::live::models::load_gif_favorites(s.settings()),
            ["https://example.invalid/broom.gif"]
        );
    });
    store.update(cx, |s, cx| {
        s.live_sync_frecency(u8::MAX, cx);
        s.record_reaction_use("🐱", true, cx);
    });
    assert_eq!(&ranked(cx)[..5], ["✨", "👀", "🐱", "🎉", "✅"]);
    // Only the demo offers server emoji which no server of the account has.
    store.update(cx, |s, cx| {
        s.configure(cx, |s| {
            s.emoji_favorites = vec![
                "<:gone:999999999999999999>".into(),
                "<:old:123456789012345678>".into(),
            ];
        })
    });
    assert_eq!(
        &ranked(cx)[..4],
        ["✨", "👀", "<a:party:123456789012345678>", "🐱"]
    );
    assert_eq!(
        http.requests()
            .iter()
            .filter(|r| r.url.contains("settings-proto/2"))
            .count(),
        1
    );
}

fn settings_asked(http: &FakeHttp) -> usize {
    let requests = http.requests();
    (requests.iter())
        .filter(|r| r.url.contains("settings-proto/2"))
        .count()
}

/// Loads the thread's history, after which anything queued before it has been handled.
fn read_thread(store: &Entity<Store>, cx: &mut VisualTestContext) {
    let thread = Id::from(TEST_THREAD_ID);
    store.update(cx, |s, cx| s.live_load_history(&thread, false, cx));
    wait_until(store, cx, |cx| {
        store.read_with(cx, |s, _| s.room(TEST_THREAD_ID).unwrap().loaded)
    });
}

#[gpui::test]
fn the_synced_settings_follow_the_first_messages_and_are_asked_for_once(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        let list = req.url.contains("/messages");
        (200, if list { "[]" } else { "{}" }.into())
    }));
    let (_shell, store, ws, cx) = signed_in(http.clone(), |_| {}, cx);
    wait_until(&store, cx, |_| settings_asked(&http) == 1);
    let requests = http.requests();
    let first = |part: &str| requests.iter().position(|r| r.url.contains(part));
    assert!(first("/messages").unwrap() < first("settings-proto/2").unwrap());

    // The same account again, as after a reconnect.
    let mut ready: Value = serde_json::from_str(&synthetic_ready()).expect("ready");
    ready["d"]["guilds"][0]["properties"]["name"] = json!("Renamed Guild");
    ws.send_json(ready.to_string());
    wait_until(&store, cx, |cx| {
        store.read_with(cx, |s, _| {
            let group = s.workspace().group(&Id::from(TEST_GUILD_ID));
            group.is_some_and(|g| g.name.as_ref() == "Renamed Guild")
        })
    });
    read_thread(&store, cx);
    store.update(cx, |s, cx| {
        s.live_sync_frecency(2, cx);
        s.live_sync_frecency(u8::MAX, cx);
        assert_eq!(s.live().frecency_tries, 1);
    });
    assert_eq!(settings_asked(&http), 1);
}

#[gpui::test]
fn a_failed_settings_request_is_retried_by_the_menu_only_once(cx: &mut TestAppContext) {
    let readable = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let answer = readable.clone();
    let http = Arc::new(FakeHttp::new(move |req| {
        if req.url.contains("settings-proto/2") {
            (404, "{}".into())
        } else if !req.url.contains("/messages") {
            (200, "{}".into())
        } else if answer.load(Ordering::SeqCst) {
            let messages = json!([message(TEST_MSG_1, TEST_CHAN_GENERAL, TEST_OTHER_ID, "hi")]);
            (200, messages.to_string())
        } else {
            (404, "{}".into())
        }
    }));
    let (shell, store, _ws, cx) = signed_in(http.clone(), |_| {}, cx);
    // History that cannot be had asks for nothing.
    wait_until(&store, cx, |cx| {
        notice(&store, cx).contains("load messages")
    });
    store.read_with(cx, |s, _| assert_eq!(s.live().frecency_tries, 0));

    readable.store(true, Ordering::SeqCst);
    let general = Id::from(TEST_CHAN_GENERAL);
    store.update(cx, |s, cx| s.live_load_history(&general, false, cx));
    let failed = |tries| {
        let store = store.clone();
        move |cx: &mut VisualTestContext| {
            store.read_with(cx, |s, _| {
                s.live().frecency_tries == tries && !s.live().favorites_asked
            })
        }
    };
    wait_until(&store, cx, failed(1));
    // Nor does any later history.
    read_thread(&store, cx);
    store.read_with(cx, |s, _| assert_eq!(s.live().frecency_tries, 1));
    assert_eq!(settings_asked(&http), 1);

    let conversation = shell.read_with(cx, |s, _| s.conversation().unwrap().clone());
    let right_click = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            conversation.update(cx, |view, cx| {
                view.open_menu_for(TEST_MSG_1, Default::default(), window, cx)
            })
        });
        cx.run_until_parked();
    };
    right_click(cx);
    wait_until(&store, cx, failed(2));
    assert_eq!(settings_asked(&http), 2);
    right_click(cx);
    store.read_with(cx, |s, _| {
        assert!(s.live().frecency_tries == 2 && !s.live().favorites_asked)
    });

    // Opening the GIF picker still asks.
    store.update(cx, |s, cx| s.live_sync_frecency(u8::MAX, cx));
    wait_until(&store, cx, failed(3));
    assert_eq!(settings_asked(&http), 3);
}
