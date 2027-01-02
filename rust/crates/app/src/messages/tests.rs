//! Conversation behaviour against the offline demo store.

use super::{parts::Part, *};
use crate::{chat_list::ChatList, media};
use aaacord_net::api::EmojiFrecencyEntry;
use aaacord_state::Settings;
use aaacord_types::{Attachment, Component, Embed, Media, Post, Sticker};
use chrono::{DateTime, TimeZone};
use gpui::{TestAppContext, VisualTestContext};
use std::path::PathBuf;

const ROOM: &str = "studio/pixel-art";
const GIF: &str = "https://media.tenor.com/abc/secret-cat.gif";

struct Fixture<'a> {
    store: Entity<Store>,
    view: Entity<Conversation>,
    cx: &'a mut VisualTestContext,
}

fn at(second: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2026, 12, 23, 14, 5, second).unwrap()
}

fn post(id: &str, text: &str) -> Post {
    let mut post = Post::new(id, "nico", "nico", text, at(0));
    post.synthetic = true;
    post
}

/// A real file for the "is it drawn" checks.
fn picture(name: &str) -> PathBuf {
    let folder = std::env::temp_dir().join("aaacord-message-tests");
    std::fs::create_dir_all(&folder).unwrap();
    let path = folder.join(name);
    image::RgbaImage::from_pixel(8, 8, image::Rgba([20, 40, 60, 255]))
        .save(&path)
        .unwrap();
    path
}

fn file(id: &str, name: &str, url: &str) -> Attachment {
    Attachment {
        id: id.into(),
        name: name.into(),
        url: url.into(),
        content_type: "image/png".into(),
        width: 80,
        height: 40,
        ..Default::default()
    }
}

/// Opens a conversation of exactly `posts` in the demo's art room.
fn open<'a>(posts: Vec<Post>, cx: &'a mut TestAppContext) -> Fixture<'a> {
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::init(cx);
        crate::theme::install(cx, Default::default(), false);
        crate::chat_list::init(cx);
    });
    store.update(cx, |store, cx| {
        store.edit([], cx, |space, _| {
            let room = space.room_mut(ROOM).expect("the art room");
            room.messages.clear();
            for post in posts {
                room.add(post);
            }
        })
    });
    let shared = store.clone();
    let (view, cx) =
        cx.add_window_view(|window, cx| Conversation::new(shared, ROOM.into(), window, cx));
    draw(cx);
    Fixture { store, view, cx }
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

impl Fixture<'_> {
    fn list(&mut self) -> Entity<ChatList> {
        self.cx.read(|cx| self.view.read(cx).list().clone())
    }

    fn ids(&mut self) -> Vec<String> {
        let list = self.list();
        self.cx
            .read(|cx| list.read(cx).ids().map(ToString::to_string).collect())
    }

    fn row(&mut self, id: &str) -> ChatMessage {
        let list = self.list();
        self.cx.read(|cx| {
            let list = list.read(cx);
            let index = list.index_of(id).expect("a row");
            list.message(index).expect("a row").clone()
        })
    }

    fn spoken(&mut self, id: &str) -> String {
        let list = self.list();
        self.cx.read(|cx| list.read(cx).spoken(id).expect("a row"))
    }

    fn change(&mut self, change: MessageChange, edit: impl FnOnce(&mut Room)) {
        let event = StoreEvent::Messages {
            room: ROOM.into(),
            change,
        };
        self.store.update(self.cx, |store, cx| {
            store.edit([event], cx, |space, _| {
                edit(space.room_mut(ROOM).expect("the art room"))
            })
        });
        draw(self.cx);
    }

    fn act(&mut self, id: &str, action: &str) {
        let id: Id = id.into();
        let view = self.view.clone();
        self.cx.update(|window, cx| {
            view.update(cx, |view, cx| {
                view.act(&id, action, Point::default(), window, cx)
            })
        });
        draw(self.cx);
    }

    fn clipboard(&mut self) -> String {
        self.cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .unwrap_or_default()
    }

    fn requested(&mut self, path: &std::path::Path) -> bool {
        let source = media::Source::file(path.to_str().unwrap()).expect("a local file");
        self.cx.read(|cx| media::requested(&source, cx))
    }
}

