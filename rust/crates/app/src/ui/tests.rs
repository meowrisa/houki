//! Keyboard focus and menus, driven through GPUI's test window.

use super::*;
use gpui::{
    AppContext as _, Context, Entity, FocusHandle, InteractiveElement as _, IntoElement, Modifiers,
    MouseButton, ParentElement as _, Render, Styled as _, Subscription, TestAppContext,
    VisualTestContext, Window, div, point, px,
};
use std::{cell::RefCell, rc::Rc};

type Log = Rc<RefCell<Vec<String>>>;

struct Host {
    log: Log,
    handles: [FocusHandle; 3],
    menu: Entity<MenuBar>,
    dialog: Option<(Entity<Dialog>, Subscription)>,
}

impl Host {
    fn open_dialog(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let dialog = cx.new(|cx| {
            Dialog::new(
                "Leave server",
                "Leave?",
                vec![
                    DialogButton::new("leave", "Leave", ButtonKind::Danger),
                    DialogButton::new("cancel", "Cancel", ButtonKind::Normal),
                ],
                1,
                window,
                cx,
            )
        });
        let events = cx.subscribe(&dialog, |this, _, event: &DialogEvent, cx| {
            this.log.borrow_mut().push(format!("dialog {:?}", event.0));
            this.dialog = None;
            cx.notify();
        });
        self.dialog = Some((dialog, events));
        cx.notify();
    }
}

impl Render for Host {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        let button = |index: usize, name: &'static str| {
            let log = self.log.clone();
            Button::new(name, name)
                .focus_handle(&self.handles[index])
                .disabled(index == 1)
                .on_click(move |_, _, _| log.borrow_mut().push(name.to_string()))
        };
        div()
            .size_full()
            .child(self.menu.clone())
            .child(button(0, "first"))
            .child(button(1, "disabled"))
            .child(button(2, "last"))
            .children(self.dialog.as_ref().map(|(dialog, _)| dialog.clone()))
    }
}

fn entries() -> Vec<MenuEntry> {
    vec![
        MenuItem::new("search", "Search").into(),
        MenuItem::new("theme", "Theme")
            .submenu(vec![MenuItem::new("relay", "Relay").into()])
            .into(),
    ]
}

fn open(cx: &mut TestAppContext) -> (Entity<Host>, Log, &mut VisualTestContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::theme::install(cx, Default::default(), false);
        init(cx);
    });
    let log = Log::default();
    let shared = log.clone();
    let host = Rc::new(RefCell::new(None));
    let kept = host.clone();
    let (_, cx) = cx.add_window_view(move |window, cx| {
        let view = cx.new(|cx| {
            let menu = cx.new(|cx| {
                MenuBar::new(
                    vec![("View", Rc::new(|_: &gpui::App| entries()))],
                    window,
                    cx,
                )
            });
            let log = shared.clone();
            cx.subscribe(&menu, move |_, _, event: &MenuEvent, _| {
                log.borrow_mut().push(format!("{event:?}"));
            })
            .detach();
            Host {
                log: shared,
                handles: std::array::from_fn(|_| cx.focus_handle()),
                menu,
                dialog: None,
            }
        });
        *kept.borrow_mut() = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let host = host.borrow().clone().expect("the host was built");
    cx.update(|window, cx| {
        let first = host.read(cx).handles[0].clone();
        window.focus(&first, cx);
    });
    draw(cx);
    (host, log, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.run_until_parked();
}

fn keys(cx: &mut VisualTestContext, strokes: &'static str) {
    for stroke in strokes.split(' ') {
        cx.simulate_keystrokes(stroke);
        // Buttons press on release, which `simulate_keystrokes` does not send.
        let keystroke = gpui::Keystroke::parse(stroke).expect("a test keystroke");
        cx.simulate_event(gpui::KeyUpEvent { keystroke });
        draw(cx);
    }
}

fn focused(host: &Entity<Host>, cx: &mut VisualTestContext) -> Option<usize> {
    cx.update(|window, cx| {
        host.read(cx)
            .handles
            .iter()
            .position(|handle| handle.is_focused(window))
    })
}

#[gpui::test]
fn tab_moves_focus_past_disabled_controls_and_enter_presses(cx: &mut TestAppContext) {
    let (host, log, cx) = open(cx);
    assert_eq!(focused(&host, cx), Some(0));
    keys(cx, "tab");
    assert_eq!(focused(&host, cx), Some(2));
    keys(cx, "enter");
    keys(cx, "shift-tab");
    assert_eq!(focused(&host, cx), Some(0));
    keys(cx, "space");
    assert_eq!(*log.borrow(), ["last", "first"]);
}

#[gpui::test]
fn a_dialog_keeps_focus_inside_and_escape_returns_it(cx: &mut TestAppContext) {
    let (host, log, cx) = open(cx);
    cx.update(|window, cx| host.update(cx, |host, cx| host.open_dialog(window, cx)));
    draw(cx);
    let inside = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            let (dialog, _) = host.read(cx).dialog.as_ref().expect("open");
            let dialog = dialog.read(cx);
            (0..2).position(|at| {
                dialog
                    .button_handle(at)
                    .is_some_and(|handle| handle.is_focused(window))
            })
        })
    };
    assert_eq!(inside(cx), Some(1), "Cancel is the safe default");
    keys(cx, "tab");
    assert_eq!(inside(cx), Some(0));
    keys(cx, "tab");
    assert_eq!(inside(cx), Some(1));
    keys(cx, "shift-tab");
    assert_eq!(inside(cx), Some(0));
    keys(cx, "escape");
    assert_eq!(*log.borrow(), ["dialog None"]);
    assert_eq!(focused(&host, cx), Some(0));
}

