//! The Add-ons window: a searchable gallery of cards, and one add-on's settings behind each.
//! Changes go to a draft as in Preferences.

mod background;
pub use background::ImagePicker;

use crate::{
    art,
    frame::Frame,
    icons::symbol,
    store::{Store, StoreEvent},
    theme::theme,
    ui::{
        Button, Checkbox, Dropdown, DropdownEvent, Switch, compact_text_field,
        form::{self, COLUMN_LABEL, LINE, PAGE_PAD, TEXT, field, group},
    },
};
use aaacord_state::{Settings, settings::MessageLogRetention};
use gpui::{
    AnyElement, AppContext as _, Context, Div, Entity, EventEmitter, FocusHandle, FontWeight,
    InteractiveElement as _, IntoElement, KeyDownEvent, ParentElement as _, Render, Role,
    ScrollHandle, SharedString, Stateful, StatefulInteractiveElement as _, Styled as _,
    Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};

/// The narrowest a card gets before the grid drops a column.
const CARD: f32 = 200.;
const GAP: f32 = 6.;

/// Draws an add-on's own settings, given the room inside a group.
type Draw = fn(&mut Addons, f32, &mut Window, &mut Context<Addons>) -> AnyElement;

/// One add-on. Adding another is one entry in [`ADDONS`].
struct Addon {
    id: &'static str,
    name: &'static str,
    glyph: &'static str,
    tags: &'static [&'static str],
    /// The card's line or two.
    summary: &'static str,
    /// Shown above the add-on's settings.
    description: &'static str,
    enabled: fn(&Settings) -> bool,
    enable: fn(&mut Settings, bool),
    /// Settings below the Enabled box.
    settings: Option<Draw>,
}

const ADDONS: [Addon; 7] = [
    Addon {
        id: "background",
        name: "Background",
        glyph: "\u{e91b}",
        tags: &["Appearance"],
        summary: "Use a picture as your background.",
        description: "Choose a picture from this PC and match Houki’s colors to it.",
        enabled: |s| s.background.enabled,
        enable: |s, on| s.background.enabled = on,
        settings: Some(Addons::background_settings),
    },
    Addon {
        id: "message-logger",
        name: "Message logger",
        glyph: "\u{e81c}",
        tags: &["Messages", "Privacy"],
        summary: "Keep edits and deleted messages.",
        description: "Choose how long logged edits and deletions are kept, from this session only to never.",
        enabled: |s| s.message_log,
        enable: |s, on| s.message_log = on,
        settings: Some(Addons::logger_settings),
    },
    Addon {
        id: "silent-messages",
        name: "Silent messages",
        glyph: "\u{e74f}",
        tags: &["Messages"],
        summary: "Send messages without notification sounds.",
        description: "Use the button next to Attach files to silence the next message.",
        enabled: |s| s.silent_messages,
        enable: |s, on| s.silent_messages = on,
        settings: None,
    },
    Addon {
        id: "anonymise-uploads",
        name: "Anonymize file names",
        glyph: "\u{e8a5}",
        tags: &["Privacy"],
        summary: "Hide original file names on uploads.",
        description: "Uploads use names like unnamed-1 and unnamed-2. Files on your PC keep their names.",
        enabled: |s| s.anonymise_uploads,
        enable: |s, on| s.anonymise_uploads = on,
        settings: None,
    },
    Addon {
        id: "reveal-spoilers",
        name: "Reveal all spoilers",
        glyph: "\u{e7b3}",
        tags: &["Messages"],
        summary: "Reveal every visible spoiler at once.",
        description: "Ctrl+Shift-click in chat to reveal all spoilers in view.",
        enabled: |s| s.reveal_all_spoilers,
        enable: |s, on| s.reveal_all_spoilers = on,
        settings: None,
    },
    Addon {
        id: "view-raw",
        name: "View raw",
        glyph: "\u{e943}",
        tags: &["Developer", "Messages"],
        summary: "See unformatted messages.",
        description: "Choose View raw from a message’s menu to see the original text.",
        enabled: |s| s.view_raw,
        enable: |s, on| s.view_raw = on,
        settings: None,
    },
    Addon {
        id: "call-timer",
        name: "Call timer",
        glyph: "\u{e916}",
        tags: &["Voice"],
        summary: "Show call duration.",
        description: "The voice widget shows how long you’ve been in the call.",
        enabled: |s| s.call_timer,
        enable: |s, on| s.call_timer = on,
        settings: None,
    },
];