#[gpui::test]
fn a_spoiled_file_is_not_drawn_named_or_copied_until_revealed(cx: &mut TestAppContext) {
    let path = picture("SPOILER_secret-ending.png");
    let mut message = post("100", "look");
    message.attachments = vec![file(
        "7",
        "SPOILER_secret-ending.png",
        path.to_str().unwrap(),
    )];
    let mut fixture = open(vec![message], cx);

    assert!(!fixture.requested(&path), "the hidden picture was loaded");
    let spoken = fixture.spoken("100");
    assert!(spoken.contains("Spoiler"), "{spoken}");
    assert!(!spoken.contains("secret"), "{spoken}");
    fixture.act("100", "copy");
    assert_eq!(fixture.clipboard(), "look");

    let list = fixture.list();
    assert!(fixture.cx.read(|cx| list.read(cx).is_covered("100", cx)));
    let Part::Hidden { key, label, .. } = fixture.row("100").parts[0].clone() else {
        panic!("the file is not behind a cover");
    };
    assert_eq!(label, "Reveal spoiler image");
    list.update(fixture.cx, |list, cx| {
        list.open_cover("100".into(), key, cx)
    });
    draw(fixture.cx);
    assert!(
        fixture.requested(&path),
        "the revealed picture was not loaded"
    );
    assert!(fixture.spoken("100").contains("SPOILER_secret-ending.png"));
    fixture.act("100", "copy");
    assert!(fixture.clipboard().contains("SPOILER_secret-ending.png"));
}

/// Everything a row would show or say without any cover opened.
fn in_the_open(row: &ChatMessage) -> String {
    let mut text = row.body.copy(0..row.body.len(), &Default::default());
    parts::spoken(&row.parts, &|_| false, &mut text);
    text
}

#[gpui::test]
fn links_inside_spoilers_stay_hidden_in_every_form(cx: &mut TestAppContext) {
    let gif = post("100", &format!("||{GIF}||"));
    let mut card = post("101", "||https://example.invalid/secret-page||");
    card.embeds = vec![Embed {
        kind: "article".into(),
        title: "Secret title".into(),
        url: "https://example.invalid/secret-page".into(),
        ..Default::default()
    }];
    let mut gifv = post("102", &format!("||{GIF}||"));
    gifv.embeds = vec![Embed {
        kind: "gifv".into(),
        url: GIF.into(),
        video: Some(Media {
            url: "https://media.tenor.com/abc/secret-cat.mp4".into(),
            width: 200,
            height: 100,
            ..Default::default()
        }),
        ..Default::default()
    }];
    let mut component = post("103", "");
    component.flags = Post::FLAG_COMPONENTS_V2;
    component.components = vec![Component {
        kind: 17,
        spoiler: true,
        text: "Secret plans".into(),
        ..Default::default()
    }];
    let mut fixture = open(vec![gif, card, gifv, component], cx);

    for id in ["100", "101", "102", "103"] {
        let row = fixture.row(id);
        let shown = in_the_open(&row);
        for secret in ["secret", "Secret"] {
            assert!(!shown.contains(secret), "{id}: {shown}");
            assert!(!fixture.spoken(id).contains(secret), "{id}");
        }
        assert!(
            matches!(row.parts.first(), Some(Part::Hidden { .. })),
            "{id}: {:?}",
            row.parts
        );
        // No media outside a cover.
        assert!(
            row.parts
                .iter()
                .all(|part| matches!(part, Part::Hidden { .. })),
            "{id}: {:?}",
            row.parts
        );
        fixture.act(id, "copy");
        assert!(!fixture.clipboard().contains("secret"), "{id}");
    }
}

#[gpui::test]
fn replies_to_a_spoiled_file_give_nothing_away(cx: &mut TestAppContext) {
    let mut target = post("100", "");
    target.attachments = vec![file("7", "SPOILER_ending.png", "")];
    let mut reply = post("101", "wow");
    reply.reply_to = Some("100".into());
    reply.quote = Some("nico   SPOILER_ending.png".into());
    let mut fixture = open(vec![target, reply], cx);
    let text = fixture.row("101").reply.expect("a reply line").text;
    assert_eq!(&*text, "nico   Contains a spoiler");
}

