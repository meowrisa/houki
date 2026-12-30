//! Dialogs that answer honestly, pages that cannot be favorites, and overlays that fit.

use super::session::signed_in;
use super::*;
use crate::{
    signin::{CreateInviteDialog, JoinServerDialog, ServerNicknameDialog, StatusTone},
    social::NotificationsTab,
    ui::MenuEntry,
};
use aaacord_session::{ActivityHit, NotificationItem};
use aaacord_state::shortcuts::{Chord, Key, Mods};
use aaacord_types::NOTIFICATIONS_ID;
use overlays::ModalOverlay;
use std::sync::atomic::AtomicBool;

const OFFLINE: &str = "Network access is disabled in offline mode.";

fn join_dialog(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Entity<JoinServerDialog> {
    cx.update(|window, cx| shell.update(cx, |s, cx| s.open_join_server(window, cx)));
    shell.read_with(cx, |s, _| match &s.modal {
        Some(ModalOverlay::JoinServer(dialog, _)) => dialog.clone(),
        _ => panic!("no dialog"),
    })
}

fn invite_dialog(
    shell: &Entity<Shell>,
    guild: &Id,
    cx: &mut VisualTestContext,
) -> Entity<CreateInviteDialog> {
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.open_create_invite(guild.clone(), window, cx));
    });
    shell.read_with(cx, |s, _| match &s.modal {
        Some(ModalOverlay::CreateInvite(dialog, _)) => dialog.clone(),
        _ => panic!("no dialog"),
    })
}

fn nickname_dialog(
    shell: &Entity<Shell>,
    guild: &Id,
    cx: &mut VisualTestContext,
) -> Entity<ServerNicknameDialog> {
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| {
            s.open_server_nickname(guild.clone(), window, cx)
        });
    });
    shell.read_with(cx, |s, _| match &s.modal {
        Some(ModalOverlay::ServerNickname(dialog, _)) => dialog.clone(),
        _ => panic!("no dialog"),
    })
}

/// Presses Check, Join and Create in turn, and returns what the dialog said to each.
fn ask_all(
    dialog: &Entity<JoinServerDialog>,
    store: &Entity<Store>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    type Press = fn(&mut JoinServerDialog, &mut Context<JoinServerDialog>);
    let presses: [Press; 3] = [
        |d, cx| d.check_invite(cx),
        |d, cx| d.join_invite(cx),
        |d, cx| d.create_server(cx),
    ];
    presses
        .iter()
        .map(|press| {
            cx.update(|window, cx| {
                dialog.update(cx, |d, cx| {
                    d.set_invite_text("discord.gg/pixels", window, cx);
                    d.set_server_name_text("Studio", window, cx);
                    press(d, cx);
                });
            });
            wait_until(store, cx, |cx| !dialog.read_with(cx, |d, _| d.model().busy));
            dialog.read_with(cx, |d, _| {
                assert_eq!(d.model().status_tone, StatusTone::Error);
                d.model().status.to_string()
            })
        })
        .collect()
}

#[gpui::test]
fn server_dialogs_say_so_when_offline(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let guild = store.read_with(cx, |s, _| {
        s.workspace()
            .groups()
            .iter()
            .find(|g| !g.rooms.is_empty() && &*g.id != aaacord_state::workspace::DM_GROUP_ID)
            .expect("a demo server")
            .id
            .clone()
    });
    let dialog = join_dialog(&shell, cx);
    assert_eq!(ask_all(&dialog, &store, cx), [OFFLINE; 3]);

    let dialog = invite_dialog(&shell, &guild, cx);
    dialog.update(cx, |d, cx| d.create_invite(cx));
    cx.run_until_parked();
    let said = |cx: &mut VisualTestContext| {
        dialog.read_with(cx, |d, _| (d.model().busy, d.model().note.to_string()))
    };
    assert_eq!(said(cx), (false, OFFLINE.into()));
    cx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.set_created_code("pixels", window, cx);
            d.request_revoke(cx);
            d.request_revoke(cx);
        });
    });
    cx.run_until_parked();
    assert_eq!(said(cx), (false, OFFLINE.into()));
    dialog.read_with(cx, |d, _| {
        assert!(d.model().created_code.is_some(), "the link still works");
    });

    let dialog = nickname_dialog(&shell, &guild, cx);
    cx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.set_nickname_text("Mari", window, cx);
            d.save(cx);
        });
    });
    cx.run_until_parked();
    dialog.read_with(cx, |d, _| {
        assert_eq!((d.busy(), &**d.error()), (false, OFFLINE));
    });
    assert!(shell.read_with(cx, |s, _| s.modal.is_some()), "stays open");
}

