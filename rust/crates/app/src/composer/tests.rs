//! The composer in a GPUI test window, against the demo store.

use super::*;
use aaacord_state::Settings;
use aaacord_types::Post;
use gpui::{Image, ImageFormat, KeyUpEvent, Keystroke, TestAppContext, VisualTestContext};

const ART: &str = "studio/pixel-art";
const DM: &str = "dm/Mika";

fn setup(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::install(cx, Default::default(), false);
        crate::ui::init(cx);
    });
}

fn open<'a>(
    cx: &'a mut TestAppContext,
    room: &str,
    settings: Settings,
) -> (Entity<Store>, Entity<Composer>, &'a mut VisualTestContext) {
    setup(cx);
    let store = cx.new(|_| Store::demo(settings, None));
    let room: Id = room.into();
    let shared = store.clone();
    let (composer, cx) =
        cx.add_window_view(move |window, cx| Composer::new(shared, room, window, cx));
    cx.update(|window, cx| {
        let handle = composer.focus_handle(cx);
        window.focus(&handle, cx);
    });
    cx.run_until_parked();
    (store, composer, cx)
}

fn value(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> String {
    cx.update(|_, cx| composer.read(cx).input.read(cx).value().to_string())
}

fn room<R>(store: &Entity<Store>, cx: &mut VisualTestContext, read: impl FnOnce(&Room) -> R) -> R {
    cx.update(|_, cx| read(store.read(cx).workspace().room(ART).unwrap()))
}

fn messages(store: &Entity<Store>, cx: &mut VisualTestContext) -> Vec<std::sync::Arc<Post>> {
    room(store, cx, |room| room.messages.clone())
}

/// Types text into the focused box.
fn type_text(text: &str, composer: &Entity<Composer>, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        composer.update(cx, |composer, cx| {
            composer
                .input
                .update(cx, |input, cx| input.replace(text.to_owned(), window, cx));
            composer.text_changed(window, cx);
        })
    });
    cx.run_until_parked();
}

/// Presses and releases a key.
fn press(keys: &'static str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(keys);
    for key in keys.split(' ') {
        cx.simulate_event(KeyUpEvent {
            keystroke: Keystroke::parse(key).unwrap(),
        });
    }
}

fn suggestions(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> Vec<String> {
    cx.update(|_, cx| {
        composer
            .read(cx)
            .suggestions
            .as_ref()
            .map(|s| s.candidates.iter().map(|c| c.label.clone()).collect())
            .unwrap_or_default()
    })
}

#[gpui::test]
fn enter_sends_to_the_demo_and_shift_enter_adds_a_line(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    let before = messages(&store, cx).len();
    cx.simulate_input("hello");
    assert_eq!(room(&store, cx, |r| r.draft.clone()), "hello");
    press("shift-enter", cx);
    assert_eq!(value(&composer, cx), "hello\n");
    cx.simulate_input("there");
    press("enter", cx);
    let after = messages(&store, cx);
    assert_eq!(after.len(), before + 1);
    let sent = after.last().unwrap();
    assert_eq!(&*sent.text, "hello\nthere");
    assert_eq!((&*sent.user_id, &*sent.author), ("demo", "You"));
    assert_eq!(value(&composer, cx), "");
    assert!(room(&store, cx, |r| r.send_queue.is_empty()
        && r.draft.is_empty()));
    // Nothing to send.
    press("enter", cx);
    assert_eq!(messages(&store, cx).len(), before + 1);
}

#[gpui::test]
fn a_held_enter_does_not_send_the_restored_draft(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    cx.simulate_input("mine");
    press("enter", cx);
    cx.simulate_input("half");
    cx.update(|_, cx| {
        let post = store
            .read(cx)
            .room(ART)
            .unwrap()
            .messages
            .last()
            .unwrap()
            .clone();
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Composer(ART.into())], cx, |space, _| {
                space.room_mut(ART).unwrap().begin_edit(post);
            });
        });
    });
    cx.run_until_parked();
    assert_eq!(value(&composer, cx), "mine");
    type_text("!", &composer, cx);
    let before = messages(&store, cx).len();
    // Held down: the second press arrives without a release.
    cx.simulate_keystrokes("enter enter");
    assert_eq!(messages(&store, cx).len(), before);
    let edited = messages(&store, cx).last().unwrap().clone();
    assert_eq!((&*edited.text, edited.edited), ("mine!", true));
    assert_eq!(value(&composer, cx), "half");
}