/// Copies what this window owns. Preferences leaves all of it alone.
pub fn copy_addon_settings(from: &Settings, to: &mut Settings) {
    to.message_log = from.message_log;
    to.log_edits = from.log_edits;
    to.log_deletes = from.log_deletes;
    to.log_bots = from.log_bots;
    to.log_own_messages = from.log_own_messages;
    to.message_log_retention = from.message_log_retention;
    to.silent_messages = from.silent_messages;
    to.anonymise_uploads = from.anonymise_uploads;
    to.reveal_all_spoilers = from.reveal_all_spoilers;
    to.view_raw = from.view_raw;
    to.call_timer = from.call_timer;
    to.background.clone_from(&from.background);
}

/// Brings in what changed outside (a settings import, say) without losing pending edits:
/// a field follows `live` while the draft still has what was last seen there.
fn follow(draft: &mut Settings, seen: &Settings, live: &Settings) {
    macro_rules! follow {
        ($($field:ident),+) => {
            $(if draft.$field == seen.$field {
                draft.$field.clone_from(&live.$field);
            })+
        };
    }
    follow!(
        message_log,
        log_edits,
        log_deletes,
        log_bots,
        log_own_messages,
        message_log_retention,
        silent_messages,
        anonymise_uploads,
        reveal_all_spoilers,
        view_raw,
        call_timer,
        background
    );
    // Never edited here; the background preview draws with them.
    (draft.palette, draft.light) = (live.palette, live.light);
}

/// Which cards the gallery lists, besides the search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddonFilter {
    All,
    Enabled,
    Tag(&'static str),
}

/// Every tag, in the order the add-ons first use it.
fn tags() -> Vec<&'static str> {
    let mut tags = Vec::new();
    for tag in ADDONS.iter().flat_map(|addon| addon.tags) {
        if !tags.contains(tag) {
            tags.push(*tag);
        }
    }
    tags
}

fn matches(addon: &Addon, filter: AddonFilter, query: &str, draft: &Settings) -> bool {
    let kept = match filter {
        AddonFilter::All => true,
        AddonFilter::Enabled => (addon.enabled)(draft),
        AddonFilter::Tag(tag) => addon.tags.contains(&tag),
    };
    let query = query.trim().to_lowercase();
    kept && (query.is_empty()
        || [addon.name, addon.summary, addon.description]
            .iter()
            .chain(addon.tags)
            .any(|text| text.to_lowercase().contains(&query)))
}

/// What the window asks of the shell.
#[derive(Clone, Debug)]
pub enum AddonsEvent {
    OpenMessageLog,
    ReloadBackground,
}

pub struct Addons {
    store: Entity<Store>,
    draft: Settings,
    /// The store's settings as last read, to tell pending edits from stale ones.
    seen: Settings,
    feedback: SharedString,
    search: Entity<InputState>,
    filter: AddonFilter,
    /// The add-on whose settings show, by index; `None` for the gallery.
    open: Option<usize>,
    grid_scroll: ScrollHandle,
    detail_scroll: ScrollHandle,
    cards: Vec<FocusHandle>,
    back: FocusHandle,
    /// Cards in a row, and the focused one's place, as last drawn.
    columns: usize,
    focused: Option<usize>,
    background: background::Editor,
    log_retention: Entity<Dropdown>,
    focus: FocusHandle,
    active: Option<bool>,
    _events: [Subscription; 3],
}

impl EventEmitter<AddonsEvent> for Addons {}