#[gpui::test]
fn events_change_only_their_rows(cx: &mut TestAppContext) {
    let posts = (100..160)
        .map(|n| post(&n.to_string(), &format!("message {n}")))
        .collect();
    let mut fixture = open(posts, cx);
    assert_eq!(fixture.ids().len(), 60);
    let list = fixture.list();
    assert!(fixture.cx.read(|cx| list.read(cx).is_following()));

    fixture.change(MessageChange::Added("160".into()), |room| {
        room.add(post("160", "newest"));
    });
    assert_eq!(fixture.ids().last().map(String::as_str), Some("160"));
    assert!(fixture.cx.read(|cx| list.read(cx).is_following()));

    fixture.change(MessageChange::Updated("160".into()), |room| {
        let mut changed = post("160", "changed");
        changed.edited = true;
        room.update(changed);
    });
    let row = fixture.row("160");
    assert_eq!(row.body.text(), "changed");
    assert!(row.edited);

    fixture.change(MessageChange::Removed("130".into()), |room| {
        room.remove("130");
    });
    assert!(!fixture.ids().contains(&"130".to_string()));
    assert_eq!(fixture.ids().len(), 60);

    // Older history arrives while the reader is up the list: the view stays put.
    list.update(fixture.cx, |list, cx| list.jump_to("120", cx));
    draw(fixture.cx);
    let top = |fixture: &mut Fixture| {
        fixture.cx.read(|cx| {
            let list = list.read(cx);
            let offset = list.list_state().logical_scroll_top();
            (
                list.message(offset.item_ix).map(|m| m.id.to_string()),
                offset.offset_in_item,
            )
        })
    };
    let before = top(&mut fixture);
    fixture.change(MessageChange::Prepended, |room| {
        for n in 50..70 {
            room.add(post(&n.to_string(), "older"));
        }
    });
    assert_eq!(fixture.ids().len(), 80);
    assert_eq!(fixture.ids()[0], "50");
    assert_eq!(top(&mut fixture), before);

    // New messages do not move a reader who is up the list.
    fixture.change(MessageChange::Added("161".into()), |room| {
        room.add(post("161", "later"));
    });
    assert_eq!(top(&mut fixture), before);

    fixture.change(MessageChange::Reset, |room| {
        room.messages.clear();
        room.add(post("200", "fresh"));
    });
    assert_eq!(fixture.ids(), ["200"]);
}

#[gpui::test]
fn settings_shape_the_rows(cx: &mut TestAppContext) {
    let mut message = post("100", "**bold** <t:0:R>");
    message.reactions = vec![aaacord_types::Reaction {
        name: "🔥".into(),
        id: None,
        animated: false,
        count: 2,
        mine: false,
    }];
    message.nickname = Some("Nick".into());
    let mut fixture = open(vec![message], cx);
    let row = fixture.row("100");
    assert_eq!(&*row.author, "Nick");
    assert_eq!(row.reactions.len(), 1);
    assert!(row.body.text().starts_with("bold "));
    assert!(
        fixture
            .cx
            .read(|cx| { fixture.view.read(cx).relative.contains("100") })
    );

    fixture.store.update(fixture.cx, |store, cx| {
        store.configure(cx, |settings| {
            settings.nicknames = false;
            settings.show_reactions = false;
            settings.markdown = false;
            settings.timestamps = false;
        })
    });
    draw(fixture.cx);
    let row = fixture.row("100");
    assert_eq!(&*row.author, "nico");
    assert!(row.reactions.is_empty());
    assert!(row.body.text().starts_with("**bold** "));
    assert!(row.time.is_empty());
}

#[gpui::test]
fn menu_actions_work_offline(cx: &mut TestAppContext) {
    let mine = {
        let mut mine = post("101", "my words");
        mine.user_id = "demo".into();
        mine
    };
    let mut fixture = open(vec![post("100", "hello"), mine], cx);
    let room = |fixture: &mut Fixture, read: fn(&Room) -> bool| {
        fixture
            .cx
            .read(|cx| read(fixture.store.read(cx).room(ROOM).unwrap()))
    };

    fixture.act("100", "reply");
    assert!(room(&mut fixture, |room| room
        .reply
        .as_ref()
        .is_some_and(|post| &*post.id == "100")));
    fixture.act("101", "edit");
    assert!(room(&mut fixture, |room| room.draft == "my words"
        && room.reply.is_none()));

    fixture.act("100", "react:🔥");
    let reactions = fixture.row("100").reactions;
    assert_eq!((reactions[0].count, reactions[0].mine), (1, true));
    fixture.act("100", "react:🔥");
    assert!(fixture.row("100").reactions.is_empty());

    fixture.act("100", "bookmark");
    let saved = |fixture: &mut Fixture| {
        fixture
            .cx
            .read(|cx| fixture.store.read(cx).layout().bookmarks.len())
    };
    assert_eq!(saved(&mut fixture), 1);
    fixture.act("100", "bookmark");
    assert_eq!(saved(&mut fixture), 0);

    fixture.act("100", "unread");
    assert!(room(&mut fixture, |room| room.unread == 2));
    fixture.act("100", "id");
    assert_eq!(fixture.clipboard(), "100");
    fixture.act("100", "pin");
    assert!(fixture.row("100").pinned);
}

#[gpui::test]
fn deleting_follows_the_message_log(cx: &mut TestAppContext) {
    let mut reply = post("101", "yes");
    reply.reply_to = Some("100".into());
    reply.quote = Some("nico   hello".into());
    let mut fixture = open(vec![post("100", "hello"), reply, post("102", "bye")], cx);
    let view = fixture.view.clone();
    let delete = |fixture: &mut Fixture, id: &str| {
        view.update(fixture.cx, |view, cx| view.delete(&id.into(), cx));
        draw(fixture.cx);
    };

    delete(&mut fixture, "100");
    assert_eq!(fixture.ids(), ["101", "102"]);
    let quote = fixture.row("101").reply.expect("the reply line").text;
    assert_eq!(&*quote, "Original message deleted");

    fixture.store.update(fixture.cx, |store, cx| {
        store.configure(cx, |settings| settings.message_log = true)
    });
    delete(&mut fixture, "102");
    let row = fixture.row("102");
    assert!(row.deleted);
    assert!(row.parts.is_empty());
}