#[gpui::test]
fn ctrl_send_and_code_blocks_keep_enter_for_lines(cx: &mut TestAppContext) {
    let settings = Settings {
        ctrl_send: true,
        ..Default::default()
    };
    let (store, composer, cx) = open(cx, ART, settings);
    let before = messages(&store, cx).len();
    cx.simulate_input("one");
    press("enter", cx);
    assert_eq!(value(&composer, cx), "one\n");
    assert_eq!(messages(&store, cx).len(), before);
    press("ctrl-enter", cx);
    assert_eq!(messages(&store, cx).len(), before + 1);
    assert_eq!(value(&composer, cx), "");

    cx.update(|_, cx| store.update(cx, |store, cx| store.configure(cx, |s| s.ctrl_send = false)));
    type_text("```\nlet a;", &composer, cx);
    press("enter", cx);
    assert_eq!(value(&composer, cx), "```\nlet a;\n");
    press("ctrl-enter", cx);
    assert_eq!(messages(&store, cx).len(), before + 2);
}

#[gpui::test]
fn up_edits_the_last_message_and_escape_restores(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    // Nothing of ours yet: Up does nothing.
    press("up", cx);
    assert!(room(&store, cx, |r| r.edit.is_none()));
    cx.simulate_input("first");
    press("enter", cx);
    press("up", cx);
    assert!(room(&store, cx, |r| r.edit.is_some()));
    assert_eq!(value(&composer, cx), "first");
    cx.simulate_input("?");
    press("escape", cx);
    assert!(room(&store, cx, |r| r.edit.is_none()));
    assert_eq!(value(&composer, cx), "");
    assert_eq!(&*messages(&store, cx).last().unwrap().text, "first");
}

#[gpui::test]
fn reply_is_sent_with_its_quote_and_escape_cancels_it(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    let reply_to = |cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            let post = store.read(cx).room(ART).unwrap().messages[0].clone();
            store.update(cx, |store, cx| {
                store.edit([StoreEvent::Composer(ART.into())], cx, |space, _| {
                    space.room_mut(ART).unwrap().reply = Some(post);
                });
            });
        });
        cx.run_until_parked();
    };
    reply_to(cx);
    press("escape", cx);
    assert!(room(&store, cx, |r| r.reply.is_none()));
    reply_to(cx);
    type_text("agreed", &composer, cx);
    press("enter", cx);
    let sent = messages(&store, cx).last().unwrap().clone();
    assert!(sent.quote.as_deref().unwrap().starts_with("nico   "));
    assert_eq!(sent.reply_to, Some(messages(&store, cx)[0].id.clone()));
    assert!(room(&store, cx, |r| r.reply.is_none()));
}

#[gpui::test]
fn drafts_survive_tab_switches(cx: &mut TestAppContext) {
    let (store, _, cx) = open(cx, ART, Settings::default());
    cx.simulate_input("keep me");
    let shared = store.clone();
    let other = cx.update(|window, cx| cx.new(|cx| Composer::new(shared, DM.into(), window, cx)));
    assert_eq!(value(&other, cx), "");
    let shared = store.clone();
    let again = cx.update(|window, cx| cx.new(|cx| Composer::new(shared, ART.into(), window, cx)));
    assert_eq!(value(&again, cx), "keep me");
}