#[gpui::test]
fn server_dialogs_ask_to_sign_in_first(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|_| (200, "{}".into())));
    let (sockets, _ws) = FakeSockets::pair();
    let (shell, store, _, cx) = open_live(http.clone(), sockets, cx);
    let dialog = join_dialog(&shell, cx);
    assert_eq!(
        ask_all(&dialog, &store, cx),
        [
            "Sign in to join a server.",
            "Sign in to join a server.",
            "Sign in to create a server."
        ]
    );
    assert!(http.requests().is_empty());
}

#[gpui::test]
fn invites_and_nicknames_are_really_changed(cx: &mut TestAppContext) {
    let refuse = Arc::new(AtomicBool::new(true));
    let refusing = refuse.clone();
    let http = Arc::new(FakeHttp::new(move |req| {
        let managed = req.url.contains("/invites") || req.url.ends_with("/members/@me");
        if managed && refusing.load(Ordering::SeqCst) {
            return (403, r#"{"code": 50013, "message": "Missing"}"#.into());
        }
        let body = if req.method == Method::Patch && req.url.ends_with("/members/@me") {
            r#"{"nick": "Mari"}"#
        } else if req.url.contains("/invites") {
            r#"{"code": "pixels"}"#
        } else {
            "{}"
        };
        (200, body.into())
    }));
    let (shell, store, _ws, cx) = signed_in(http.clone(), |_| {}, cx);
    let guild = Id::from(TEST_GUILD_ID);

    // Creating: refused, then made.
    let dialog = invite_dialog(&shell, &guild, cx);
    let idle = |cx: &mut VisualTestContext| !dialog.read_with(cx, |d, _| d.model().busy);
    dialog.update(cx, |d, cx| d.create_invite(cx));
    wait_until(&store, cx, idle);
    dialog.read_with(cx, |d, _| {
        assert_eq!(d.model().note_tone, StatusTone::Error);
        assert!(d.model().created_code.is_none());
    });
    refuse.store(false, Ordering::SeqCst);
    dialog.update(cx, |d, cx| d.create_invite(cx));
    wait_until(&store, cx, idle);
    let code = |cx: &mut VisualTestContext| {
        dialog.read_with(cx, |d, _| {
            d.model().created_code.as_ref().map(ToString::to_string)
        })
    };
    assert_eq!(code(cx).as_deref(), Some("pixels"));

    // Revoking: refused, which leaves the link, then done.
    let revokes = || {
        (http.requests().iter())
            .filter(|r| r.method == Method::Delete && r.url.ends_with("/invites/pixels"))
            .count()
    };
    let revoke = |cx: &mut VisualTestContext| {
        dialog.update(cx, |d, cx| {
            d.request_revoke(cx);
            d.request_revoke(cx);
        });
        wait_until(&store, cx, idle);
    };
    refuse.store(true, Ordering::SeqCst);
    revoke(cx);
    assert_eq!((revokes(), code(cx).as_deref()), (1, Some("pixels")));
    assert_eq!(
        dialog.read_with(cx, |d, _| d.model().note_tone),
        StatusTone::Error
    );
    refuse.store(false, Ordering::SeqCst);
    revoke(cx);
    assert_eq!((revokes(), code(cx)), (2, None));

    // The nickname: refused, which keeps the dialog and the old name, then changed.
    refuse.store(true, Ordering::SeqCst);
    let dialog = nickname_dialog(&shell, &guild, cx);
    let save = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            dialog.update(cx, |d, cx| {
                d.set_nickname_text("Mari", window, cx);
                d.save(cx);
                assert!(d.busy());
            });
        });
    };
    let nick = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            let group = s.workspace().group(&guild).expect("the server");
            group
                .member(s.workspace().id())
                .map(|own| own.nick.to_string())
                .unwrap_or_default()
        })
    };
    save(cx);
    wait_until(&store, cx, |cx| !dialog.read_with(cx, |d, _| d.busy()));
    assert!(!dialog.read_with(cx, |d, _| d.error().is_empty()));
    assert!(shell.read_with(cx, |s, _| s.modal.is_some()));
    assert_eq!(nick(cx), "");
    refuse.store(false, Ordering::SeqCst);
    save(cx);
    wait_until(&store, cx, |cx| {
        shell.read_with(cx, |s, _| s.modal.is_none())
    });
    assert_eq!(nick(cx), "Mari");
    let sent: Vec<_> = http
        .requests()
        .into_iter()
        .filter(|r| r.method == Method::Patch)
        .collect();
    assert_eq!(sent.len(), 2);
    assert!(
        sent[1]
            .url
            .ends_with(&format!("/guilds/{TEST_GUILD_ID}/members/@me"))
    );
    assert_eq!(sent[1]._body, br#"{"nick":"Mari"}"#);
}