#[gpui::test]
fn attachments_stickers_and_components_become_rows(cx: &mut TestAppContext) {
    let mut files = post("100", "");
    files.attachments = vec![Attachment {
        name: "clipboard.png".into(),
        size: 2,
        ..Default::default()
    }];
    files.stickers = vec![Sticker {
        name: "Wave".into(),
        format: 3,
        ..Default::default()
    }];
    let mut app = post("101", "");
    app.components = vec![Component {
        kind: 1,
        children: vec![
            Component {
                kind: 2,
                style: 1,
                text: "Vote".into(),
                custom_id: "vote".into(),
                ..Default::default()
            },
            Component {
                kind: 2,
                style: 5,
                text: "Docs".into(),
                url: "https://example.invalid/docs".into(),
                ..Default::default()
            },
        ],
        ..Default::default()
    }];
    let mut fixture = open(vec![files, app], cx);
    let parts = fixture.row("100").parts;
    assert!(
        matches!(&parts[0], Part::File(file) if &*file.note == "2 B" && file.link.is_none()),
        "{parts:?}"
    );
    assert!(matches!(&parts[1], Part::Note(note) if &**note == "Lottie sticker · Wave"));
    let parts = fixture.row("101").parts;
    let Part::Controls(controls) = &parts[0] else {
        panic!("{parts:?}");
    };
    // Nothing interactive works offline except links.
    assert!(controls[0].link.is_none());
    assert!(controls[1].link.is_some());
}