#[gpui::test]
fn completion_inserts_on_char_boundaries(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    type_text("é🙂 @Mik", &composer, cx);
    assert_eq!(suggestions(&composer, cx)[0], "Mika");
    press("enter", cx);
    assert_eq!(value(&composer, cx), "é🙂 @Mika ");
    assert_eq!(room(&store, cx, |r| r.draft.clone()), "é🙂 @Mika ");
    assert!(suggestions(&composer, cx).is_empty());

    // Completion in the middle keeps the tail and reuses its space.
    type_text("@Te tail", &composer, cx);
    cx.update(|_, cx| {
        composer.update(cx, |composer, cx| {
            let at = composer.input.read(cx).value().find(" tail").unwrap();
            composer
                .input
                .update(cx, |input, cx| input.set_selected_range(at..at, cx));
        })
    });
    cx.run_until_parked();
    assert_eq!(suggestions(&composer, cx)[0], "Tess");
    press("tab", cx);
    assert_eq!(value(&composer, cx), "é🙂 @Mika @Tess tail");
}

#[gpui::test]
fn escape_closes_suggestions_before_anything_else(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    type_text("#gam", &composer, cx);
    assert_eq!(suggestions(&composer, cx), ["gameplay"]);
    press("escape", cx);
    assert!(suggestions(&composer, cx).is_empty());
    let before = messages(&store, cx).len();
    press("enter", cx);
    assert_eq!(messages(&store, cx).len(), before + 1);
    assert_eq!(&*messages(&store, cx).last().unwrap().text, "#gam");
}

#[gpui::test]
fn arrows_move_the_selection_and_emoji_use_is_remembered(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    type_text(":heart", &composer, cx);
    let listed = suggestions(&composer, cx);
    assert!(listed.len() > 2, "{listed:?}");
    press("down", cx);
    let index = cx.update(|_, cx| composer.read(cx).suggestions.as_ref().unwrap().index);
    assert_eq!(index, 1);
    press("up", cx);
    press("enter", cx);
    let text = value(&composer, cx);
    assert!(!text.contains(':'), "{text}");
    let used = cx.update(|_, cx| store.read(cx).settings().emoji_usage.len());
    assert_eq!(used, 1);
}

#[gpui::test]
fn direct_messages_offer_only_their_people(cx: &mut TestAppContext) {
    let (_, composer, cx) = open(cx, DM, Settings::default());
    type_text("@", &composer, cx);
    assert_eq!(suggestions(&composer, cx), ["Mika", "time"]);
}

#[gpui::test]
fn read_only_rooms_explain_and_refuse(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    cx.update(|_, cx| {
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Sidebar], cx, |space, _| {
                space.room_mut(ART).unwrap().channel.access.send = false;
            });
        });
    });
    cx.run_until_parked();
    let (placeholder, disabled) = cx.update(|_, cx| {
        let composer = composer.read(cx);
        (composer.seen.placeholder.clone(), composer.seen.disabled)
    });
    assert_eq!(placeholder, "Read only");
    assert!(disabled);
    let before = messages(&store, cx).len();
    cx.simulate_input("x");
    press("enter", cx);
    assert_eq!(value(&composer, cx), "");
    assert_eq!(messages(&store, cx).len(), before);
}

#[gpui::test]
fn typing_stops_at_the_limit(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    type_text(&"a".repeat(1999), &composer, cx);
    cx.simulate_input("bc");
    assert_eq!(value(&composer, cx).len(), 2000);
    assert_eq!(room(&store, cx, |r| r.draft.len()), 2000);
    assert!(cx.update(|_, cx| composer.read(cx).notice.is_some()));
}

#[gpui::test]
fn pasting_uses_the_test_clipboard(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    cx.write_to_clipboard(ClipboardItem::new_string("pasted".into()));
    press("ctrl-v", cx);
    assert_eq!(value(&composer, cx), "pasted");

    let mut bytes = Vec::new();
    image::RgbImage::from_pixel(2, 2, image::Rgb([9, 9, 9]))
        .write_to(
            &mut std::io::Cursor::new(&mut bytes),
            image::ImageFormat::Png,
        )
        .unwrap();
    let picture = Image::from_bytes(ImageFormat::Png, bytes);
    cx.write_to_clipboard(ClipboardItem::new_image(&picture));
    press("ctrl-v", cx);
    cx.run_until_parked();
    let names = room(&store, cx, |r| {
        r.uploads
            .iter()
            .map(|u| u.name.to_string())
            .collect::<Vec<_>>()
    });
    assert_eq!(names, ["clipboard.png"]);
    assert_eq!(value(&composer, cx), "pasted");
}