#[gpui::test]
fn an_answer_ends_the_wait_of_the_join_dialog(cx: &mut TestAppContext) {
    let http = Arc::new(FakeHttp::new(|req| {
        if req.url.contains("/invites/") {
            (
                404,
                r#"{"code": 10006, "message": "Unknown Invite"}"#.into(),
            )
        } else if req.method == Method::Post && req.url.ends_with("/guilds") {
            let made = r#"{"id": "200000000000000009", "name": "Studio"}"#;
            (201, made.into())
        } else {
            (200, "{}".into())
        }
    }));
    let (shell, store, _ws, cx) = signed_in(http, |_| {}, cx);
    let dialog = join_dialog(&shell, cx);
    cx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.set_invite_text("discord.gg/pixels", window, cx);
            d.join_invite(cx);
            assert!(d.model().busy);
        });
    });
    wait_until(&store, cx, |cx| {
        !dialog.read_with(cx, |d, _| d.model().busy)
    });
    dialog.read_with(cx, |d, _| {
        assert_eq!(d.model().status_tone, StatusTone::Error);
        assert!(!d.model().status.is_empty());
    });
    cx.update(|window, cx| {
        dialog.update(cx, |d, cx| {
            d.set_server_name_text("Studio", window, cx);
            d.create_server(cx);
        });
    });
    wait_until(&store, cx, |cx| {
        shell.read_with(cx, |s, _| s.modal.is_none())
    });
}