#[gpui::test]
fn invite_cards_cover_all_button_states_and_refresh_selectively(cx: &mut TestAppContext) {
    use crate::messages::parts::{InviteAction, InviteButton};
    use aaacord_directory::presence::{Activity, Presence, Status};
    use aaacord_types::activity::{ActivityInvite, InviteKind, OwnActivity, flag, kind};

    let make_invite = |id: &str,
                       user_id: &str,
                       kind: InviteKind,
                       party_id: &str,
                       app: Option<&str>,
                       name: &str| {
        let mut p = Post::new(id, user_id, user_id, "", at(0));
        p.synthetic = true;
        p.invite = Some(ActivityInvite {
            kind,
            party_id: party_id.into(),
            app_id: app.map(Into::into),
            name: name.into(),
            icon: "".into(),
        });
        p
    };

    let join_post = make_invite(
        "201",
        "mika",
        InviteKind::Join,
        "party-1",
        Some("1001"),
        "Pixel Workshop",
    );
    let listen_post = make_invite("202", "nico", InviteKind::Listen, "spotify:nico", None, "");
    let req_post = make_invite(
        "203",
        "tess",
        InviteKind::Request,
        "party-own",
        Some("2002"),
        "",
    );
    let own_join = make_invite(
        "204",
        aaacord_types::DEMO_ID,
        InviteKind::Join,
        "party-own",
        Some("2002"),
        "My Game",
    );
    let own_req = make_invite(
        "205",
        aaacord_types::DEMO_ID,
        InviteKind::Request,
        "party-1",
        Some("1001"),
        "Pixel Workshop",
    );

    let mut fixture = open(
        vec![join_post, listen_post, req_post, own_join, own_req],
        cx,
    );

    // Seed presences and own activities.
    fixture.store.update(fixture.cx, |store, cx| {
        store.live_mut().presences.insert(
            "mika".into(),
            Presence {
                status: Status::Online,
                activities: vec![Activity {
                    kind: kind::PLAYING,
                    name: "Pixel Workshop".into(),
                    application_id: "1001".into(),
                    party_id: "party-1".into(),
                    party_size: Some((2, 4)),
                    flags: flag::JOIN,
                    ..Activity::default()
                }],
                ..Presence::default()
            },
        );
        store.live_mut().presences.insert(
            "nico".into(),
            Presence {
                status: Status::Online,
                activities: vec![Activity {
                    kind: kind::LISTENING,
                    name: "Spotify".into(),
                    party_id: "spotify:nico".into(),
                    sync_id: "track-1".into(),
                    flags: flag::SYNC,
                    ..Activity::default()
                }],
                ..Presence::default()
            },
        );
        store.live_mut().own_activities = vec![OwnActivity {
            app_id: Some("2002".into()),
            name: "Co-op Arena".into(),
            party_id: "party-own".into(),
            party_size: Some((1, 4)),
            join_secret: "secret".into(),
            ..OwnActivity::default()
        }];
        cx.emit(StoreEvent::Social);
    });
    draw(fixture.cx);

    let invite_part = |fixture: &mut Fixture, id: &str| match &fixture.row(id).parts[0] {
        Part::Invite(card) => card.clone(),
        other => panic!("expected invite card, got {other:?}"),
    };

    // Empty message text stays empty (no blank body line).
    assert!(fixture.row("201").body.is_empty());

    // Join active with party size.
    let c = invite_part(&mut fixture, "201");
    assert_eq!(c.subtitle, "Game invite");
    assert_eq!(&*c.title, "Pixel Workshop");
    assert_eq!(c.party.as_deref(), Some("2 of 4"));
    assert_eq!(
        c.button,
        InviteButton::Active {
            label: "Join".into(),
            action: InviteAction::Join {
                user_id: "mika".into(),
                app_id: "1001".into(),
            },
        }
    );

    // Listen active with Spotify fallback title.
    let c = invite_part(&mut fixture, "202");
    assert_eq!(c.subtitle, "Listen along");
    assert_eq!(&*c.title, "Spotify");
    assert_eq!(
        c.button,
        InviteButton::Active {
            label: "Listen along".into(),
            action: InviteAction::ListenAlong {
                user_id: "nico".into(),
            },
        }
    );

    // Request active when own_activities has a matching joinable activity.
    let c = invite_part(&mut fixture, "203");
    assert_eq!(c.subtitle, "Wants to join");
    assert_eq!(&*c.title, "Co-op Arena");
    assert_eq!(
        c.button,
        InviteButton::Active {
            label: "Invite".into(),
            action: InviteAction::Invite {
                app_id: "2002".into(),
            },
        }
    );

    // Own messages have muted status labels.
    assert_eq!(
        invite_part(&mut fixture, "204").button,
        InviteButton::Muted("Invite sent".into())
    );
    assert_eq!(
        invite_part(&mut fixture, "205").button,
        InviteButton::Muted("Request sent".into())
    );

    // Full party, listening Stop, and Ended request.
    fixture.store.update(fixture.cx, |store, cx| {
        store
            .live_mut()
            .presences
            .get_mut("mika")
            .unwrap()
            .activities[0]
            .party_size = Some((4, 4));
        store.live_mut().listening = Some("nico".into());
        store.live_mut().own_activities.clear();
        cx.emit(StoreEvent::Social);
    });
    draw(fixture.cx);
    assert_eq!(
        invite_part(&mut fixture, "201").button,
        InviteButton::Disabled("Full".into())
    );
    assert_eq!(
        invite_part(&mut fixture, "202").button,
        InviteButton::Active {
            label: "Stop".into(),
            action: InviteAction::StopListening,
        }
    );
    assert_eq!(
        invite_part(&mut fixture, "203").button,
        InviteButton::Muted("Ended".into())
    );

    // Already joined when own_activities shares party_id; Ended when presence clears.
    fixture.store.update(fixture.cx, |store, cx| {
        store.live_mut().own_activities = vec![OwnActivity {
            party_id: "party-1".into(),
            ..OwnActivity::default()
        }];
        store.live_mut().listening = None;
        store.live_mut().presences.remove("nico");
        cx.emit(StoreEvent::Social);
    });
    draw(fixture.cx);
    assert_eq!(
        invite_part(&mut fixture, "201").button,
        InviteButton::Disabled("Joined".into())
    );
    assert_eq!(
        invite_part(&mut fixture, "202").button,
        InviteButton::Muted("Ended".into())
    );

    // Clicking in demo mode emits a harmless notice.
    let notices = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = notices.clone();
    fixture.cx.update(|_, cx| {
        cx.subscribe(&fixture.view, move |_, event: &ConversationEvent, _| {
            if let ConversationEvent::Notice(text) = event {
                log.borrow_mut().push(text.to_string());
            }
        })
        .detach();
    });
    fixture.view.update(fixture.cx, |view, cx| {
        view.handle_invite_action(
            "201".into(),
            InviteAction::Join {
                user_id: "mika".into(),
                app_id: "1001".into(),
            },
            cx,
        );
    });
    fixture.cx.run_until_parked();
    assert_eq!(
        notices.borrow().as_slice(),
        ["Activity invites are unavailable in the demo."]
    );
}

#[gpui::test]
fn social_updates_do_not_rebuild_rooms_without_invites(cx: &mut TestAppContext) {
    let fixture = open(vec![post("100", "plain message")], cx);
    let before = fixture
        .cx
        .read(|cx| fixture.view.read(cx).invite_rebuilds());
    fixture.store.update(fixture.cx, |_, cx| {
        cx.emit(StoreEvent::Social);
    });
    fixture.cx.run_until_parked();
    let after = fixture
        .cx
        .read(|cx| fixture.view.read(cx).invite_rebuilds());
    assert_eq!(
        before, after,
        "rooms without invite messages must not rebuild on Social events"
    );
}