#[gpui::test]
fn enter_in_a_dialog_presses_the_focused_button(cx: &mut TestAppContext) {
    let (host, log, cx) = open(cx);
    cx.update(|window, cx| host.update(cx, |host, cx| host.open_dialog(window, cx)));
    draw(cx);
    keys(cx, "enter");
    assert_eq!(*log.borrow(), ["dialog Some(\"cancel\")"]);
}

#[gpui::test]
fn alt_letter_opens_a_menu_and_the_keyboard_drives_it(cx: &mut TestAppContext) {
    let (host, log, cx) = open(cx);
    let menu = cx.read(|cx| host.read(cx).menu.clone());
    keys(cx, "alt-v");
    assert_eq!(cx.read(|cx| menu.read(cx).open_index()), Some(0));
    keys(cx, "down right");
    let depth = cx.read(|cx| {
        menu.read(cx)
            .open_menu()
            .map(|view| view.read(cx).model().depth())
    });
    assert_eq!(depth, Some(1));
    keys(cx, "enter");
    assert_eq!(*log.borrow(), ["Activate(\"relay\")"]);
    assert_eq!(cx.read(|cx| menu.read(cx).open_index()), None);
    assert_eq!(focused(&host, cx), Some(0), "focus returns where it was");
}

#[gpui::test]
fn escape_and_outside_presses_close_a_menu(cx: &mut TestAppContext) {
    let (host, log, cx) = open(cx);
    let menu = cx.read(|cx| host.read(cx).menu.clone());
    keys(cx, "f10");
    keys(cx, "escape");
    assert_eq!(cx.read(|cx| menu.read(cx).open_index()), None);
    assert_eq!(focused(&host, cx), Some(0));
    keys(cx, "f10");
    cx.simulate_mouse_down(
        point(px(600.), px(400.)),
        MouseButton::Left,
        Modifiers::default(),
    );
    draw(cx);
    assert_eq!(cx.read(|cx| menu.read(cx).open_index()), None);
    assert_eq!(log.borrow().len(), 2);
}

struct Choices(Entity<Dropdown>);

impl Render for Choices {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.0.clone())
    }
}

#[gpui::test]
fn a_long_list_follows_the_highlighted_option(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::init(cx);
        crate::theme::install(cx, Default::default(), false);
    });
    let (host, cx) = cx.add_window_view(|window, cx| {
        let list = cx.new(|cx| Dropdown::new("Devices", (0..60).map(|n| format!("{n}")), 40, cx));
        window.focus(&gpui::Focusable::focus_handle(list.read(cx), cx), cx);
        Choices(list)
    });
    let list = host.read_with(cx, |host, _| host.0.clone());
    let in_view = |cx: &mut VisualTestContext| {
        draw(cx);
        draw(cx);
        list.read_with(cx, |list, _| list.highlighted_in_view())
    };
    keys(cx, "enter");
    assert!(list.read_with(cx, |list, _| list.is_open()));
    assert_eq!(in_view(cx), (40, true), "opens at the chosen one");
    for (stroke, wanted) in [("home", 0), ("end", 59), ("up", 58)] {
        keys(cx, stroke);
        assert_eq!(in_view(cx), (wanted, true), "{stroke}");
    }
    for _ in 0..20 {
        keys(cx, "up");
    }
    assert_eq!(in_view(cx), (38, true));
    for _ in 0..15 {
        keys(cx, "down");
    }
    assert_eq!(in_view(cx), (53, true));
}

#[gpui::test]
fn a_dialog_button_is_as_wide_as_its_label(cx: &mut TestAppContext) {
    cx.update(|cx| {
        gpui_component::init(cx);
        crate::ui::init(cx);
        crate::theme::install(cx, Default::default(), false);
    });
    struct Buttons;
    impl Render for Buttons {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            let sized = |id: &'static str, button: Button| {
                div().flex().debug_selector(move || id.into()).child(button)
            };
            div().flex().flex_col().items_start().children([
                sized("free", Button::new("a", "Send message").primary()),
                sized(
                    "dialog",
                    Button::new("b", "Send message")
                        .primary()
                        .min_width(px(78.)),
                ),
                sized("short", Button::new("c", "OK").min_width(px(78.))),
            ])
        }
    }
    let (_, cx) = cx.add_window_view(|_, _| Buttons);
    draw(cx);
    let mut width = |id| cx.debug_bounds(id).expect(id).size.width;
    assert!(width("free") > px(78.), "the label needs more than 78 px");
    assert_eq!(width("dialog"), width("free"));
    assert_eq!(width("short"), px(78.));
}