#[gpui::test]
fn a_conflict_on_the_voice_page_saves_nothing_at_all(cx: &mut TestAppContext) {
    init(cx);
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let center = cx.new(|_| crate::calls::CallCenter::default());
    store.update(cx, |s, cx| s.attach_calls(center, cx));
    let given = store.clone();
    let (prefs, cx) = cx.add_window_view(|window, cx| Preferences::new(given, window, cx));
    cx.update(|window, cx| {
        prefs.update(cx, |p, cx| {
            p.show_page(PreferencesPage::Voice, window, cx);
        });
    });
    let voice = prefs.read_with(cx, |p, _| p.voice_page().cloned().expect("voice page"));
    let before = store.read_with(cx, |s, _| s.settings().clone());
    // The talk key is this page's own, and may be a key that an action already has.
    let talk = Key::parse("F9").expect("a key");
    prefs.update(cx, |p, cx| {
        p.edit(cx, |d| d.compact = !d.compact);
        assert!(p.set_shortcut(Action::Star, Chord::new(talk, Mods::NONE), cx));
    });
    voice.update(cx, |v, cx| {
        v.edit(cx, |d| {
            d.audio.gain = 150;
            d.audio.mode = aaacord_state::settings::MicMode::PushToTalk;
            d.audio.talk_key = talk;
        });
    });
    assert!(!prefs.update(cx, |p, cx| p.apply(cx)));
    cx.run_until_parked();
    assert!(
        store.read_with(cx, |s, _| *s.settings() == before),
        "nothing was saved"
    );
    // Once the conflict is gone, everything is saved together.
    voice.update(cx, |v, cx| {
        v.edit(cx, |d| {
            d.audio.talk_key = Key::F8;
        });
    });
    assert!(prefs.update(cx, |p, cx| p.apply(cx)));
    store.read_with(cx, |s, _| {
        assert_eq!(s.settings().compact, !before.compact);
        assert_eq!(s.settings().audio.gain, 150);
    });
}

fn alerts(store: &Entity<Store>, cx: &mut VisualTestContext) {
    let at = chrono::Utc::now();
    store.update(cx, |s, cx| {
        let live = s.live_mut();
        live.notifications = vec![NotificationItem {
            channel_id: "studio/pixel-art".into(),
            guild_id: "studio".into(),
            message_id: "1".into(),
            author: "Mika".into(),
            user_id: "mika".into(),
            avatar: None,
            preview: "hey".into(),
            at,
            ping: aaacord_state::alerts::Ping::You,
            reply: false,
        }];
        live.activity = vec![ActivityHit {
            channel_id: "studio/pixel-art".into(),
            guild_id: "studio".into(),
            message_id: "2".into(),
            author: "Mika".into(),
            preview: "a new one".into(),
            at,
        }];
        cx.emit(StoreEvent::Social);
    });
    cx.run_until_parked();
}

#[gpui::test]
fn clear_empties_only_the_tab_it_is_on(cx: &mut TestAppContext) {
    use crate::social::NotificationsEvent;
    let (shell, store, cx) = open(Settings::default(), cx);
    run(&shell, Cmd::Run(Action::Inbox), cx);
    let view = shell.read_with(cx, |s, _| s.notifications_view().expect("open").clone());
    let marks = store.read_with(cx, |s, _| s.layout().bookmarks.len());
    let left = |cx: &mut VisualTestContext| {
        store.read_with(cx, |s, _| {
            let live = s.live();
            (
                live.notifications.len(),
                live.activity.len(),
                s.layout().bookmarks.len(),
            )
        })
    };
    let clear = |tab, cx: &mut VisualTestContext| {
        view.update(cx, |_, cx| cx.emit(NotificationsEvent::Clear(tab)));
        cx.run_until_parked();
    };
    alerts(&store, cx);
    clear(NotificationsTab::ForYou, cx);
    assert_eq!(left(cx), (0, 1, marks));
    alerts(&store, cx);
    clear(NotificationsTab::Activity, cx);
    assert_eq!(left(cx), (1, 0, marks));
    clear(NotificationsTab::Bookmarks, cx);
    assert_eq!(left(cx), (1, 0, 0));
}

fn labelled(entries: &[MenuEntry], label: &str) -> Option<(String, bool)> {
    entries.iter().find_map(|entry| match entry {
        MenuEntry::Item(item) if item.label == label => Some((item.id.to_string(), item.enabled)),
        _ => None,
    })
}

/// What a menu of the menu bar does for `label`, if it is there and enabled.
fn from_menu(store: &Entity<Store>, label: &str, cx: &mut VisualTestContext) -> Option<Cmd> {
    store.read_with(cx, |s, _| {
        (0..8).find_map(|index| {
            let mut table = Table::default();
            let voice = commands::VoiceMenu::default();
            let entries = commands::menu(
                index,
                s.settings(),
                s.workspace(),
                &voice,
                false,
                &mut table,
            );
            let (id, enabled) = labelled(&entries, label)?;
            table.get(&id).filter(|_| enabled)
        })
    })
}