impl Addons {
    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let draft = store.read(cx).settings().clone();
        let search = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Search add-ons")
                .clean_on_escape()
        });
        let retention_at = MessageLogRetention::ALL
            .iter()
            .position(|&retention| retention == draft.message_log_retention)
            .unwrap_or(0);
        let log_retention = cx.new(|cx| {
            Dropdown::new(
                "Keep message log",
                MessageLogRetention::ALL.map(|retention| retention.label()),
                retention_at,
                cx,
            )
            .width(px(220.))
            .fill()
            .compact()
        });
        let events = [
            cx.subscribe(&store, |this, store, event, cx| {
                if matches!(event, StoreEvent::Settings) {
                    let live = store.read(cx).settings().clone();
                    let accent = this.draft.background.accent.clone();
                    let before = this.draft.message_log_retention;
                    follow(&mut this.draft, &this.seen, &live);
                    if accent != this.draft.background.accent {
                        this.background.reset_input();
                    }
                    if this.draft.message_log_retention != before {
                        this.sync_log_retention(cx);
                    }
                    this.seen = live;
                }
                if matches!(event, StoreEvent::Settings | StoreEvent::MessageLog) {
                    cx.notify();
                }
            }),
            cx.subscribe(&search, |_, _, event: &InputEvent, cx| {
                if matches!(event, InputEvent::Change) {
                    cx.notify();
                }
            }),
            cx.subscribe(&log_retention, |this, _, event: &DropdownEvent, cx| {
                if let Some(&retention) = MessageLogRetention::ALL.get(event.0) {
                    this.draft.message_log_retention = retention;
                    cx.notify();
                }
            }),
        ];
        let focus = cx.focus_handle();
        search.update(cx, |search, cx| search.focus(window, cx));
        Self {
            seen: draft.clone(),
            draft,
            store,
            feedback: SharedString::default(),
            search,
            filter: AddonFilter::All,
            open: None,
            grid_scroll: ScrollHandle::new(),
            detail_scroll: ScrollHandle::new(),
            cards: ADDONS
                .iter()
                .map(|_| cx.focus_handle().tab_index(0).tab_stop(true))
                .collect(),
            back: cx.focus_handle().tab_index(0).tab_stop(true),
            columns: 1,
            focused: None,
            background: background::Editor::default(),
            log_retention,
            focus,
            active: None,
            _events: events,
        }
    }

    pub fn assume_active(&mut self, active: bool) {
        self.active = Some(active);
    }

    pub fn draft(&self) -> &Settings {
        &self.draft
    }

    /// Changes the draft, as the controls do.
    pub fn edit(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        let before = self.draft.message_log_retention;
        change(&mut self.draft);
        if self.draft.message_log_retention != before {
            self.sync_log_retention(cx);
        }
        cx.notify();
    }

    fn sync_log_retention(&self, cx: &mut Context<Self>) {
        let at = MessageLogRetention::ALL
            .iter()
            .position(|&retention| retention == self.draft.message_log_retention)
            .unwrap_or(0);
        self.log_retention.update(cx, |dropdown, cx| {
            dropdown.set_items(
                MessageLogRetention::ALL.map(|retention| retention.label()),
                at,
                cx,
            );
        });
    }

    pub fn feedback(&self) -> &SharedString {
        &self.feedback
    }

    pub fn set_feedback(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        self.feedback = text.into();
        cx.notify();
    }

    /// The id of the add-on whose settings show, `None` in the gallery.
    pub fn open_addon(&self) -> Option<&'static str> {
        self.open.map(|index| ADDONS[index].id)
    }

    /// The ids of the cards the search and filter leave.
    pub fn listed(&self, cx: &gpui::App) -> Vec<&'static str> {
        self.shown(cx).iter().map(|&i| ADDONS[i].id).collect()
    }

    fn shown(&self, cx: &gpui::App) -> Vec<usize> {
        let query = self.search.read(cx).value();
        (0..ADDONS.len())
            .filter(|&i| matches(&ADDONS[i], self.filter, &query, &self.draft))
            .collect()
    }

    pub fn search(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        let text = text.to_owned();
        self.search
            .update(cx, |search, cx| search.set_value(text, window, cx));
        cx.notify();
    }

    pub fn set_filter(&mut self, filter: AddonFilter, cx: &mut Context<Self>) {
        self.filter = filter;
        cx.notify();
    }

    /// Opens one add-on's settings by id.
    pub fn show(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = ADDONS.iter().position(|addon| addon.id == id) else {
            return;
        };
        self.open = Some(index);
        self.detail_scroll = ScrollHandle::new();
        window.focus(&self.back, cx);
        cx.notify();
    }

    /// Back to the gallery, as it was left, on the card that was open.
    pub fn back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(index) = self.open.take() {
            window.focus(&self.cards[index], cx);
            cx.notify();
        }
    }

    /// Writes what this window owns. `false` when something has to be fixed first.
    pub fn apply(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.validate_background(cx) {
            // Show where the problem is.
            self.open = Some(0);
            return false;
        }
        let draft = self.draft.clone();
        self.store.update(cx, |store, cx| {
            store.configure(cx, |live| copy_addon_settings(&draft, live));
        });
        self.draft = self.store.read(cx).settings().clone();
        self.seen = self.draft.clone();
        self.sync_log_retention(cx);
        if self.background.reselected && self.draft.background.enabled {
            cx.emit(AddonsEvent::ReloadBackground);
        }
        self.background.reset_input();
        self.set_feedback("Add-ons applied", cx);
        true
    }

    pub fn ok(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.apply(cx) {
            window.remove_window();
        }
    }

    /// Drops the draft with the window.
    pub fn cancel(&mut self, window: &mut Window, _: &mut Context<Self>) {
        window.remove_window();
    }

    pub fn restore_defaults(&mut self, cx: &mut Context<Self>) {
        copy_addon_settings(&Settings::default(), &mut self.draft);
        self.sync_log_retention(cx);
        self.background.reset_input();
        self.set_feedback("Defaults ready. Apply to confirm.", cx);
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        match event.keystroke.key.as_str() {
            "escape" if self.open.is_some() => self.back(window, cx),
            "escape" if !self.search.read(cx).value().is_empty() => self.search("", window, cx),
            "escape" => self.cancel(window, cx),
            // Enter on a card opens it, so it is OK only with nothing else focused.
            "enter" if self.focus.is_focused(window) => self.ok(window, cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    /// Arrow keys move between cards; Tab does too.
    fn card_key(
        &mut self,
        index: usize,
        event: &KeyDownEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.keystroke.modifiers.modified() {
            return;
        }
        let shown = self.shown(cx);
        let Some(at) = shown.iter().position(|&i| i == index) else {
            return;
        };
        let next = match event.keystroke.key.as_str() {
            "left" => at.checked_sub(1),
            "right" => Some(at + 1),
            "up" => at.checked_sub(self.columns),
            "down" => Some(at + self.columns),
            _ => return,
        };
        if let Some(&card) = next.and_then(|next| shown.get(next)) {
            window.focus(&self.cards[card], cx);
            cx.notify();
        }
        cx.stop_propagation();
    }

    fn check(
        &self,
        id: &'static str,
        label: &'static str,
        on: bool,
        set: impl Fn(&mut Settings, bool) + 'static,
        cx: &mut Context<Self>,
    ) -> Checkbox {
        let this = cx.entity().downgrade();
        Checkbox::new(id, label, on)
            .compact()
            .on_change(move |on, _, cx| {
                let _ = this.update(cx, |this, cx| this.edit(cx, |draft| set(draft, on)));
            })
    }

    fn logger_settings(&mut self, _: f32, _: &mut Window, cx: &mut Context<Self>) -> AnyElement {
        let c = theme(cx).settings_colors();
        let draft = &self.draft;
        let entries: Vec<SharedString> = self
            .store
            .read(cx)
            .message_log()
            .iter()
            .cloned()
            .map(SharedString::from)
            .collect();
        let has_log = !entries.is_empty();
        let filters = div()
            .child(self.check(
                "addon-log-edits",
                "Log edited messages",
                draft.log_edits,
                |s, on| s.log_edits = on,
                cx,
            ))
            .child(self.check(
                "addon-log-deletes",
                "Log deleted messages",
                draft.log_deletes,
                |s, on| s.log_deletes = on,
                cx,
            ))
            .child(self.check(
                "addon-log-bots",
                "Log bot messages",
                draft.log_bots,
                |s, on| s.log_bots = on,
                cx,
            ))
            .child(self.check(
                "addon-log-own",
                "Log my own messages",
                draft.log_own_messages,
                |s, on| s.log_own_messages = on,
                cx,
            ));
        let buttons = div()
            .flex()
            .items_center()
            .gap(px(6.))
            .pt(px(2.))
            .pb(px(6.))
            .child(
                Button::new("addon-open-log", "Open log window")
                    .compact()
                    .disabled(!draft.message_log)
                    .on_click(cx.listener(|this, _, _, cx| {
                        if this.apply(cx) {
                            cx.emit(AddonsEvent::OpenMessageLog);
                        }
                    })),
            )
            .child(
                Button::new("addon-clear-log", "Clear history")
                    .compact()
                    .disabled(!has_log)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store
                            .update(cx, |store, cx| store.clear_message_log(cx));
                    })),
            );
        let retention = field("Keep message log", COLUMN_LABEL, self.log_retention.clone());
        let log = if has_log {
            div()
                .id("addon-session-log-list")
                .role(Role::List)
                .aria_label("Session message log")
                .flex()
                .flex_col()
                .max_h(px(150.))
                .overflow_y_scroll()
                .bg(c.base)
                .border_1()
                .border_color(c.line)
                .rounded(px(3.))
                .children(entries.into_iter().enumerate().map(|(index, entry)| {
                    div()
                        .id(("addon-log-entry", index))
                        .role(Role::ListItem)
                        .flex_none()
                        .w_full()
                        .min_w_0()
                        .px(px(6.))
                        .py(px(4.))
                        .border_b_1()
                        .border_color(c.line)
                        .child(entry)
                }))
                .into_any_element()
        } else {
            div()
                .pl(px(2.))
                .text_color(c.faint)
                .child("No edits or deletions logged yet.")
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .gap(px(6.))
            .child(group("Filters", filters, &c))
            .child(group(
                "Message log",
                div().child(retention).child(buttons).child(log),
                &c,
            ))
            .into_any_element()
    }

    /// The header shared by both views: the count, the search and the chips.
    fn gallery_header(&self, shown: usize, window: &Window, cx: &mut Context<Self>) -> Div {
        let c = theme(cx).settings_colors();
        let count = if shown == ADDONS.len() {
            format!("{shown} add-ons")
        } else {
            format!("{shown} of {} add-ons", ADDONS.len())
        };
        let chip =
            |id: SharedString, label: &'static str, filter: AddonFilter, cx: &mut Context<Self>| {
                let on = self.filter == filter;
                div()
                    .id(id)
                    .role(Role::Button)
                    .aria_label(label)
                    .aria_selected(on)
                    .flex()
                    .flex_none()
                    .items_center()
                    .h(px(20.))
                    .px(px(8.))
                    .rounded(px(10.))
                    .border_1()
                    .border_color(if on { c.accent } else { c.line })
                    .when(on, |this| this.bg(c.selection))
                    .when(!on, |this| this.hover(move |style| style.bg(c.hover)))
                    .cursor_pointer()
                    .focusable()
                    .tab_index(0)
                    .focus_visible(move |style| style.border_color(c.ink))
                    .on_click(cx.listener(move |this, _, _, cx| this.set_filter(filter, cx)))
                    .child(label)
            };
        let fixed = [("All", AddonFilter::All), ("Enabled", AddonFilter::Enabled)]
            .map(|(label, filter)| chip(label.into(), label, filter, cx));
        let tagged: Vec<_> = tags()
            .into_iter()
            .map(|tag| {
                chip(
                    format!("addon-tag-{tag}").into(),
                    tag,
                    AddonFilter::Tag(tag),
                    cx,
                )
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .flex_none()
            .gap(px(6.))
            .px(px(PAGE_PAD))
            .pt(px(8.))
            .pb(px(8.))
            .child(div().text_color(c.faint).child(count))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.))
                    .child(symbol("\u{e721}", px(13.), cx).text_color(c.faint))
                    .child(div().flex_1().min_w_0().child(compact_text_field(
                        &self.search,
                        "Search add-ons",
                        window,
                        cx,
                    ))),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap(px(4.))
                    .children(fixed)
                    .child(div().flex_none().w(px(1.)).h(px(14.)).mx(px(3.)).bg(c.line))
                    .children(tagged),
            )
    }

    fn card(&self, index: usize, width: f32, cx: &mut Context<Self>) -> Stateful<Div> {
        let c = theme(cx).settings_colors();
        let addon = &ADDONS[index];
        let on = (addon.enabled)(&self.draft);
        let this = cx.entity().downgrade();
        let switch = Switch::new(
            SharedString::from(format!("addon-switch-{}", addon.id)),
            format!("Enable {}", addon.name),
            on,
        )
        .on_change(move |on, _, cx| {
            let _ = this.update(cx, |this, cx| {
                this.edit(cx, |draft| (ADDONS[index].enable)(draft, on));
            });
        });
        div()
            .id(addon.id)
            .role(Role::Button)
            .aria_label(format!("{} settings", addon.name))
            .flex()
            .flex_col()
            .flex_none()
            .w(px(width))
            .gap(px(5.))
            .p(px(8.))
            .border_1()
            .border_color(c.line)
            .rounded(px(4.))
            .bg(c.base)
            .cursor_pointer()
            .track_focus(&self.cards[index])
            .debug_selector(move || format!("card-{}", ADDONS[index].id))
            .hover(move |style| style.border_color(c.accent))
            .focus_visible(move |style| style.border_color(c.accent).bg(c.hover))
            .on_click(cx.listener(move |this, _, window, cx| {
                this.show(ADDONS[index].id, window, cx);
            }))
            .on_key_down(cx.listener(move |this, event, window, cx| {
                this.card_key(index, event, window, cx);
            }))
            .child(
                div()
                    .flex()
                    .items_start()
                    .gap(px(6.))
                    .child(
                        symbol(addon.glyph, px(14.), cx)
                            .flex_none()
                            .w(px(18.))
                            .h(px(16.))
                            .text_color(if on { c.accent } else { c.faint }),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(addon.name),
                    )
                    .child(
                        div()
                            .flex_none()
                            .debug_selector(move || format!("switch-{}", ADDONS[index].id))
                            .child(switch),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(4.))
                    .text_size(px(10.5))
                    .line_height(px(14.))
                    .text_color(c.faint)
                    .children(addon.tags.iter().map(|&tag| {
                        div()
                            .flex_none()
                            .px(px(6.))
                            .rounded(px(7.))
                            .bg(c.hover)
                            .child(tag)
                    })),
            )
            .child(div().text_color(c.faint).child(addon.summary))
    }

    fn gallery(&mut self, width: f32, window: &Window, cx: &mut Context<Self>) -> Div {
        let c = theme(cx).settings_colors();
        let shown = self.shown(cx);
        let content = width - 2. * PAGE_PAD - 2.;
        self.columns = (((content + GAP) / (CARD + GAP)) as usize).max(1);
        let card = ((content - GAP * (self.columns - 1) as f32) / self.columns as f32).floor();
        // A card reached by keyboard is scrolled into view.
        let focused = shown
            .iter()
            .position(|&i| self.cards[i].contains_focused(window, cx));
        if let Some(at) = focused
            && focused != self.focused
            && window.last_input_was_keyboard()
        {
            self.grid_scroll.scroll_to_item(at);
        }
        self.focused = focused;

        let body = if shown.is_empty() {
            div()
                .flex()
                .flex_col()
                .flex_1()
                .items_center()
                .pt(px(24.))
                .gap(px(8.))
                .text_color(c.faint)
                .child("No add-ons match.")
                .child(
                    Button::new("addon-show-all", "Show all")
                        .compact()
                        .on_click(cx.listener(|this, _, window, cx| {
                            this.search("", window, cx);
                            this.set_filter(AddonFilter::All, cx);
                        })),
                )
                .into_any_element()
        } else {
            let cards: Vec<_> = shown.iter().map(|&i| self.card(i, card, cx)).collect();
            div()
                .id("addon-grid")
                .role(Role::List)
                .aria_label("Add-ons")
                .flex()
                .flex_wrap()
                .content_start()
                .flex_1()
                .min_h_0()
                .overflow_y_scroll()
                .track_scroll(&self.grid_scroll)
                .gap(px(GAP))
                .px(px(PAGE_PAD))
                .pb(px(10.))
                .children(cards)
                .into_any_element()
        };
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_h_0()
            .child(self.gallery_header(shown.len(), window, cx))
            .child(body)
    }

    fn detail(
        &mut self,
        index: usize,
        width: f32,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let c = theme(cx).settings_colors();
        let addon = &ADDONS[index];
        let inner = form::inner_width(width - 2. * PAGE_PAD - 2.);
        let settings = addon.settings.map(|draw| draw(self, inner, window, cx));
        form::page(addon.id)
            .track_scroll(&self.detail_scroll)
            .child(
                div().flex().flex_none().child(
                    Button::new("addon-back", "Back")
                        .compact()
                        .tooltip("Back to all add-ons (Esc)")
                        .focus_handle(&self.back)
                        .on_click(cx.listener(|this, _, window, cx| this.back(window, cx))),
                ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_none()
                    .ml(px(2.))
                    .child(
                        div()
                            .text_size(px(16.))
                            .line_height(px(22.))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(addon.name),
                    )
                    .child(div().text_color(c.faint).child(addon.description))
                    .child(div().flex().pt(px(8.)).child(self.check(
                        "addon-enabled",
                        "Enabled",
                        (addon.enabled)(&self.draft),
                        addon.enable,
                        cx,
                    ))),
            )
            .children(settings)
    }
}

