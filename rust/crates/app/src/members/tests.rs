//! The member pane in a GPUI test window, against the demo store.

use super::*;
use aaacord_state::Settings;
use gpui::{AppContext as _, TestAppContext, VisualTestContext};
use std::{cell::Cell, rc::Rc};

const LOUNGE: &str = "studio/lounge";

fn open(cx: &mut TestAppContext) -> (Entity<Store>, Entity<Members>, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        theme::install(cx, Default::default(), false);
        crate::ui::init(cx);
    });
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let shared = store.clone();
    let (members, cx) = cx.add_window_view(move |window, cx| Members::new(shared, window, cx));
    cx.run_until_parked();
    (store, members, cx)
}

fn visit(store: &Entity<Store>, room: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Tabs], cx, |space, layout| {
                assert!(space.open(room, layout), "{room}");
            });
        });
    });
    cx.run_until_parked();
}

fn shown(members: &Entity<Members>, cx: &mut VisualTestContext) -> (bool, usize) {
    cx.update(|_, cx| {
        let members = members.read(cx);
        (members.visible(), members.rows().len())
    })
}

fn act(members: &Entity<Members>, action: &str, id: &str, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        members.update(cx, |members, cx| members.act(action, &id.into(), cx));
    });
    cx.run_until_parked();
}

#[gpui::test]
fn follows_the_current_room_and_the_settings(cx: &mut TestAppContext) {
    let (store, members, cx) = open(cx);
    visit(&store, "studio/pixel-art", cx);
    assert_eq!(shown(&members, cx), (false, 0));
    visit(&store, LOUNGE, cx);
    assert_eq!(shown(&members, cx), (true, 9));
    let configure = |show: bool, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            store.update(cx, |store, cx| {
                store.configure(cx, |s| s.show_member_list = show)
            });
        });
        cx.run_until_parked();
    };
    configure(false, cx);
    assert_eq!(shown(&members, cx), (false, 0));
    configure(true, cx);
    assert_eq!(shown(&members, cx), (true, 9));
    visit(&store, "dm/Mika", cx);
    assert_eq!(shown(&members, cx), (false, 0));
}

#[gpui::test]
fn redraws_only_for_its_own_server(cx: &mut TestAppContext) {
    let (store, members, cx) = open(cx);
    visit(&store, LOUNGE, cx);
    let count = Rc::new(Cell::new(0));
    let seen = count.clone();
    cx.update(|_, cx| {
        cx.observe(&members, move |_, _| seen.set(seen.get() + 1))
            .detach();
    });
    let emit = |event: StoreEvent, rename: bool, cx: &mut VisualTestContext| {
        cx.update(|_, cx| {
            store.update(cx, |store, cx| {
                store.edit([event], cx, |space, _| {
                    let mut group = space.group("studio").unwrap().clone();
                    if rename {
                        group.members[0].name = "Renamed".into();
                    }
                    space.put_group(group);
                });
            });
        });
        cx.run_until_parked();
    };
    emit(StoreEvent::Composer(LOUNGE.into()), false, cx);
    emit(StoreEvent::Sidebar, false, cx);
    emit(StoreEvent::Tabs, false, cx);
    emit(StoreEvent::Members("fm".into()), false, cx);
    // Nothing differs, so nothing is drawn.
    emit(StoreEvent::Members("studio".into()), false, cx);
    assert_eq!(count.get(), 0);
    emit(StoreEvent::Members("studio".into()), true, cx);
    assert_eq!(count.get(), 1);
}

#[gpui::test]
fn menu_actions_stay_offline(cx: &mut TestAppContext) {
    let (store, members, cx) = open(cx);
    visit(&store, LOUNGE, cx);
    act(&members, "copy", "mika", cx);
    assert_eq!(
        cx.read_from_clipboard().and_then(|item| item.text()),
        Some("mika".into())
    );
    act(&members, "mention", "mika", cx);
    act(&members, "mention", "tess", cx);
    let draft = cx.update(|_, cx| store.read(cx).room(LOUNGE).unwrap().draft.clone());
    assert_eq!(draft, "@Mika @Tess ");
    act(&members, "message", "mika", cx);
    let current = cx.update(|_, cx| store.read(cx).workspace().current_id().cloned());
    assert_eq!(current.as_deref(), Some("dm/Mika"));
    assert_eq!(shown(&members, cx), (false, 0));
}

#[gpui::test]
fn a_press_opens_the_menu_and_a_large_server_is_virtualised(cx: &mut TestAppContext) {
    let (store, members, cx) = open(cx);
    cx.update(|_, cx| {
        store.update(cx, |store, cx| {
            store.edit([StoreEvent::Members("studio".into())], cx, |space, _| {
                let mut group = space.group("studio").unwrap().clone();
                for at in 0..5000 {
                    group.members.push(aaacord_types::Member {
                        id: format!("extra-{at}").into(),
                        name: format!("Extra {at:04}").into(),
                        ..Default::default()
                    });
                }
                space.put_group(group);
            });
        });
    });
    visit(&store, LOUNGE, cx);
    assert_eq!(shown(&members, cx).1, 9 + 5000);
    cx.run_until_parked();
    // Only the rows in view, plus the overdraw, have been measured.
    let far = cx.update(|_, cx| members.read(cx).list.bounds_for_item(4000).is_none());
    let near = cx.update(|_, cx| members.read(cx).list.bounds_for_item(1));
    assert!(far);
    let near = near.expect("the first member is laid out");
    let opened = std::rc::Rc::new(std::cell::RefCell::new(None));
    let seen = opened.clone();
    let _sub = cx.update(|_, cx| {
        cx.subscribe(&members, move |_, event: &MembersEvent, _| {
            if let MembersEvent::Profile(id) = event {
                *seen.borrow_mut() = Some(id.clone());
            }
        })
    });
    cx.simulate_click(near.center(), gpui::Modifiers::none());
    assert!(opened.borrow().is_some(), "left-click opens member profile");
    cx.simulate_mouse_down(
        near.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    cx.simulate_mouse_up(
        near.center(),
        gpui::MouseButton::Right,
        gpui::Modifiers::none(),
    );
    assert!(cx.update(|_, cx| members.read(cx).menu.is_some()));
    cx.simulate_keystrokes("escape");
    assert!(cx.update(|_, cx| members.read(cx).menu.is_none()));
}