#[gpui::test]
fn picked_files_are_staged_checked_and_sent(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    let dir = std::env::temp_dir().join(format!("aaacord-composer-pick-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let good = dir.join("notes.txt");
    std::fs::write(&good, b"abc").unwrap();
    let empty = dir.join("empty.txt");
    std::fs::write(&empty, b"").unwrap();

    cx.update(|window, cx| composer.update(cx, |c, cx| c.attach(window, cx)));
    let picked = good.clone();
    cx.simulate_path_prompt_response(move |options| {
        assert!(options.files && options.multiple);
        Some(vec![picked])
    });
    cx.run_until_parked();
    assert_eq!(room(&store, cx, |r| r.uploads.len()), 1);

    // One bad file refuses the pick.
    cx.update(|window, cx| {
        composer.update(cx, |c, cx| {
            c.stage_paths(vec![good.clone(), empty], window, cx)
        })
    });
    cx.run_until_parked();
    assert_eq!(room(&store, cx, |r| r.uploads.len()), 1);
    assert_eq!(
        cx.update(|_, cx| composer.read(cx).notice.clone()),
        Some(uploads::REFUSED.into())
    );

    // A file alone can be sent.
    press("enter", cx);
    let sent = messages(&store, cx).last().unwrap().clone();
    assert_eq!(&*sent.attachments[0].name, "notes.txt");
    assert!(room(&store, cx, |r| r.uploads.is_empty()));
    let _ = std::fs::remove_dir_all(&dir);
}

#[gpui::test]
fn silent_messages_carry_the_flag(cx: &mut TestAppContext) {
    let settings = Settings {
        silent_messages: true,
        ..Default::default()
    };
    let (store, composer, cx) = open(cx, ART, settings);
    cx.update(|_, cx| composer.update(cx, |c, cx| c.toggle_silent(cx)));
    assert!(room(&store, cx, |r| r.silent));
    cx.simulate_input("shh");
    press("enter", cx);
    let sent = messages(&store, cx).last().unwrap().clone();
    assert_eq!(sent.flags & Post::FLAG_SILENT, Post::FLAG_SILENT);
    assert!(!room(&store, cx, |r| r.silent));
}

#[gpui::test]
fn the_picker_builds_only_visible_cells_and_inserts(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    cx.simulate_input("x ");
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_picker(window, cx)));
    cx.run_until_parked();
    let picker = cx.update(|_, cx| composer.read(cx).emoji_picker().unwrap());
    let (total, built, first, last_token) = cx.update(|_, cx| {
        let picker = picker.read(cx);
        (
            picker.entries().len(),
            picker.cells_built(),
            picker.entries()[0].name.clone(),
            picker.entries().last().unwrap().token.clone(),
        )
    });
    assert!(total >= 290);
    assert!(built > 20 && built < 150, "built {built} of {total}");
    let last_requested = cx
        .update(|_, cx| crate::media::requested(&crate::media::Source::emoji(&last_token, 36), cx));
    assert!(!last_requested, "off-screen emoji should not be decoded");
    // The room's server comes first.
    assert_eq!(first, "party");

    cx.simulate_input("red heart");
    let selected = cx.update(|_, cx| picker.read(cx).selected().unwrap().name.clone());
    assert_eq!(selected, "red heart");
    press("enter", cx);
    assert_eq!(value(&composer, cx), "x ❤️");
    assert!(cx.update(|_, cx| composer.read(cx).picker.is_none()));
    let used = cx.update(|_, cx| store.read(cx).settings().emoji_usage.get("❤️").copied());
    assert_eq!(used, Some(1));
}