#[gpui::test]
fn bookmarks_and_activity_open_their_own_tab(cx: &mut TestAppContext) {
    let mut settings = Settings::default();
    // `gpui-component` takes the default, Ctrl+Shift+I, for its inspector in debug builds.
    settings.shortcuts.insert(
        Action::Inbox.id().into(),
        Chord::new(
            Key::parse("U").expect("a key"),
            Mods::new(true, true, false),
        ),
    );
    let (shell, store, cx) = open(settings, cx);
    let tab = |cx: &mut VisualTestContext| {
        assert_eq!(current(&store, cx), NOTIFICATIONS_ID);
        shell.read_with(cx, |s, cx| {
            s.notifications_view().expect("open").read(cx).tab()
        })
    };
    // From the menu, with the page closed and with it open on another tab.
    for (label, wanted) in [
        ("Bookmarks…", NotificationsTab::Bookmarks),
        ("Activity…", NotificationsTab::Activity),
        ("Bookmarks…", NotificationsTab::Bookmarks),
    ] {
        let command = from_menu(&store, label, cx).expect("in the menu");
        run(&shell, command, cx);
        assert_eq!(tab(cx), wanted, "{label}");
    }
    // From the keyboard, with the page closed first.
    for (action, wanted) in [
        (Action::Inbox, NotificationsTab::Activity),
        (Action::Bookmarks, NotificationsTab::Bookmarks),
    ] {
        run(&shell, Cmd::Close(NOTIFICATIONS_ID.into()), cx);
        assert_ne!(current(&store, cx), NOTIFICATIONS_ID);
        let chord = store.read_with(cx, |s, _| action.chord(s.settings()));
        let keys = chord.to_string().to_lowercase().replace('+', "-");
        let keys: &'static str = Box::leak(keys.into_boxed_str());
        let stroke = Keystroke::parse(keys).expect("a key");
        cx.update(|window, cx| {
            window.focus(&shell.read(cx).focus.clone(), cx);
            window.draw(cx).clear(cx);
            window.dispatch_keystroke(stroke, cx);
        });
        cx.run_until_parked();
        assert_eq!(tab(cx), wanted, "{keys}");
    }
}

#[gpui::test]
fn pages_cannot_be_favorites(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let stars = |cx: &mut VisualTestContext| store.read_with(cx, |s, _| s.layout().stars.clone());
    let before = stars(cx);
    for page in [NOTIFICATIONS_ID, aaacord_types::FRIENDS_ID] {
        run(&shell, Cmd::Open(page.into()), cx);
        assert_eq!(current(&store, cx), page);
        assert!(from_menu(&store, "Toggle favorite", cx).is_none(), "{page}");
        store.read_with(cx, |s, _| {
            let mut table = Table::default();
            let entries = commands::tab_menu(&page.into(), s.workspace(), s.layout(), &mut table);
            assert!(!entries.is_empty());
            assert!(labelled(&entries, "Add favorite").is_none(), "{page}");
        });
        cx.update(|window, cx| window.focus(&shell.read(cx).focus.clone(), cx));
        press("ctrl-d", cx);
        run(&shell, Cmd::ToggleStar(page.into()), cx);
        assert_eq!(stars(cx), before, "{page}");
    }
    // A channel still can.
    run(&shell, Cmd::Open("studio/pixel-art".into()), cx);
    assert!(from_menu(&store, "Toggle favorite", cx).is_some());
    run(&shell, Cmd::Run(Action::Star), cx);
    assert_ne!(stars(cx), before);
}

fn resize(width: f32, height: f32, cx: &mut VisualTestContext) {
    cx.simulate_resize(gpui::size(px(width), px(height)));
    cx.run_until_parked();
    cx.update(|window, cx| {
        assert_eq!(window.viewport_size(), gpui::size(px(width), px(height)));
        window.draw(cx).clear(cx);
    });
}

