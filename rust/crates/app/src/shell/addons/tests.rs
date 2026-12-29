use super::*;
use gpui::{Modifiers, TestAppContext, VisualTestContext};

fn open(cx: &mut TestAppContext) -> (Entity<Addons>, Entity<Store>, &mut VisualTestContext) {
    cx.update(|cx| crate::init(cx, Default::default(), false));
    let store = cx.new(|_| Store::demo(Default::default(), None));
    // Under a `Root` as in the app: it is what moves the focus on Tab.
    let mut made = None;
    let (_, cx) = cx.add_window_view(|window, cx| {
        let view = cx.new(|cx| Addons::new(store.clone(), window, cx));
        made = Some(view.clone());
        gpui_component::Root::new(view, window, cx)
    });
    let addons = made.expect("add-ons view");
    cx.run_until_parked();
    (addons, store, cx)
}

fn listed(addons: &Entity<Addons>, cx: &mut VisualTestContext) -> Vec<&'static str> {
    addons.read_with(cx, |a, cx| a.listed(cx))
}

fn click(selector: &'static str, cx: &mut VisualTestContext) {
    let at = cx.debug_bounds(selector).expect(selector).center();
    cx.simulate_click(at, Modifiers::default());
    cx.run_until_parked();
}

fn press(key: &'static str, cx: &mut VisualTestContext) {
    cx.simulate_keystrokes(key);
    let keystroke = gpui::Keystroke::parse(key).unwrap();
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
}

fn shown(addons: &Entity<Addons>, cx: &mut VisualTestContext) -> Option<&'static str> {
    addons.read_with(cx, |a, _| a.open_addon())
}

#[gpui::test]
fn the_search_reads_names_descriptions_and_tags_and_joins_the_filter(cx: &mut TestAppContext) {
    let (addons, _, cx) = open(cx);
    assert_eq!(listed(&addons, cx).len(), 7);

    // The box has the focus, so typing searches. A name, a description and a tag.
    cx.simulate_input("file names");
    cx.run_until_parked();
    assert_eq!(listed(&addons, cx), ["anonymise-uploads"]);
    press("escape", cx);
    assert_eq!(listed(&addons, cx).len(), 7, "Escape clears the search");
    cx.simulate_input("voice widget");
    cx.run_until_parked();
    assert_eq!(listed(&addons, cx), ["call-timer"]);
    press("escape", cx);
    cx.simulate_input("PRIVACY");
    cx.run_until_parked();
    assert_eq!(listed(&addons, cx), ["message-logger", "anonymise-uploads"]);

    addons.update(cx, |a, cx| a.set_filter(AddonFilter::Tag("Messages"), cx));
    assert_eq!(listed(&addons, cx), ["message-logger"]);
    press("escape", cx);
    assert_eq!(
        listed(&addons, cx),
        [
            "message-logger",
            "silent-messages",
            "reveal-spoilers",
            "view-raw"
        ]
    );

    addons.update(cx, |a, cx| a.set_filter(AddonFilter::Enabled, cx));
    cx.run_until_parked();
    assert!(listed(&addons, cx).is_empty());
    addons.update(cx, |a, cx| a.edit(cx, |d| d.silent_messages = true));
    assert_eq!(listed(&addons, cx), ["silent-messages"]);
    assert_eq!(tags().len(), 5);
}

#[gpui::test]
fn a_card_switch_changes_the_draft_without_opening_the_addon(cx: &mut TestAppContext) {
    let (addons, store, cx) = open(cx);
    click("switch-silent-messages", cx);
    addons.read_with(cx, |a, _| {
        assert!(a.draft().silent_messages);
        assert_eq!(a.open_addon(), None);
    });
    assert!(!store.read_with(cx, |s, _| s.settings().silent_messages));
    // By keyboard too: the switch keeps the key to itself.
    press("space", cx);
    addons.read_with(cx, |a, _| {
        assert!(!a.draft().silent_messages);
        assert_eq!(a.open_addon(), None);
    });
    press("enter", cx);
    addons.read_with(cx, |a, _| {
        assert!(a.draft().silent_messages);
        assert_eq!(a.open_addon(), None);
    });
    assert!(addons.update(cx, |a, cx| a.apply(cx)));
    assert!(store.read_with(cx, |s, _| s.settings().silent_messages));
}

#[gpui::test]
fn cards_open_by_click_and_keyboard_and_back_keeps_the_gallery(cx: &mut TestAppContext) {
    let (addons, _, cx) = open(cx);
    cx.simulate_input("message");
    addons.update(cx, |a, cx| a.set_filter(AddonFilter::Tag("Messages"), cx));
    cx.run_until_parked();
    let before = listed(&addons, cx);

    click("card-silent-messages", cx);
    assert_eq!(shown(&addons, cx), Some("silent-messages"));
    press("escape", cx);
    assert_eq!(shown(&addons, cx), None);
    assert_eq!(listed(&addons, cx), before, "search and filter are kept");

    // Back returns to the card that was open, and the arrows move from there.
    press("enter", cx);
    assert_eq!(shown(&addons, cx), Some("silent-messages"));
    // The focus is on Back.
    press("enter", cx);
    assert_eq!(shown(&addons, cx), None);
    press("left", cx);
    press("space", cx);
    assert_eq!(shown(&addons, cx), Some("message-logger"));
    press("escape", cx);
    press("right", cx);
    press("right", cx);
    press("enter", cx);
    assert_eq!(shown(&addons, cx), Some(before[2]));
    press("escape", cx);

    // Tab goes from a card to its switch, then to the next card.
    press("tab", cx);
    press("tab", cx);
    press("enter", cx);
    assert_eq!(shown(&addons, cx), Some(before[3]));
}

#[gpui::test]
fn a_problem_with_the_background_opens_it(cx: &mut TestAppContext) {
    let (addons, store, cx) = open(cx);
    click("switch-background", cx);
    assert!(!addons.update(cx, |a, cx| a.apply(cx)));
    assert_eq!(shown(&addons, cx), Some("background"));
    assert!(!addons.read_with(cx, |a, _| a.feedback().is_empty()));
    assert!(!store.read_with(cx, |s, _| s.settings().background.enabled));
}