#[gpui::test]
fn picker_categories_and_favorites(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    cx.update(|window, cx| composer.update(cx, |c, cx| c.toggle_picker(window, cx)));
    let picker = cx.update(|_, cx| composer.read(cx).emoji_picker().unwrap());
    let count = |cx: &mut VisualTestContext| cx.update(|_, cx| picker.read(cx).entries().len());
    cx.update(|_, cx| picker.update(cx, |p, cx| p.set_category(Category::Favorites, cx)));
    assert_eq!(count(cx), 0);
    cx.update(|_, cx| picker.update(cx, |p, cx| p.toggle_favorite("🔥", cx)));
    cx.run_until_parked();
    assert_eq!(count(cx), 1);
    cx.update(|_, cx| picker.update(cx, |p, cx| p.toggle_favorite("🔥", cx)));
    cx.run_until_parked();
    assert_eq!(count(cx), 0);
    assert!(cx.update(|_, cx| store.read(cx).settings().emoji_favorites.is_empty()));
    cx.update(|_, cx| {
        picker.update(cx, |p, cx| {
            p.set_category(Category::Server("studio".into()), cx)
        })
    });
    assert_eq!(count(cx), 2);
    press("escape", cx);
    assert!(cx.update(|_, cx| composer.read(cx).picker.is_none()));
}

#[gpui::test]
fn only_events_about_this_room_redraw_it(cx: &mut TestAppContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    let count = std::rc::Rc::new(std::cell::Cell::new(0));
    let seen = count.clone();
    cx.update(|_, cx| {
        cx.observe(&composer, move |_, _| seen.set(seen.get() + 1))
            .detach();
    });
    let emit = |event: StoreEvent, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            store.update(cx, |store, cx| store.edit([event], cx, |_, _| {}));
        });
        cx.run_until_parked();
    };
    emit(StoreEvent::Composer(DM.into()), cx);
    emit(StoreEvent::Members("studio".into()), cx);
    emit(StoreEvent::Sidebar, cx);
    emit(StoreEvent::Tabs, cx);
    emit(
        StoreEvent::Messages {
            room: DM.into(),
            change: MessageChange::Reset,
        },
        cx,
    );
    assert_eq!(count.get(), 0);
    emit(StoreEvent::Composer(ART.into()), cx);
    assert_eq!(count.get(), 1);
}

// Slash commands.

fn slash_commands() -> Vec<crate::tools::AppCommand> {
    crate::live::models::parse_commands(&serde_json::json!({
        "applications": [{"id": "900000000000000001", "name": "PixelBot"}],
        "application_commands": [
            {"id": "900000000000000010", "application_id": "900000000000000001", "version": "1",
             "name": "export", "description": "Export a sheet", "options": [
                {"type": 3, "name": "format", "description": "", "required": true,
                 "choices": [{"name": "PNG sheet", "value": "png"}, {"name": "Atlas", "value": "json"}]},
                {"type": 4, "name": "scale", "description": "", "min_value": 1, "max_value": 8},
                {"type": 5, "name": "grid", "description": ""},
                {"type": 11, "name": "palette", "description": ""}]},
            {"id": "900000000000000011", "application_id": "900000000000000001", "version": "2",
             "name": "ping", "description": "Say hello"},
            {"id": "900000000000000012", "application_id": "900000000000000001", "version": "3",
             "name": "role", "description": "", "options": [
                {"type": 2, "name": "edit", "description": "", "options": [
                    {"type": 1, "name": "give", "description": "Give a role", "options": [
                        {"type": 6, "name": "who", "description": "", "required": true}]}]}]},
            {"id": "900000000000000013", "application_id": "900000000000000001", "type": 2,
             "name": "User info"}
        ]
    }))
}

fn open_with_commands(
    cx: &mut TestAppContext,
) -> (Entity<Store>, Entity<Composer>, &mut VisualTestContext) {
    let (store, composer, cx) = open(cx, ART, Settings::default());
    store.update(cx, |store, _| store.put_commands(ART, slash_commands()));
    (store, composer, cx)
}

fn offered(composer: &Entity<Composer>, cx: &mut VisualTestContext) -> Vec<String> {
    composer.read_with(cx, |composer, cx| {
        composer.slash_popup().map_or_else(Vec::new, |popup| {
            let popup = popup.read(cx);
            popup.candidates().iter().map(|c| c.label.clone()).collect()
        })
    })
}