#[gpui::test]
fn overlays_fit_in_the_smallest_window(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    run(&shell, Cmd::Open("studio/pixel-art".into()), cx);
    let guild = store.read_with(cx, |s, _| {
        let room = s.workspace().current().expect("a room");
        room.group_id.clone()
    });
    type Open = Box<dyn Fn(&mut Shell, &mut Window, &mut Context<Shell>)>;
    let (invite, nick, leave) = (guild.clone(), guild.clone(), guild);
    let overlays: Vec<(&str, Open)> = vec![
        ("accounts", Box::new(|s, w, cx| s.open_accounts(w, cx))),
        (
            "startup",
            Box::new(|s, w, cx| s.open_signin(crate::signin::SignInMode::Startup, w, cx)),
        ),
        (
            "add account",
            Box::new(|s, w, cx| s.open_signin(crate::signin::SignInMode::AddAccount, w, cx)),
        ),
        ("join", Box::new(|s, w, cx| s.open_join_server(w, cx))),
        (
            "invite",
            Box::new(move |s, w, cx| s.open_create_invite(invite.clone(), w, cx)),
        ),
        (
            "nickname",
            Box::new(move |s, w, cx| s.open_server_nickname(nick.clone(), w, cx)),
        ),
        (
            "leave",
            Box::new(move |s, _, cx| s.open_leave_server(leave.clone(), cx)),
        ),
        (
            "search",
            Box::new(|s, w, cx| s.open_search(crate::tools::SearchArea::LoadedMessages, w, cx)),
        ),
        ("threads", Box::new(|s, w, cx| s.open_threads(w, cx))),
        (
            "new thread",
            Box::new(|s, w, cx| s.open_create_thread(w, cx)),
        ),
        ("library", Box::new(|s, w, cx| s.open_media_library(w, cx))),
        (
            "lightbox",
            Box::new(|s, w, cx| {
                let item = crate::video::MediaItem::new(
                    "a",
                    "a.png",
                    crate::messages::parts::MediaKind::Picture,
                    crate::video::Location::Missing,
                );
                s.open_lightbox(vec![item], 0, Default::default(), w, cx);
            }),
        ),
    ];
    for (name, open) in overlays {
        for (width, height) in [(640., 420.), (1280., 800.)] {
            cx.update(|window, cx| shell.update(cx, |s, cx| open(s, window, cx)));
            resize(width, height, cx);
            resize(width, height, cx);
            let bounds = cx.debug_bounds("modal").unwrap_or_else(|| panic!("{name}"));
            assert!(bounds.left() >= px(8.), "{name} {bounds:?}");
            assert!(bounds.right() <= px(width - 8.), "{name} {bounds:?}");
            // Below the title bar, which closes and moves the window. On Linux the window
            // manager draws it outside this area.
            let title = if cfg!(target_os = "linux") { 8. } else { 30. };
            assert!(bounds.top() >= px(title), "{name} {bounds:?}");
            assert!(bounds.bottom() <= px(height - 8.), "{name} {bounds:?}");
            assert!(bounds.size.height >= px(140.), "{name} {bounds:?}");
            // A form that is taller than the room for it scrolls, down to its last control.
            if let Some(scroll) = cx.debug_bounds("modal-scroll") {
                assert!(scroll.bottom() <= bounds.bottom(), "{name} {scroll:?}");
                assert!(scroll.size.height >= px(138.), "{name} {scroll:?}");
            }
            // The way out of signing in is never below the fold.
            if matches!(name, "startup" | "add account") {
                let bar = cx.debug_bounds("signin-bar").expect(name);
                assert!(bar.bottom() <= bounds.bottom(), "{name} {bar:?}");
                assert!(bar.size.height >= px(24.), "{name} {bar:?}");
            }
            cx.update(|_, cx| {
                shell.update(cx, |s, cx| {
                    s.modal = None;
                    cx.notify();
                })
            });
            cx.run_until_parked();
        }
    }
}