fn quick_tokens(store: &Store) -> Vec<String> {
    let ranked = store.quick_react_emojis(None, 16);
    ranked.into_iter().map(|entry| entry.token).collect()
}

#[gpui::test]
fn reaction_menu_ranks_favorites_then_reactions_then_filler(cx: &mut TestAppContext) {
    let message = post("100", "hello");
    let fixture = open(vec![message.clone()], cx);
    fixture.store.read_with(fixture.cx, |s, _| {
        assert_eq!(
            quick_tokens(s),
            ["💯", "👍", "👎", "❤️", "☝️", "👀", "😩", "😆", "✅", "❌"]
        );
    });
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let used = |key: &str, total_uses, days_ago: u64| EmojiFrecencyEntry {
        key: key.into(),
        total_uses,
        recent_uses: vec![now - days_ago * 86_400_000],
        ..Default::default()
    };
    fixture.store.update(fixture.cx, |store, cx| {
        let synced = &mut store.live_mut().emoji_frecency;
        synced.favorite_emojis = vec!["sparkles".into(), "wink".into()];
        synced.reaction_frecency = vec![
            used("eyes", 10, 0),
            used("slight_smile", 90, 0),
            used("sob", 100, 100),
            EmojiFrecencyEntry {
                key: "tada".into(),
                total_uses: 50,
                ..Default::default()
            },
        ];
        synced.emoji_frecency = vec![used("fire", 3, 0), used("stuck_out_tongue", 9, 0)];
        store.configure(cx, |s| {
            s.emoji_usage.extend([
                ("💜".into(), 8),
                ("💀".into(), 12),
                ("😭".into(), 10),
                ("😄".into(), 50),
                ("😦".into(), 40),
            ]);
            s.emoji_favorites = vec!["🐱".into()];
        });
    });
    let entries = fixture
        .cx
        .read(|cx| fixture.view.read(cx).menu_entries(&message, cx));
    let [
        MenuEntry::QuickBar(buttons),
        MenuEntry::Item(add),
        MenuEntry::Item(reply),
        ..,
    ] = entries.as_slice()
    else {
        panic!("missing reaction menu")
    };
    assert_eq!(
        buttons.iter().map(|b| b.label.as_ref()).collect::<Vec<_>>(),
        [":sparkles:", ":cat:", ":sob:", ":eyes:"]
    );
    assert_eq!(buttons[0].id, "react:✨");
    assert_eq!(add.label, "Add Reaction");
    assert_eq!(add.glyph, Some(glyph::EMOJI));
    assert!(add.enabled && add.activate_on_click);
    assert_eq!(reply.label, "Reply");
    assert_eq!(add.submenu.len(), 14);
    let more: Vec<_> = add.submenu[..12]
        .iter()
        .map(|entry| match entry {
            MenuEntry::Item(item) if item.icon.is_some() => item.id.as_ref(),
            _ => panic!("not an emoji row"),
        })
        .collect();
    assert_eq!(
        more,
        [
            "🔥", "💀", "💜", "💯", "👍", "👎", "❤️", "☝️", "😩", "😆", "✅", "❌"
        ]
        .map(|token| format!("react:{token}"))
    );
    assert!(matches!(add.submenu[12], MenuEntry::Separator));
    assert!(
        matches!(&add.submenu[13], MenuEntry::Item(item) if item.id=="emoji" && item.label=="View More")
    );

    // This session's reactions count as uses: 👀 passes 😭, and 🎉 joins behind it.
    fixture.store.update(fixture.cx, |s, cx| {
        s.record_reaction_use("👀", false, cx);
        assert_eq!(quick_tokens(s)[..4], ["✨", "🐱", "😭", "👀"]);
        s.record_reaction_use("👀", false, cx);
        s.record_reaction_use("🎉", false, cx);
        assert_eq!(quick_tokens(s)[..6], ["✨", "🐱", "👀", "😭", "🎉", "🔥"]);
    });

    fixture.store.update(fixture.cx, |s, cx| {
        s.edit([], cx, |space, _| {
            space.room_mut(ROOM).unwrap().channel.access.react = false;
        })
    });
    let entries = fixture
        .cx
        .read(|cx| fixture.view.read(cx).menu_entries(&message, cx));
    assert!(
        matches!(&entries[0],MenuEntry::Item(item) if item.label=="Add Reaction" && !item.enabled)
    );
    assert!(!entries.iter().any(|e| matches!(e, MenuEntry::QuickBar(_))));
}