fn staged(
    composer: &Entity<Composer>,
    cx: &mut VisualTestContext,
) -> Option<crate::tools::StagedCommand> {
    composer.read_with(cx, |composer, cx| composer.staged(cx).cloned())
}

#[gpui::test]
fn a_slash_lists_commands_and_the_options_are_filled_in_from_the_keyboard(cx: &mut TestAppContext) {
    let (store, composer, cx) = open_with_commands(cx);
    let before = messages(&store, cx).len();
    cx.simulate_input("/");
    // Commands with subcommands are listed by those, and user commands not at all.
    assert_eq!(offered(&composer, cx), ["export", "ping", "role edit give"]);
    cx.simulate_input("ex");
    assert_eq!(offered(&composer, cx), ["export"]);
    press("enter", cx);
    let command = staged(&composer, cx).expect("picked with Enter");
    assert_eq!(command.title(), "/export");
    assert_eq!(value(&composer, cx), "");
    assert_eq!(room(&store, cx, |r| r.draft.clone()), "");

    // The required choice comes first, already highlighted.
    assert_eq!(offered(&composer, cx), ["PNG sheet", "Atlas"]);
    press("down", cx);
    press("enter", cx);
    let command = staged(&composer, cx).unwrap();
    assert_eq!(command.value_label("format").as_deref(), Some("Atlas"));
    assert_eq!(command.value_of("format").unwrap().display(), "json");

    // A bad number stays in the box and says why.
    cx.simulate_input("99");
    press("enter", cx);
    assert_eq!(value(&composer, cx), "99");
    assert!(staged(&composer, cx).unwrap().value_of("scale").is_none());
    composer.read_with(cx, |c, cx| {
        let bar = c.command_bar().unwrap();
        assert_eq!(bar.read(cx).error(), Some("scale is out of range."));
    });
    // Option text is no draft and never becomes a message.
    assert_eq!(room(&store, cx, |r| r.draft.clone()), "");
    press("backspace", cx);
    press("backspace", cx);
    cx.simulate_input("4");
    press("tab", cx);
    assert_eq!(
        staged(&composer, cx).unwrap().value_of("scale"),
        Some(&crate::tools::CommandOptionValue::Integer(4))
    );

    // An optional choice is offered but not taken by the Enter that runs the command.
    assert_eq!(offered(&composer, cx), ["True", "False"]);
    press("enter", cx);
    assert!(staged(&composer, cx).is_none(), "it ran");
    store.read_with(cx, |s, _| {
        let notice = s.live().last_notice.as_ref().map(|(text, _)| text.as_str());
        assert_eq!(notice, Some("Commands are unavailable in local demo."));
    });
    assert_eq!(messages(&store, cx).len(), before, "nothing was posted");
}

#[gpui::test]
fn a_required_option_cannot_be_left_out_and_escape_puts_the_command_away(cx: &mut TestAppContext) {
    let (store, composer, cx) = open_with_commands(cx);
    // Discord takes ids only; the demo's people have none.
    store.update(cx, |store, cx| {
        store.edit([], cx, |space, _| {
            let group = space.room(ART).unwrap().group_id.clone();
            let group = space.group_mut(&group).unwrap();
            let mika = group.members.iter_mut().find(|m| &**m.display() == "Mika");
            mika.expect("a member").id = "100000000000000002".into();
        });
    });
    cx.simulate_input("/role");
    press("tab", cx);
    let command = staged(&composer, cx).unwrap();
    assert_eq!(command.title(), "/role edit give");
    assert!(!offered(&composer, cx).is_empty(), "people are offered");

    // Escape closes the list first. Then there is nothing to take.
    press("escape", cx);
    assert!(offered(&composer, cx).is_empty());
    press("enter", cx);
    press("tab", cx);
    let command = staged(&composer, cx).expect("still waiting");
    assert!(command.value_of("who").is_none());
    composer.read_with(cx, |c, cx| {
        let bar = c.command_bar().unwrap();
        assert_eq!(bar.read(cx).error(), Some("who is required."));
    });

    // A typed name is looked up.
    cx.simulate_input("mika");
    press("escape", cx);
    press("enter", cx);
    let command = staged(&composer, cx).unwrap();
    let who = command.value_of("who").expect("found by name").display();
    assert!(who.starts_with("<@"), "{who}");
    assert_eq!(command.value_label("who").as_deref(), Some("Mika"));

    press("escape", cx);
    assert!(staged(&composer, cx).is_none());
    cx.simulate_input("hello");
    assert_eq!(room(&store, cx, |r| r.draft.clone()), "hello");
}