#[gpui::test]
fn escape_closes_the_thread_overlays(cx: &mut TestAppContext) {
    let (shell, _, cx) = open(Settings::default(), cx);
    run(&shell, Cmd::Open("studio/pixel-art".into()), cx);
    let shown = |cx: &mut VisualTestContext| {
        shell.read_with(cx, |s, _| match &s.modal {
            Some(ModalOverlay::ThreadDrawer(..)) => "drawer",
            Some(ModalOverlay::CreateThread(..)) => "create",
            Some(_) => "other",
            None => "",
        })
    };
    // Straight after opening, with the caret in the first field.
    cx.update(|window, cx| shell.update(cx, |s, cx| s.open_threads(window, cx)));
    assert_eq!(shown(cx), "drawer");
    press("escape", cx);
    assert_eq!(shown(cx), "");
    cx.update(|window, cx| shell.update(cx, |s, cx| s.open_create_thread(window, cx)));
    assert_eq!(shown(cx), "create");
    // An open list takes the first Escape.
    let archive = shell.read_with(cx, |s, cx| match &s.modal {
        Some(ModalOverlay::CreateThread(dialog, _)) => dialog.read(cx).archive_list().clone(),
        _ => unreachable!(),
    });
    cx.update(|window, cx| {
        window.focus(&gpui::Focusable::focus_handle(archive.read(cx), cx), cx);
        archive.update(cx, |list, cx| list.set_open(true, cx));
    });
    press("escape", cx);
    assert!(!archive.read_with(cx, |list, _| list.is_open()));
    assert_eq!(shown(cx), "create");
    press("escape", cx);
    assert_eq!(shown(cx), "");

    // The control that had the keyboard is gone, so the window has it.
    cx.update(|window, cx| {
        shell.update(cx, |s, cx| s.open_threads(window, cx));
        window.focus(&shell.read(cx).focus.clone(), cx);
    });
    press("escape", cx);
    assert_eq!(shown(cx), "");
}

#[gpui::test]
fn keybinds_fit_in_the_narrowest_preferences(cx: &mut TestAppContext) {
    init(cx);
    let mut settings = Settings::default();
    let long = Chord {
        mods: Mods::new(true, true, true),
        key: Key::parse("F8").expect("a key"),
        ..Default::default()
    };
    settings
        .shortcuts
        .insert(Action::MuteVoice.id().into(), long);
    let store = cx.new(|_| Store::demo(settings, None));
    let center = cx.new(|_| crate::calls::CallCenter::default());
    store.update(cx, |s, cx| s.attach_calls(center, cx));
    let (prefs, cx) = cx.add_window_view(|window, cx| Preferences::new(store, window, cx));
    cx.update(|window, cx| {
        prefs.update(cx, |p, cx| {
            p.show_page(PreferencesPage::Voice, window, cx);
        });
    });
    for _ in 0..2 {
        resize(655., 900., cx);
    }
    let group = cx.debug_bounds("voice-keybinds").expect("the group");
    for row in ["voice-keybind-mute", "voice-keybind-deafen"] {
        let bounds = |id: String, cx: &mut VisualTestContext| {
            let id: &'static str = Box::leak(id.into_boxed_str());
            cx.debug_bounds(id).expect(id)
        };
        let chord = bounds(row.into(), cx);
        let reset = bounds(format!("{row}-reset"), cx);
        assert!(chord.right() <= reset.left(), "{row} {chord:?} {reset:?}");
        assert!(
            reset.right() <= group.right() - px(9.),
            "{row} {reset:?} {group:?}"
        );
        assert!(chord.size.width >= px(80.), "{row} {chord:?}");
        assert!(chord.size.height <= px(26.), "{row} {chord:?}");
    }
    assert!(group.size.height <= px(112.), "two lines a row: {group:?}");
}