#[gpui::test]
fn quick_reaction_clicks_toggle_and_add_reaction_opens_the_picker(cx: &mut TestAppContext) {
    let mut fixture = open(vec![post("100", "hello")], cx);
    let click = |fixture: &mut Fixture, y| {
        fixture.cx.update(|window, cx| {
            fixture.view.update(cx, |view, cx| {
                view.open_menu_for("100", gpui::point(px(10.), px(10.)), window, cx);
            })
        });
        draw(fixture.cx);
        fixture
            .cx
            .simulate_click(gpui::point(px(38.), px(y)), gpui::Modifiers::none());
        draw(fixture.cx);
    };
    click(&mut fixture, 38.);
    assert_eq!(&*fixture.row("100").reactions[0].emoji, "💯");
    click(&mut fixture, 38.);
    assert!(fixture.row("100").reactions.is_empty());
    fixture.store.read_with(fixture.cx, |s, _| {
        assert_eq!(s.settings().emoji_usage["💯"], 1);
        assert_eq!(s.live().local_reactions["💯"].len(), 1);
    });
    click(&mut fixture, 72.);
    assert!(
        fixture
            .view
            .read_with(fixture.cx, |v, _| v.picker.is_some() && v.menu.is_none())
    );
}

#[gpui::test]
fn custom_quick_reactions_use_the_guild_name_and_animation(cx: &mut TestAppContext) {
    let mut fixture = open(vec![post("100", "hello")], cx);
    fixture.store.update(fixture.cx, |s, cx| {
        s.edit([], cx, |space, _| {
            let group = space.room(ROOM).unwrap().group_id.clone();
            space
                .group_mut(&group)
                .unwrap()
                .emojis
                .push(aaacord_types::CustomEmoji {
                    id: "234567890123456789".into(),
                    name: "party".into(),
                    animated: true,
                });
        });
        s.configure(cx, |s| {
            s.emoji_favorites = vec!["<:old:234567890123456789>".into(), "<:still:123>".into()]
        });
    });
    let entries = fixture.cx.read(|cx| {
        fixture
            .view
            .read(cx)
            .menu_entries(&post("100", "hello"), cx)
    });
    let MenuEntry::QuickBar(buttons) = &entries[0] else {
        panic!("missing buttons")
    };
    assert_eq!(buttons[0].id, "react:<a:party:234567890123456789>");
    assert!(matches!(&buttons[0].icon,MenuIcon::CustomEmoji(custom) if custom.animated));
    fixture.act("100", &buttons[1].id);
    fixture.act("100", "react:<:party:234567890123456789>");
    fixture.store.read_with(fixture.cx, |s, _| {
        let message = s.room(ROOM).unwrap().message("100").unwrap();
        assert_eq!(message.reactions[0].id.as_deref(), Some("123"));
        assert!(!message.reactions[0].animated);
        assert!(message.reactions[1].animated);
        assert_eq!(s.settings().emoji_usage["<a:party:234567890123456789>"], 1);
    });
    fixture.act("100", &buttons[0].id);
    assert_eq!(fixture.row("100").reactions.len(), 1);
}

#[gpui::test]
fn discords_numeric_names_are_emoji_not_server_ids(cx: &mut TestAppContext) {
    let fixture = open(Vec::new(), cx);
    let now = chrono::Utc::now().timestamp_millis() as u64;
    let used = |key: &str, total_uses| EmojiFrecencyEntry {
        key: key.into(),
        total_uses,
        recent_uses: vec![now; 2],
        ..Default::default()
    };
    fixture.store.update(fixture.cx, |s, cx| {
        s.live_mut().emoji_frecency.favorite_emojis = vec!["100".into(), "1234".into()];
        assert_eq!(quick_tokens(s)[..2], ["💯", "🔢"]);

        let synced = &mut s.live_mut().emoji_frecency;
        synced.favorite_emojis.clear();
        synced.reaction_frecency = vec![used("eyes", 5), used("100", 4)];
        assert_eq!(quick_tokens(s)[..2], ["👀", "💯"]);
        // One use here only passes 👀 when added to the synced ones.
        s.record_reaction_use("💯", false, cx);
        assert_eq!(quick_tokens(s)[..2], ["💯", "👀"]);
    });
}