#[gpui::test]
fn text_that_is_no_command_is_sent_and_an_edit_replaces_a_command(cx: &mut TestAppContext) {
    let (store, composer, cx) = open_with_commands(cx);
    let before = messages(&store, cx).len();
    cx.simulate_input("/nothing");
    assert!(offered(&composer, cx).is_empty());
    press("enter", cx);
    assert_eq!(messages(&store, cx).len(), before + 1);

    cx.simulate_input("/export");
    press("enter", cx);
    assert!(staged(&composer, cx).is_some());
    let post = messages(&store, cx).last().unwrap().clone();
    store.update(cx, |store, cx| {
        store.edit([StoreEvent::Composer(ART.into())], cx, |space, _| {
            space.room_mut(ART).unwrap().begin_edit(post);
        });
    });
    cx.run_until_parked();
    assert!(staged(&composer, cx).is_none());
    assert_eq!(value(&composer, cx), "/nothing");
}

#[gpui::test]
fn invite_button_tracks_own_activities_and_never_sends_on_enter(cx: &mut TestAppContext) {
    use aaacord_types::activity::{OwnActivity, kind};

    let (store, composer, cx) = open(cx, ART, Settings::default());
    // Demo's default own activity has no join_secret, so the invite button starts hidden.
    assert!(!composer.read_with(cx, |c, cx| c.invite_button_visible(cx)));

    // Adding a joinable game shows the invite button.
    store.update(cx, |s, cx| {
        s.live_mut().own_activities = vec![OwnActivity {
            app_id: Some("1001".into()),
            name: "Pixel Workshop".into(),
            party_id: "party-1".into(),
            join_secret: "secret".into(),
            ..OwnActivity::default()
        }];
        cx.emit(StoreEvent::Social);
    });
    cx.run_until_parked();
    assert!(composer.read_with(cx, |c, cx| c.invite_button_visible(cx)));

    // Pressing Enter in an empty text box does not trigger an invite.
    let before = messages(&store, cx).len();
    press("enter", cx);
    assert_eq!(messages(&store, cx).len(), before);
    assert!(composer.read_with(cx, |c, _| c.notice.is_none()));

    // Clicking with one option in demo mode shows the live-account notice without opening a menu.
    composer.update_in(cx, |c, window, cx| c.toggle_invite(window, cx));
    assert!(!composer.read_with(cx, |c, _| c.invite_menu_open()));
    assert_eq!(
        composer.read_with(cx, |c, _| c.notice.as_deref().map(str::to_owned)),
        Some("Activity invites require a live Discord account.".to_owned())
    );

    // Adding Spotify as a second option opens the menu on click.
    store.update(cx, |s, cx| {
        s.live_mut().own_activities.push(OwnActivity {
            kind: kind::LISTENING,
            name: "Spotify".into(),
            sync_id: "track-1".into(),
            ..OwnActivity::default()
        });
        cx.emit(StoreEvent::Social);
    });
    cx.run_until_parked();
    composer.update_in(cx, |c, window, cx| c.toggle_invite(window, cx));
    assert!(composer.read_with(cx, |c, _| c.invite_menu_open()));
    // Escape closes the invite menu.
    composer.update_in(cx, |c, window, cx| assert!(c.escape(window, cx)));
    assert!(!composer.read_with(cx, |c, _| c.invite_menu_open()));

    // Removing send permission hides the invite button.
    store.update(cx, |s, cx| {
        s.edit([StoreEvent::Composer(ART.into())], cx, |space, _| {
            space.room_mut(ART).unwrap().channel.access.send = false;
        });
    });
    cx.run_until_parked();
    assert!(!composer.read_with(cx, |c, cx| c.invite_button_visible(cx)));
}