impl Render for Addons {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).settings_colors();
        let width = f32::from(window.viewport_size().width);
        let view = match self.open {
            Some(index) => self.detail(index, width, window, cx).into_any_element(),
            None => self.gallery(width, window, cx).into_any_element(),
        };
        let footer = form::footer(
            self.feedback.clone(),
            |this: &mut Self, _, cx| this.restore_defaults(cx),
            Self::ok,
            Self::cancel,
            |this, _, cx| {
                this.apply(cx);
            },
            cx,
        );
        let body = div()
            .id("addons")
            .flex()
            .flex_col()
            .size_full()
            .text_size(TEXT)
            .line_height(LINE)
            .text_color(c.ink)
            .child(div().flex().flex_col().flex_1().min_h_0().child(view))
            .child(footer);
        let scale = window.scale_factor();
        let mut frame = Frame::new("Add-ons - Houki", &self.focus, body)
            .icon(art::icon(cx, (16. * scale).round() as u32));
        if let Some(active) = self.active {
            frame = frame.active(active);
        }
        div()
            .size_full()
            .on_key_down(cx.listener(Self::key))
            .child(frame)
    }
}

#[cfg(test)]
mod tests;

#[cfg(test)]
mod retention_tests {
    use super::*;

    #[test]
    fn addon_settings_copy_and_follow_message_log_retention() {
        let from = Settings {
            message_log_retention: MessageLogRetention::Days7,
            ..Settings::default()
        };
        let mut to = Settings::default();
        copy_addon_settings(&from, &mut to);
        assert_eq!(to.message_log_retention, MessageLogRetention::Days7);

        let seen = Settings::default();
        let mut draft = Settings::default();
        follow(&mut draft, &seen, &from);
        assert_eq!(draft.message_log_retention, MessageLogRetention::Days7);
    }
}