#[gpui::test]
fn reacting_goes_by_what_the_message_already_has(cx: &mut TestAppContext) {
    let mut message = post("100", "hello");
    message.reactions = vec![Reaction {
        name: "❤".into(),
        id: None,
        animated: false,
        count: 1,
        mine: false,
    }];
    let mut gone = post("200", "gone");
    gone.deleted = true;
    let mut fixture = open(vec![message, gone], cx);
    let heart = |fixture: &mut Fixture| {
        fixture.store.read_with(fixture.cx, |s, _| {
            let message = s.room(ROOM).unwrap().message("100").unwrap();
            let [reaction] = message.reactions.as_slice() else {
                panic!("one reaction")
            };
            assert_eq!(&*reaction.name, "❤");
            (reaction.count, reaction.mine)
        })
    };

    // Clicking what is there counts for this session, not as Frequently Used.
    fixture.cx.update(|window, cx| {
        fixture.view.update(cx, |view, cx| {
            let list = view.list().clone();
            let event = ChatEvent::ToggleReaction {
                id: "100".into(),
                index: 0,
            };
            view.list_event(&list, &event, window, cx);
        })
    });
    assert_eq!(heart(&mut fixture), (2, true));
    fixture.store.read_with(fixture.cx, |s, _| {
        assert!(s.settings().emoji_usage.is_empty());
        assert_eq!(s.live().local_reactions["❤"].len(), 1);
    });

    // The menu spells it with a variation selector.
    fixture.act("100", "react:❤️");
    assert_eq!(heart(&mut fixture), (1, false));
    fixture.act("100", "react:❤️");
    assert_eq!(heart(&mut fixture), (2, true));

    fixture.act("200", "react:🔥");
    fixture.store.read_with(fixture.cx, |s, _| {
        assert_eq!(s.settings().emoji_usage.len(), 1);
        assert_eq!(s.settings().emoji_usage["❤️"], 1);
        let message = s.room(ROOM).unwrap().message("200").unwrap();
        assert!(message.reactions.is_empty());
        assert!(!s.live().local_reactions.contains_key("🔥"));
    });
}

#[gpui::test]
fn an_edited_message_menu_offers_message_history(cx: &mut TestAppContext) {
    let mut message = post("100", "now");
    message.history = vec!["before".into()];
    message.edited = true;
    let fixture = open(vec![message.clone()], cx);
    let entries = fixture
        .cx
        .read(|cx| fixture.view.read(cx).menu_entries(&message, cx));
    assert!(entries.iter().any(|entry| matches!(
        entry,
        MenuEntry::Item(item) if item.id == "history" && item.label == "View message history"
    )));
    assert!(
        !entries.iter().any(|entry| matches!(
            entry,
            MenuEntry::Item(item) if item.label == "View edit history"
        )),
        "old wording must be gone"
    );
}

#[gpui::test]
fn history_dialog_previews_every_version_as_formatted_message(cx: &mut TestAppContext) {
    let mut message = post("100", "now **fresh**");
    message.history = vec!["first **bold**".into(), "second *soft*".into()];
    message.edited = true;
    let mut fixture = open(vec![message], cx);
    fixture.act("100", "history");
    let dialog = fixture
        .cx
        .read(|cx| {
            fixture
                .view
                .read(cx)
                .history_dialog
                .as_ref()
                .map(|(dialog, _)| dialog.clone())
        })
        .expect("the history dialog opened");
    fixture.cx.read(|cx| {
        let dialog = dialog.read(cx);
        let versions = dialog.versions();
        assert_eq!(
            versions
                .iter()
                .map(|entry| entry.label.as_ref())
                .collect::<Vec<_>>(),
            ["Original", "Edit 1", "Current"]
        );
        assert!(!versions[0].current && !versions[1].current && versions[2].current);
        assert_eq!(versions[0].content.text(), "first bold");
        assert!(!versions[0].content.text().contains("**"));
        let bold = versions[0]
            .content
            .runs()
            .iter()
            .find(|run| run.style.bold)
            .expect("bold span");
        assert_eq!(
            &versions[0].content.text()[bold.range.clone()],
            "bold",
            "markdown is parsed into styled spans"
        );
        assert_eq!(versions[1].content.text(), "second soft");
        assert!(versions[1].content.runs().iter().any(|run| {
            run.style.italic && &versions[1].content.text()[run.range.clone()] == "soft"
        }));
        assert_eq!(versions[2].content.text(), "now fresh");
        assert!(versions[2].content.runs().iter().any(|run| {
            run.style.bold && &versions[2].content.text()[run.range.clone()] == "fresh"
        }));
        assert_eq!(versions[0].author.as_ref(), "nico");
        assert!(!versions[0].time.is_empty());
    });
}

#[gpui::test]
fn escape_closes_the_history_dialog(cx: &mut TestAppContext) {
    let mut message = post("100", "edited");
    message.history = vec!["before".into()];
    message.edited = true;
    let mut fixture = open(vec![message], cx);
    fixture.act("100", "history");
    assert!(
        fixture
            .cx
            .read(|cx| fixture.view.read(cx).history_dialog.is_some())
    );
    fixture.cx.simulate_keystrokes("escape");
    draw(fixture.cx);
    assert!(
        fixture
            .cx
            .read(|cx| fixture.view.read(cx).history_dialog.is_none()),
        "Escape closes the dialog"
    );
}
