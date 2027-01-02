//! The message list: virtualised, variable height and anchored to the bottom. It follows new
//! messages only while the reader is at the bottom, and keeps their place when older
//! history is put in front. Rows also remember which covers the reader has opened, show
//! their quick actions on hover, and the list scrolls itself while a selection is dragged
//! past an edge.

use crate::{
    icons::{glyph, symbol},
    media,
    messages::inline::{self, Inline, Key, RowMedia},
    messages::parts::{self, MediaBox, Part, PartPainter},
    rich_text::{Link, OnLink, RichContent, RichText, Selection, TextPos, selection},
    theme::{Theme, theme},
    ui::{Presence, ScrollSource, Scrollbar},
};
use gpui::{
    App, AppContext as _, Bounds, ClipboardItem, Context, CursorStyle, DispatchPhase, Entity,
    EventEmitter, FocusHandle, Focusable, FollowMode, FontWeight, Hitbox, HitboxBehavior, Hsla,
    ImageSource, InteractiveElement as _, IntoElement, KeyBinding, ListAlignment, ListOffset,
    ListState, MouseButton, MouseDownEvent, MouseExitEvent, MouseMoveEvent, ParentElement as _,
    Pixels, PlatformInput, Point, Render, RenderImage, Role, ScrollEvent, SharedString,
    StatefulInteractiveElement as _, Styled as _, StyledImage as _, Task, WeakEntity, Window,
    actions, canvas, div, img, list, point, prelude::FluentBuilder as _, px,
};
use std::{cell::RefCell, collections::HashSet, rc::Rc, sync::Arc, time::Duration};

actions!(rich_text, [Copy, SelectAll, ClearSelection]);

const CONTEXT: &str = "ChatList";
/// Room between row keys, so a late message can be numbered between its neighbours.
const KEY_GAP: i64 = 1 << 20;
const SCROLL_TICK: Duration = Duration::from_millis(16);

/// Binds the list's clipboard and selection keys. Call once at startup.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("ctrl-c", Copy, Some(CONTEXT)),
        KeyBinding::new("ctrl-insert", Copy, Some(CONTEXT)),
        KeyBinding::new("ctrl-a", SelectAll, Some(CONTEXT)),
        KeyBinding::new("escape", ClearSelection, Some(CONTEXT)),
    ]);
}

#[derive(Clone, Debug)]
pub struct Reply {
    pub message_id: SharedString,
    /// Already shortened and free of newlines: "nico   What is…".
    pub text: SharedString,
}

#[derive(Clone, Debug)]
pub struct Picture {
    /// `None` shows the placeholder.
    pub image: Option<Arc<RenderImage>>,
    pub name: SharedString,
    pub width: Pixels,
    pub height: Pixels,
}

#[derive(Clone, Debug)]
pub struct Reaction {
    /// A Unicode sequence, or `:name:` for a custom emoji.
    pub emoji: SharedString,
    /// Looked up when drawn if `None`.
    pub image: Option<Arc<RenderImage>>,
    /// The artwork of a custom emoji, loaded when drawn.
    pub art: Option<media::Source>,
    pub count: u32,
    pub mine: bool,
}

/// A line the client writes itself, such as a join or a pin.
#[derive(Clone, Debug)]
pub struct System {
    pub glyph: SharedString,
    pub font: SharedString,
    /// Joins and accepted friend requests are drawn in the good color.
    pub good: bool,
}

/// The actions a row offers while the pointer is over it.
#[derive(Clone, Copy, Debug, Default)]
pub struct Quick {
    pub react: bool,
    pub reply: bool,
    pub edit: bool,
}

/// Everything one row shows, already formatted.
#[derive(Clone, Debug)]
pub struct ChatMessage {
    pub id: SharedString,
    pub author: SharedString,
    /// Index into the theme's seven author colors.
    pub color: usize,
    pub avatar: Option<Arc<RenderImage>>,
    /// The account's own picture (see [`crate::face`]), loaded when drawn.
    pub face: Option<SharedString>,
    /// Shown only when the status is known.
    pub presence: Option<Presence>,
    pub app: bool,
    /// Empty when timestamps are off.
    pub time: SharedString,
    pub reply: Option<Reply>,
    pub body: Arc<RichContent>,
    pub edited: bool,
    pub pinned: bool,
    pub deleted: bool,
    pub picture: Option<Picture>,
    pub reactions: Vec<Reaction>,
    /// Draw the name in the text color.
    pub plain_name: bool,
    /// Tooltip of the timestamp.
    pub full_time: SharedString,
    /// Tooltip of the name.
    pub handle: SharedString,
    /// "Mika used /roll".
    pub interaction: Option<SharedString>,
    /// "Only you can see this".
    pub ephemeral: bool,
    pub system: Option<System>,
    /// Files, pictures, cards and components, under the text.
    pub parts: Vec<Part>,
    pub quick: Option<Quick>,
}

impl ChatMessage {
    pub fn new(
        id: impl Into<SharedString>,
        author: impl Into<SharedString>,
        time: impl Into<SharedString>,
        body: RichContent,
    ) -> Self {
        Self {
            id: id.into(),
            author: author.into(),
            color: 0,
            avatar: None,
            face: None,
            presence: None,
            app: false,
            time: time.into(),
            reply: None,
            body: Arc::new(body),
            edited: false,
            pinned: false,
            deleted: false,
            picture: None,
            reactions: Vec::new(),
            plain_name: false,
            full_time: SharedString::default(),
            handle: SharedString::default(),
            interaction: None,
            ephemeral: false,
            system: None,
            parts: Vec::new(),
            quick: None,
        }
    }

    /// What a screen reader says for the row. Nothing under a closed cover is read.
    fn spoken(&self, opened: &dyn Fn(&SharedString) -> bool) -> String {
        let mut text = if self.time.is_empty() {
            format!("{}: ", self.author)
        } else {
            format!("{}, {}: ", self.author, self.time)
        };
        if let Some(reply) = &self.reply {
            text.push_str(&format!("replying to {}. ", reply.text));
        }
        // A hidden spoiler is not read out.
        text.push_str(&self.body.copy(0..self.body.len(), &HashSet::new()));
        if self.deleted {
            text.push_str(" Deleted.");
            return text;
        }
        parts::spoken(&self.parts, opened, &mut text);
        if let Some(picture) = &self.picture {
            text.push_str(&format!(" Image {}.", picture.name));
        }
        for reaction in &self.reactions {
            text.push_str(&format!(" {} {}.", reaction.emoji, reaction.count));
        }
        text
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum QuickAction {
    React(SharedString),
    Reply,
    Edit,
    More(Point<Pixels>),
}

#[derive(Clone, Debug)]
pub enum ChatEvent {
    Link(Link),
    /// The oldest loaded message is on screen; older history can be requested.
    ReachedTop,
    /// The newest message is on screen again.
    ReachedEnd,
    ToggleReaction {
        id: SharedString,
        index: usize,
    },
    /// "Jump to latest" while the newest messages are not loaded.
    LoadLatest,
    OpenImage {
        id: SharedString,
    },
    /// A picture in the box `key` of a message was clicked.
    OpenMedia {
        id: SharedString,
        key: SharedString,
    },
    Profile {
        id: SharedString,
    },
    ContextMenu {
        id: SharedString,
        position: Point<Pixels>,
    },
    Action {
        id: SharedString,
        action: QuickAction,
    },
    /// The button on a message's activity invite card was clicked.
    InviteAction {
        id: SharedString,
        action: parts::InviteAction,
    },
}

/// Sizes and faces of one list, from the settings of the account it shows.
#[derive(Clone, Debug, PartialEq)]
pub struct ChatStyle {
    pub text: Pixels,
    /// `None` hides avatars.
    pub avatar: Option<Pixels>,
    pub round_avatars: bool,
    /// Padding above and below a message.
    pub pad: Pixels,
    pub image_width: Pixels,
    pub chat_font: SharedString,
    pub code_font: SharedString,
}

/// Whether the view follows new messages.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Follow {
    #[default]
    AtBottom,
    Always,
    Manual,
}

/// Scrolling preferences.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scrolling {
    pub follow: Follow,
    pub invert_wheel: bool,
    /// Percent.
    pub wheel_speed: u32,
    /// Ctrl+Shift-click opens every cover in view.
    pub reveal_all: bool,
}

impl Default for Scrolling {
    fn default() -> Self {
        Self {
            follow: Follow::AtBottom,
            invert_wheel: false,
            wheel_speed: 100,
            reveal_all: false,
        }
    }
}

struct Row {
    /// Orders rows for selection; unchanged when history is prepended.
    key: i64,
    message: ChatMessage,
    /// The body as drawn: an edited message carries its mark at the end of the text.
    shown: Arc<RichContent>,
}

impl Row {
    fn new(key: i64, message: ChatMessage) -> Rc<Self> {
        let shown = if message.edited && message.system.is_none() {
            Arc::new(message.body.with_mark("   (edited)"))
        } else {
            message.body.clone()
        };
        Rc::new(Self {
            key,
            message,
            shown,
        })
    }
}

#[derive(Default)]
struct Drag {
    /// Pixels per tick; negative scrolls up.
    speed: f32,
    /// The last pointer position, replayed so the selection follows the scroll.
    event: Option<MouseMoveEvent>,
    task: Option<Task<()>>,
}

pub struct ChatList {
    rows: Vec<Rc<Row>>,
    state: ListState,
    selection: Entity<Selection>,
    jumped: Option<SharedString>,
    /// Newer messages exist that are not loaded.
    detached: bool,
    /// Newer messages were out of view when last drawn.
    below: bool,
    requested_top: bool,
    /// Opened covers as (message, cover key).
    opened: HashSet<(SharedString, SharedString)>,
    style: Option<ChatStyle>,
    scrolling: Scrolling,
    /// The row under the pointer, its quick actions included.
    hovered: Option<SharedString>,
    /// Set by a scroll, or by the pointer leaving the window: no row is hovered again until
    /// it moves.
    await_move: bool,
    /// Messages that arrived unread, shown on the jump button.
    unread: u32,
    drag: Drag,
    /// Where the rows on screen were last drawn, by row key. The list itself cannot say
    /// while it is at the bottom.
    placed: Placed,
    /// Players, animations and what the reader asked to load.
    inline: Inline,
}

type Placed = Rc<RefCell<Vec<(i64, Bounds<Pixels>)>>>;

impl EventEmitter<ChatEvent> for ChatList {}

impl Focusable for ChatList {
    fn focus_handle(&self, cx: &App) -> FocusHandle {
        self.selection.read(cx).focus_handle().clone()
    }
}

impl ChatList {
    pub fn new(cx: &mut Context<Self>) -> Self {
        let state = ListState::new(0, ListAlignment::Bottom, px(200.))
            // Unmeasured rows count as two lines, so the scrollbar is steady from the start.
            .with_uniform_item_height(px(42.));
        state.set_follow_mode(FollowMode::Tail);
        let weak = cx.entity().downgrade();
        state.set_scroll_handler(move |event, _, cx| {
            let start = event.visible_range.start;
            let weak = weak.clone();
            // The list is borrowed while it reports the scroll.
            cx.defer(move |cx| {
                let _ = weak.update(cx, |this, cx| this.scrolled(start, cx));
            });
        });
        let selection = selection(cx);
        cx.observe(&selection, |_, _, cx| cx.notify()).detach();
        Self {
            rows: Vec::new(),
            state,
            selection,
            jumped: None,
            detached: false,
            requested_top: false,
            below: false,
            opened: HashSet::new(),
            style: None,
            scrolling: Scrolling::default(),
            hovered: None,
            await_move: false,
            unread: 0,
            drag: Drag::default(),
            placed: Placed::default(),
            inline: Inline::default(),
        }
    }

    fn scrolled(&mut self, first_visible: usize, cx: &mut Context<Self>) {
        if first_visible == 0 && !self.rows.is_empty() && !self.requested_top {
            self.requested_top = true;
            cx.emit(ChatEvent::ReachedTop);
        }
        self.drop_hover(cx);
        cx.notify();
    }

    /// No row is hovered until the pointer next moves.
    fn drop_hover(&mut self, cx: &mut Context<Self>) {
        self.await_move = true;
        if self.hovered.take().is_some() {
            cx.notify();
        }
    }

    /// Notes whether the pointer is over a row. Only a change redraws.
    fn point_at(&mut self, id: &SharedString, over: bool, cx: &mut Context<Self>) {
        let over = over
            && !self.await_move
            && !self.state.is_scrollbar_dragging()
            && !cx.has_active_drag();
        if over != (self.hovered.as_ref() == Some(id)) {
            self.hovered = over.then(|| id.clone());
            cx.notify();
        }
    }

    pub fn len(&self) -> usize {
        self.rows.len()
    }

    pub fn is_empty(&self) -> bool {
        self.rows.is_empty()
    }

    pub fn list_state(&self) -> &ListState {
        &self.state
    }

    pub fn selection(&self) -> &Entity<Selection> {
        &self.selection
    }

    pub fn message(&self, index: usize) -> Option<&ChatMessage> {
        self.rows.get(index).map(|row| &row.message)
    }

    pub fn is_following(&self) -> bool {
        self.state.is_following_tail()
    }

    pub fn index_of(&self, id: &str) -> Option<usize> {
        self.rows.iter().position(|row| row.message.id == id)
    }

    pub fn ids(&self) -> impl Iterator<Item = &SharedString> {
        self.rows.iter().map(|row| &row.message.id)
    }

    pub fn set_style(&mut self, style: Option<ChatStyle>, cx: &mut Context<Self>) {
        if self.style != style {
            self.style = style;
            self.state.remeasure();
            cx.notify();
        }
    }

    /// Whether the viewport sits at the newest message. GPUI's `is_scrolled_to_end` returns
    /// `None` whenever off-screen items are unmeasured, so fall back to the drawn rows.
    pub fn at_end(&self) -> bool {
        if self.rows.is_empty() || self.state.is_following_tail() {
            return true;
        }
        if let Some(at_end) = self.state.is_scrolled_to_end() {
            return at_end;
        }
        let view = self.state.viewport_bounds();
        let placed = self.placed.borrow();
        if view.size.height <= px(0.) || placed.is_empty() {
            return true;
        }
        let last_key = self.rows.last().map(|r| r.key);
        placed.iter().any(|&(key, bounds)| {
            Some(key) == last_key && bounds.bottom() <= view.bottom() + px(1.)
        })
    }

    pub fn set_scrolling(&mut self, scrolling: Scrolling, cx: &mut Context<Self>) {
        if self.scrolling == scrolling {
            return;
        }
        let follow_changed = self.scrolling.follow != scrolling.follow;
        self.scrolling = scrolling;
        if follow_changed {
            if scrolling.follow == Follow::Manual {
                self.freeze();
                self.state.set_follow_mode(FollowMode::Normal);
            } else {
                let was_at_end = self.at_end();
                self.state.set_follow_mode(FollowMode::Tail);
                if !was_at_end {
                    self.state.pause_following_tail();
                }
            }
        }
        cx.notify();
    }

    /// The rows on screen, top first, with where they were drawn.
    fn visible_rows(&self) -> Vec<(usize, Bounds<Pixels>)> {
        let view = self.state.viewport_bounds();
        let mut visible: Vec<_> = self
            .placed
            .borrow()
            .iter()
            .filter(|(_, b)| b.bottom() > view.top() && b.top() < view.bottom())
            .filter_map(|&(key, bounds)| {
                let at = self.rows.binary_search_by_key(&key, |row| row.key).ok()?;
                Some((at, bounds))
            })
            .collect();
        visible.sort_by_key(|(at, _)| *at);
        visible
    }

    /// Pins the view to the row now at the top, so added rows do not move it.
    fn freeze(&mut self) {
        let view = self.state.viewport_bounds();
        if let Some(&(item_ix, bounds)) = self.visible_rows().first() {
            self.state.scroll_to(ListOffset {
                item_ix,
                offset_in_item: (view.top() - bounds.top()).max(px(0.)),
            });
        }
    }

    fn numbered(first_key: i64, messages: Vec<ChatMessage>) -> impl Iterator<Item = Rc<Row>> {
        messages
            .into_iter()
            .enumerate()
            .map(move |(at, message)| Row::new(first_key + at as i64 * KEY_GAP, message))
    }

    /// Replaces the conversation and shows its newest message.
    pub fn set_messages(&mut self, messages: Vec<ChatMessage>, cx: &mut Context<Self>) {
        let count = messages.len();
        self.rows = Self::numbered(0, messages).collect();
        self.state.reset_with_uniform_height(count, px(42.));
        self.state
            .set_follow_mode(if self.scrolling.follow == Follow::Manual {
                FollowMode::Normal
            } else {
                FollowMode::Tail
            });
        self.selection.update(cx, |selection, _| selection.reset());
        self.opened.clear();
        self.inline.reset();
        self.hovered = None;
        self.await_move = false;
        self.jumped = None;
        self.unread = 0;
        self.requested_top = false;
        cx.notify();
    }

    /// The same messages formatted again, without moving what is on screen. Anything else
    /// replaces the conversation.
    pub fn refresh(&mut self, messages: Vec<ChatMessage>, cx: &mut Context<Self>) {
        let same = messages.len() == self.rows.len()
            && messages
                .iter()
                .zip(&self.rows)
                .all(|(new, old)| new.id == old.message.id);
        if !same {
            self.set_messages(messages, cx);
            return;
        }
        for (row, message) in self.rows.iter_mut().zip(messages) {
            *row = Row::new(row.key, message);
        }
        self.state.remeasure();
        cx.notify();
    }

    /// Adds newer messages. The view moves only if it was already at the bottom, unless
    /// the settings say always or never.
    pub fn append(&mut self, messages: Vec<ChatMessage>, cx: &mut Context<Self>) {
        let at = self.rows.len();
        for (offset, message) in messages.into_iter().enumerate() {
            self.insert(at + offset, message, cx);
        }
    }

    /// Puts one message at `index`.
    pub fn insert(&mut self, index: usize, message: ChatMessage, cx: &mut Context<Self>) {
        let index = index.min(self.rows.len());
        let before = index.checked_sub(1).map(|at| self.rows[at].key);
        let after = self.rows.get(index).map(|row| row.key);
        let key = match (before, after) {
            (None, None) => 0,
            (Some(before), None) => before + KEY_GAP,
            (None, Some(after)) => after - KEY_GAP,
            // Twenty messages could be squeezed between two before this repeats a key,
            // which only confuses a selection.
            (Some(before), Some(after)) => before + (after - before) / 2,
        };
        let at_end = index == self.rows.len();
        // Counted for the jump button while the reader is elsewhere.
        if at_end && !self.at_end() {
            self.unread += 1;
        }
        if at_end && self.scrolling.follow == Follow::Manual {
            self.freeze();
        }
        self.rows.insert(index, Row::new(key, message));
        self.state.splice(index..index, 1);
        if at_end && self.scrolling.follow == Follow::Always {
            self.state.set_follow_mode(FollowMode::Tail);
        }
        cx.notify();
    }

    /// Puts older history in front without moving what is on screen.
    pub fn prepend(&mut self, messages: Vec<ChatMessage>, cx: &mut Context<Self>) {
        let count = messages.len();
        self.requested_top = false;
        if count == 0 {
            return;
        }
        let key = self
            .rows
            .first()
            .map_or(0, |row| row.key - count as i64 * KEY_GAP);
        self.rows
            .splice(0..0, Self::numbered(key, messages).collect::<Vec<_>>());
        self.state.splice(0..0, count);
        cx.notify();
    }

    /// Changes one message in place.
    pub fn update(
        &mut self,
        id: &str,
        change: impl FnOnce(&mut ChatMessage),
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let old = &self.rows[index];
        let mut message = old.message.clone();
        change(&mut message);
        let key = old.key;
        if old.message.body.text() != message.body.text() {
            // Different text may hide different things.
            self.selection.update(cx, |selection, _| {
                selection.clear();
                selection.forget(key);
            });
        }
        self.rows[index] = Row::new(key, message);
        self.state.remeasure_items(index..index + 1);
        cx.notify();
        true
    }

    pub fn remove(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.rows.remove(index);
        self.state.splice(index..index + 1, 0);
        self.selection.update(cx, |selection, _| selection.clear());
        cx.notify();
        true
    }

    /// Scrolls a loaded message into view and marks it. Returns false if it is not loaded.
    pub fn jump_to(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        self.state.scroll_to(ListOffset {
            item_ix: index.saturating_sub(1),
            offset_in_item: px(0.),
        });
        self.jumped = Some(self.rows[index].message.id.clone());
        cx.notify();
        true
    }

    /// Says whether newer messages exist that are not loaded, as after a jump into history.
    pub fn set_detached(&mut self, detached: bool, cx: &mut Context<Self>) {
        if self.detached != detached {
            self.detached = detached;
            if !detached {
                self.scroll_to_latest(cx);
            }
            cx.notify();
        }
    }

    pub fn scroll_to_latest(&mut self, cx: &mut Context<Self>) {
        if self.scrolling.follow == Follow::Manual {
            self.state.scroll_to_end();
        } else {
            self.state.set_follow_mode(FollowMode::Tail);
        }
        self.jumped = None;
        cx.notify();
    }

    fn is_open(&self, message: &SharedString, key: &SharedString) -> bool {
        self.opened.contains(&(message.clone(), key.clone()))
    }

    pub(crate) fn open_cover(
        &mut self,
        message: SharedString,
        key: SharedString,
        cx: &mut Context<Self>,
    ) {
        let index = self.index_of(&message);
        if let Some(under) = index.and_then(|at| parts::under(&self.rows[at].message.parts, &key)) {
            self.inline.revealed(&message, under, true);
        }
        if self.opened.insert((message, key))
            && let Some(index) = index
        {
            self.state.remeasure_items(index..index + 1);
            cx.notify();
        }
    }

    pub(crate) fn start_media(
        &mut self,
        key: Key,
        media: &MediaBox,
        revealed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inline.start(key, media, revealed, window, cx);
    }

    /// A click on a video that has no player yet.
    pub(crate) fn play_media(
        &mut self,
        key: Key,
        media: &MediaBox,
        revealed: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.inline.start_now(key.clone());
        self.inline.start(key, media, revealed, window, cx);
    }

    pub(crate) fn load_media(&mut self, key: Key, cx: &mut Context<Self>) {
        self.inline.ask(key);
        cx.notify();
    }

    pub(crate) fn retry_media(&mut self, key: Key, media: &MediaBox, cx: &mut Context<Self>) {
        if let Some(gif) = self.inline.gif(&key) {
            gif.update(cx, |gif, cx| gif.retry(cx));
        } else if let Some(address) = &media.remote {
            media::forget(&media::Source::Remote(address.clone()), cx);
        }
        self.load_media(key, cx);
    }

    /// What the viewer should show for a clicked box.
    pub(crate) fn gallery(&self, id: &str, key: &str, cx: &mut App) -> Option<inline::Gallery> {
        let clicked = Key {
            message: id.to_string().into(),
            media: key.to_string().into(),
        };
        let rows = self
            .rows
            .iter()
            .filter(|row| !row.message.deleted)
            .map(|row| (&row.message.id, row.message.parts.as_slice()));
        inline::gallery(
            rows,
            &clicked,
            &|message, cover| self.is_open(message, cover),
            cx,
        )
    }

    #[cfg(test)]
    pub(crate) fn inline_live(&self) -> usize {
        self.inline.live()
    }

    #[cfg(test)]
    pub(crate) fn inline_idle(&self) -> bool {
        self.inline.is_idle()
    }

    #[cfg(test)]
    pub(crate) fn inline_player(&self, key: &Key) -> Option<&Entity<crate::video::MediaPlayer>> {
        self.inline.player(key)
    }

    /// Whether anything of this message is still covered.
    pub fn is_covered(&self, id: &str, cx: &App) -> bool {
        let Some(index) = self.index_of(id) else {
            return false;
        };
        let row = &self.rows[index];
        let mut keys = Vec::new();
        parts::covers(&row.message.parts, &mut keys);
        if keys.iter().any(|key| !self.is_open(&row.message.id, key)) {
            return true;
        }
        let selection = self.selection.read(cx);
        let mut covered = false;
        self.text_blocks(row, |block, content| {
            let open = selection.revealed_in(row.key, block);
            covered |= content
                .runs()
                .iter()
                .any(|run| run.style.spoiler.is_some_and(|id| !open.contains(&id)));
        });
        covered
    }

    /// The text blocks of a row that are showing, in reading order.
    fn text_blocks<'a>(&self, row: &'a Row, mut visit: impl FnMut(u32, &'a Arc<RichContent>)) {
        visit(0, &row.message.body);
        if row.message.deleted {
            return;
        }
        let mut block = 0;
        parts::walk_text(
            &row.message.parts,
            &mut block,
            true,
            &|key| self.is_open(&row.message.id, key),
            &mut |block, content, visible| {
                if visible {
                    visit(block, content);
                }
            },
        );
    }

    /// Opens every cover and spoiler of the rows on screen.
    pub fn reveal_visible(&mut self, cx: &mut Context<Self>) {
        for (ix, _) in self.visible_rows() {
            let row = self.rows[ix].clone();
            let mut keys = Vec::new();
            parts::covers(&row.message.parts, &mut keys);
            for key in keys {
                if let Some(under) = parts::under(&row.message.parts, &key) {
                    self.inline.revealed(&row.message.id, under, false);
                }
                self.opened.insert((row.message.id.clone(), key));
            }
            let mut spoilers = Vec::new();
            self.text_blocks(&row, |block, content| {
                for run in content.runs() {
                    if let Some(id) = run.style.spoiler {
                        spoilers.push((block, id));
                    }
                }
            });
            self.selection.update(cx, |selection, cx| {
                for (block, id) in spoilers {
                    selection.reveal(row.key, block, id);
                }
                cx.notify();
            });
            self.state.remeasure_items(ix..ix + 1);
        }
        cx.notify();
    }

    /// What a screen reader says for one message.
    pub fn spoken(&self, id: &str) -> Option<String> {
        let row = &self.rows[self.index_of(id)?];
        Some(
            row.message
                .spoken(&|key| self.is_open(&row.message.id, key)),
        )
    }

    /// The selected text, one line per block.
    pub fn selected_text(&self, cx: &App) -> Option<String> {
        let selection = self.selection.read(cx);
        let (start, end) = selection.range()?;
        let mut lines = Vec::new();
        for row in &self.rows {
            if row.key < start.message || row.key > end.message {
                continue;
            }
            // The "(edited)" mark is not part of what was said.
            self.text_blocks(row, |block, content| {
                if let Some(range) = selection.range_in(row.key, block, content.len()) {
                    lines.push(content.copy(range, &selection.revealed_in(row.key, block)));
                }
            });
        }
        let text = lines.join("\n");
        (!text.is_empty()).then_some(text)
    }

    /// Selects all the text of one message.
    pub fn select_message(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(index) = self.index_of(id) else {
            return;
        };
        let key = self.rows[index].key;
        self.select(key, key, cx);
        self.selection
            .read(cx)
            .focus_handle()
            .clone()
            .focus(window, cx);
    }

    fn select(&mut self, first: i64, last: i64, cx: &mut Context<Self>) {
        let start = TextPos {
            message: first,
            block: 0,
            offset: 0,
        };
        let end = TextPos {
            message: last,
            block: u32::MAX,
            offset: usize::MAX,
        };
        self.selection.update(cx, |selection, cx| {
            selection.begin(start, end);
            selection.end_drag();
            cx.notify();
        });
    }

    fn copy(&mut self, _: &Copy, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(text) = self.selected_text(cx) {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    fn select_all(&mut self, _: &SelectAll, _: &mut Window, cx: &mut Context<Self>) {
        let (Some(first), Some(last)) = (self.rows.first(), self.rows.last()) else {
            return;
        };
        let (first, last) = (first.key, last.key);
        self.select(first, last, cx);
    }

    fn clear_selection(&mut self, _: &ClearSelection, _: &mut Window, cx: &mut Context<Self>) {
        if self.selection.read(cx).range().is_none() {
            // Escape is not ours then.
            cx.propagate();
            return;
        }
        self.selection.update(cx, |selection, cx| {
            selection.clear();
            cx.notify();
        });
    }

    /// Scrolls by hand, keeping the follow state and the older-history request honest.
    pub fn scroll_by(&mut self, distance: Pixels, cx: &mut Context<Self>) {
        // Measured in pixels from the top: GPUI's `scroll_px_offset_for_scrollbar` reports
        // the full content height (past `max_offset`) while following the tail, and
        // `set_offset_from_scrollbar` stops following when `end == 0`.
        let end = self.state.max_offset_for_scrollbar().y;
        if end <= px(0.) {
            self.scrolled(0, cx);
            return;
        }
        let at = (-self.state.scroll_px_offset_for_scrollbar().y)
            .max(px(0.))
            .min(end);
        let to = (at + distance).max(px(0.)).min(end);
        self.state.set_offset_from_scrollbar(point(px(0.), -to));
        let first = if to <= px(0.) {
            0
        } else {
            self.state.logical_scroll_top().item_ix
        };
        self.scrolled(first, cx);
    }

    /// A pointer move during a selection drag: starts or stops scrolling.
    fn drag_moved(
        &mut self,
        event: &MouseMoveEvent,
        view: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if event.pressed_button != Some(MouseButton::Left) {
            self.drag.speed = 0.;
            self.drag.task = None;
            self.selection.update(cx, |selection, _| {
                selection.end_drag();
            });
            return;
        }
        if !self.selection.read(cx).is_dragging() {
            self.drag.speed = 0.;
            self.drag.task = None;
            return;
        }
        let y = event.position.y;
        let past = if y < view.top() {
            -((view.top() - y).as_f32() + 6.)
        } else if y > view.bottom() {
            (y - view.bottom()).as_f32() + 6.
        } else {
            0.
        };
        // Faster the further out, up to about 1900 px a second.
        self.drag.speed = (past / 2.).clamp(-30., 30.);
        self.drag.event = Some(event.clone());
        if self.drag.speed == 0. || self.drag.task.is_some() {
            return;
        }
        let list = cx.entity().downgrade();
        self.drag.task = Some(window.spawn(cx, async move |cx| {
            loop {
                cx.background_executor().timer(SCROLL_TICK).await;
                let going = cx.update(|window, cx| {
                    let Some(event) = list
                        .update(cx, |this, cx| this.drag_tick(cx))
                        .ok()
                        .flatten()
                    else {
                        return false;
                    };
                    // Outside the list's own update: the text blocks and this list both
                    // listen for the move.
                    window.dispatch_event(PlatformInput::MouseMove(event), cx);
                    true
                });
                if !matches!(going, Ok(true)) {
                    break;
                }
            }
        }));
    }

    fn drag_tick(&mut self, cx: &mut Context<Self>) -> Option<MouseMoveEvent> {
        if self.drag.speed == 0. || !self.selection.read(cx).is_dragging() {
            self.drag.speed = 0.;
            self.drag.task = None;
            return None;
        }
        let distance = px(self.drag.speed);
        self.scroll_by(distance, cx);
        self.selection.update(cx, |selection, _| selection.redrag());
        cx.notify();
        self.drag.event.clone()
    }

    /// Listens for what the list element does not: drags past its edge, the wheel
    /// preferences and Ctrl+Shift-click.
    fn gestures(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let list = cx.entity().downgrade();
        let scrolling = self.scrolling;
        let selection = self.selection.clone();
        canvas(
            |bounds, window, _| window.insert_hitbox(bounds, HitboxBehavior::Normal),
            move |bounds, hitbox, window, cx| {
                if selection.read(cx).is_dragging() {
                    let moved = list.clone();
                    window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
                        if phase == DispatchPhase::Capture {
                            let _ = moved
                                .update(cx, |this, cx| this.drag_moved(event, bounds, window, cx));
                        }
                    });
                }
                if scrolling.wheel_speed != 100 || scrolling.invert_wheel {
                    let wheel = list.clone();
                    let hitbox = hitbox.clone();
                    window.on_mouse_event(move |event: &ScrollEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture || !hitbox.should_handle_scroll(window) {
                            return;
                        }
                        let sign = if scrolling.invert_wheel { 1. } else { -1. };
                        // 16 px a line, as the C# client counts it.
                        let delta = event.delta.pixel_delta(px(16.)).y;
                        let distance = delta * (sign * scrolling.wheel_speed as f32 / 100.);
                        cx.stop_propagation();
                        let _ = wheel.update(cx, |this, cx| this.scroll_by(distance, cx));
                    });
                }
                if scrolling.reveal_all {
                    let all = list.clone();
                    window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
                        if phase != DispatchPhase::Capture
                            || event.button != MouseButton::Left
                            || !event.modifiers.control
                            || !event.modifiers.shift
                            || !hitbox.is_hovered(window)
                        {
                            return;
                        }
                        cx.stop_propagation();
                        let _ = all.update(cx, |this, cx| this.reveal_visible(cx));
                    });
                }
            },
        )
        .absolute()
        .inset_0()
    }
}

struct RowParts {
    selection: Entity<Selection>,
    owner: WeakEntity<ChatList>,
    theme: Rc<Theme>,
    style: ChatStyle,
    on_link: OnLink,
    jumped: bool,
    hovered: bool,
    opened: HashSet<SharedString>,
    /// Too narrow for the whole toolbar.
    narrow: bool,
    placed: Placed,
    media: RowMedia,
}

fn emit(owner: &WeakEntity<ChatList>, event: ChatEvent, cx: &mut App) {
    let _ = owner.update(cx, |_, cx| cx.emit(event));
}

fn presence_dot(presence: Presence, theme: &Theme) -> gpui::Div {
    let c = theme.colors;
    let color: Hsla = match presence {
        Presence::Online => c.good,
        Presence::Idle => c.idle,
        Presence::DoNotDisturb => c.danger,
        Presence::Offline => c.faint,
    };
    div()
        .flex_none()
        .size(px(7.))
        .mt(px(6.))
        .mr(px(5.))
        .rounded(px(3.5))
        .bg(color)
}

/// An emoji picture, or its system glyph while there is none. A custom emoji without
/// artwork shows its initial.
fn emoji_picture(emoji: &SharedString, size: f32, parts: &RowParts, cx: &mut App) -> gpui::Div {
    let custom = emoji.starts_with(':') && emoji.ends_with(':') && emoji.len() > 2;
    let found = if custom {
        None
    } else {
        media::emoji(emoji, cx)
    };
    let holder = div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(px(size));
    match found {
        Some(image) => holder.child(img(ImageSource::Render(image)).size(px(size))),
        None if custom => {
            let initial = emoji
                .chars()
                .nth(1)
                .map_or_else(String::new, |c| c.to_uppercase().to_string());
            holder
                .bg(parts.theme.colors.hover)
                .rounded(px(3.))
                .text_size(px(size * 0.6))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(parts.theme.colors.ink)
                .child(SharedString::from(initial))
        }
        None => holder.text_size(px(size * 0.85)).child(emoji.clone()),
    }
}

fn chip(
    parts: &RowParts,
    row: &Row,
    index: usize,
    reaction: &Reaction,
    cx: &mut App,
) -> impl IntoElement + use<> {
    let c = parts.theme.colors;
    let owner = parts.owner.clone();
    let id = row.message.id.clone();
    let label = format!(
        "{} {}, {}",
        reaction.emoji,
        reaction.count,
        if reaction.mine {
            "remove your reaction"
        } else {
            "add this reaction"
        }
    );
    let found = reaction
        .image
        .clone()
        .or_else(|| media::get(reaction.art.as_ref()?, cx));
    let picture = match found {
        Some(image) => div()
            .flex_none()
            .child(crate::motion::picture(image, px(18.))),
        None => emoji_picture(&reaction.emoji, 18., parts, cx),
    };
    div()
        .id(("reaction", index))
        .role(Role::Button)
        .aria_label(SharedString::from(label))
        .aria_selected(reaction.mine)
        .focusable()
        .tab_index(0)
        .flex()
        .flex_none()
        .items_center()
        .mt(px(3.))
        .mr(px(4.))
        // The 1 px border stands in for part of the compact chip's horizontal padding.
        .px(px(4.))
        .border_1()
        .border_color(Hsla::transparent_black())
        .bg(if reaction.mine { c.selection } else { c.hover })
        .text_color(if reaction.mine { c.accent } else { c.ink })
        .text_size(px(12.))
        .line_height(px(16.))
        .hover(move |style| style.border_color(c.accent))
        .focus_visible(move |style| style.border_color(c.accent))
        .on_click(move |_, _, cx| {
            emit(
                &owner,
                ChatEvent::ToggleReaction {
                    id: id.clone(),
                    index,
                },
                cx,
            )
        })
        .child(picture)
        .child(SharedString::from(format!("\u{2002}{}", reaction.count)))
}

const QUICK_HEIGHT: f32 = 24.;

/// Where the quick actions sit in their row. A one line system row has no room to spare.
fn quick_top(message: &ChatMessage) -> f32 {
    if message.system.is_some() { 0. } else { 2. }
}

/// The quick actions floating over the top right of a hovered row.
fn toolbar(row: &Row, quick: Quick, parts: &RowParts, cx: &mut App) -> gpui::Div {
    let c = parts.theme.colors;
    let selector = row.message.id.clone();
    let mut bar = div()
        .debug_selector(move || format!("bar-{selector}"))
        .absolute()
        .top(px(quick_top(&row.message)))
        .right(px(9.))
        .flex()
        .bg(c.bar)
        // Covers the text under it but lets the wheel through to the list.
        .block_mouse_except_scroll();
    let mut serial = 0usize;
    let mut button = |label: SharedString, content: gpui::Div, action: QuickAction| {
        serial += 1;
        let (owner, id) = (parts.owner.clone(), row.message.id.clone());
        div()
            .id(("quick", serial))
            .role(Role::Button)
            .aria_label(label.clone())
            .tooltip(crate::ui::tooltip(label))
            .focusable()
            .tab_index(0)
            .flex()
            .items_center()
            .justify_center()
            .w(px(29.))
            .h(px(QUICK_HEIGHT))
            .hover(move |style| style.bg(c.hover))
            .focus_visible(move |style| style.bg(c.selection))
            .on_click(move |event, _, cx| {
                let action = match &action {
                    QuickAction::More(_) => QuickAction::More(event.position()),
                    other => other.clone(),
                };
                let id = id.clone();
                emit(&owner, ChatEvent::Action { id, action }, cx);
            })
            .child(content)
    };
    let symbol_of = |code: &'static str, cx: &App| div().child(symbol(code, px(13.), cx));
    if quick.react {
        let shown = if parts.narrow { 1 } else { 3 };
        for emoji in ["💜", "🔥", "✅"].into_iter().take(shown) {
            let emoji: SharedString = emoji.into();
            let content = emoji_picture(&emoji, 16., parts, cx);
            bar = bar.child(button(
                format!("React with {emoji}").into(),
                content,
                QuickAction::React(emoji),
            ));
        }
    }
    if quick.reply {
        let content = symbol_of(glyph::REPLY, cx);
        bar = bar.child(button("Reply".into(), content, QuickAction::Reply));
    }
    if quick.edit && !parts.narrow {
        let content = symbol_of(glyph::EDIT, cx);
        bar = bar.child(button("Edit message".into(), content, QuickAction::Edit));
    }
    let content = symbol_of(glyph::MORE, cx);
    bar.child(button(
        "More actions".into(),
        content,
        QuickAction::More(Point::default()),
    ))
}

fn timestamp(row: &Row, parts: &RowParts) -> impl IntoElement + use<> {
    let c = parts.theme.colors;
    let full = row.message.full_time.clone();
    div()
        .id("time")
        .flex_none()
        .ml(px(8.))
        .text_size(px(11.))
        .line_height(px(15.))
        .text_color(c.faint)
        .when(!full.is_empty(), |this| {
            this.tooltip(crate::ui::tooltip(full))
        })
        .child(row.message.time.clone())
}

fn render_row(row: &Rc<Row>, parts: &RowParts, cx: &mut App) -> gpui::AnyElement {
    let theme = &parts.theme;
    let c = theme.colors;
    let m = theme.metrics;
    let message = &row.message;
    let size = m.chat_text;
    let small = size - px(1.);
    let tint = theme.name_color(message.color);
    let ink = if message.deleted { c.danger } else { c.ink };
    let name_ink = if message.deleted {
        c.danger
    } else if message.plain_name {
        c.ink
    } else {
        tint
    };

    let avatar = parts.style.avatar.map(|edge| {
        let holder = div().flex_none().w(edge).h(edge).mt(px(2.)).mr(px(8.));
        if let Some(system) = &message.system {
            let color = if message.deleted {
                c.danger
            } else if system.good {
                c.good
            } else {
                c.faint
            };
            return holder
                .flex()
                .items_center()
                .justify_center()
                .font_family(system.font.clone())
                .text_size((edge * 0.55).max(px(12.)))
                .text_color(color)
                .child(system.glyph.clone())
                .into_any_element();
        }
        let owner = parts.owner.clone();
        let id = message.id.clone();
        let radius = if m.round_avatars { edge / 2. } else { px(0.) };
        let found = message
            .avatar
            .clone()
            .or_else(|| crate::face::picture(message.face.as_ref(), edge.as_f32(), cx));
        let picture = match found {
            Some(image) => img(ImageSource::Render(image))
                .size(edge)
                .rounded(radius)
                .object_fit(gpui::ObjectFit::Cover)
                .into_any_element(),
            None if crate::face::loading(message.face.as_ref(), edge.as_f32(), cx) => div()
                .size(edge)
                .rounded(radius)
                .bg(c.hover)
                .into_any_element(),
            None => div()
                .size(edge)
                .flex()
                .items_center()
                .justify_center()
                .rounded(radius)
                .bg(tint)
                .text_color(c.base)
                .font_weight(FontWeight::SEMIBOLD)
                .child(SharedString::from(
                    message
                        .author
                        .chars()
                        .next()
                        .map(|letter| letter.to_uppercase().to_string())
                        .unwrap_or_default(),
                ))
                .into_any_element(),
        };
        holder
            .id("avatar")
            .cursor(CursorStyle::PointingHand)
            .on_click(move |_, _, cx| emit(&owner, ChatEvent::Profile { id: id.clone() }, cx))
            .child(picture)
            .into_any_element()
    });

    let quick = message.quick.filter(|_| parts.hovered);
    let timed = !message.time.is_empty();
    let mut column = div().flex_1().min_w_0().flex().flex_col();
    if let Some(reply) = &message.reply {
        let owner = parts.owner.clone();
        let target = reply.message_id.clone();
        column = column.child(
            div()
                .id("reply")
                .role(Role::Link)
                .aria_label(SharedString::from(format!(
                    "Jump to referenced message: {}",
                    reply.text
                )))
                .truncate()
                .text_size(small)
                .line_height(m.line_height(small))
                .text_color(c.faint)
                .when(!target.is_empty(), |this| {
                    this.cursor(CursorStyle::PointingHand)
                        .on_click(move |_, _, cx| {
                            let target = target.clone();
                            let _ = owner.update(cx, |this, cx| {
                                if !this.jump_to(&target, cx) {
                                    cx.emit(ChatEvent::Link(Link::Message(target)));
                                }
                            });
                        })
                })
                .child(SharedString::from(format!("↳   {}", reply.text))),
        );
    }
    if let Some(interaction) = &message.interaction {
        column = column.child(
            div()
                .truncate()
                .text_size(small)
                .line_height(m.line_height(small))
                .text_color(c.accent)
                .font_weight(FontWeight::SEMIBOLD)
                .child(interaction.clone()),
        );
    }

    let body = || {
        RichText::new(row.shown.clone(), parts.selection.clone(), row.key, 0)
            .theme(parts.theme.clone())
            .on_link(parts.on_link.clone())
    };
    if message.system.is_some() {
        // One line: the words, with the time at the right.
        column = column.child(
            div()
                .flex()
                .items_start()
                .child(div().flex_1().min_w_0().text_color(ink).child(body()))
                .when(timed, |this| this.child(timestamp(row, parts))),
        );
    } else {
        let handle = message.handle.clone();
        let header = div()
            .flex()
            .items_start()
            .h(m.line_height(size))
            .children(
                message
                    .presence
                    .map(|presence| presence_dot(presence, theme)),
            )
            .child(
                div()
                    .id("author")
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(name_ink)
                    .when(!handle.is_empty(), |this| {
                        this.tooltip(crate::ui::tooltip(handle))
                    })
                    .child(message.author.clone()),
            )
            .when(message.app, |this| {
                this.child(
                    div()
                        .flex_none()
                        .ml(px(5.))
                        .mt(px(2.))
                        .px(px(4.))
                        .rounded(px(3.))
                        .bg(c.selection)
                        .text_size(px(10.))
                        .line_height(px(13.))
                        .child("APP"),
                )
            })
            .child(div().flex_1())
            .when(message.pinned, |this| {
                this.child(
                    div()
                        .flex_none()
                        .text_size(px(11.))
                        .line_height(px(15.))
                        .text_color(c.accent)
                        .child("Pinned\u{2003}"),
                )
            })
            // The toolbar covers the time while the row is hovered.
            .when(timed && quick.is_none(), |this| {
                this.child(timestamp(row, parts))
            });
        column = column.child(header);
        if message.ephemeral {
            column = column.child(
                div()
                    .text_size(px(11.))
                    .line_height(px(15.))
                    .text_color(c.faint)
                    .child("Only you can see this"),
            );
        }
        if !row.shown.is_empty() {
            column = column.child(div().w_full().text_color(ink).child(body()));
        } else if message.deleted {
            column = column.child(div().text_color(c.danger).child("Message deleted"));
        }
    }

    if !message.deleted {
        if !message.parts.is_empty() {
            let opened = |key: &SharedString| parts.opened.contains(key);
            let mut painter = PartPainter {
                theme,
                owner: &parts.owner,
                selection: &parts.selection,
                on_link: &parts.on_link,
                message: &message.id,
                row: row.key,
                opened: &opened,
                block: 0,
                card_width: parts.style.image_width.as_f32().max(392.) + 28.,
                serial: 0,
                media: &parts.media,
                revealed: false,
            };
            column = column.children(painter.parts(&message.parts, cx));
        }
        if let Some(picture) = &message.picture {
            let owner = parts.owner.clone();
            let id = message.id.clone();
            let content = match &picture.image {
                Some(image) => img(ImageSource::Render(image.clone()))
                    .size_full()
                    .object_fit(gpui::ObjectFit::Contain)
                    .into_any_element(),
                None => div()
                    .size_full()
                    .flex()
                    .items_center()
                    .justify_center()
                    .bg(c.hover)
                    .text_color(c.faint)
                    .text_size(px(11.))
                    .child(picture.name.clone())
                    .into_any_element(),
            };
            column = column.child(
                div()
                    .id("picture")
                    .role(Role::Image)
                    .aria_label(picture.name.clone())
                    .focusable()
                    .tab_index(0)
                    .mt(px(5.))
                    .mb(px(1.))
                    .w(picture.width)
                    .max_w_full()
                    .h(picture.height)
                    .cursor(CursorStyle::PointingHand)
                    .focus_visible(move |style| style.border_1().border_color(c.accent))
                    .on_click(move |_, _, cx| {
                        emit(&owner, ChatEvent::OpenImage { id: id.clone() }, cx)
                    })
                    .child(content),
            );
        }
        if !message.reactions.is_empty() {
            let chips: Vec<_> = message
                .reactions
                .iter()
                .enumerate()
                .map(|(index, reaction)| chip(parts, row, index, reaction, cx))
                .collect();
            column = column.child(div().flex().flex_wrap().children(chips));
        }
    }

    let tools = quick.map(|quick| toolbar(row, quick, parts, cx));
    let opened = |key: &SharedString| parts.opened.contains(key);
    let owner = parts.owner.clone();
    let hover = parts.owner.clone();
    let id = message.id.clone();
    let (hover_id, hovered) = (message.id.clone(), parts.hovered);
    let selector = message.id.clone();
    let (placed, key) = (parts.placed.clone(), row.key);
    // The quick actions never reach past their row, so no neighbour can claim them.
    let height = message
        .quick
        .map(|_| quick_top(message) + QUICK_HEIGHT + 1.);
    div()
        .id(("message", row.key as u64))
        .debug_selector(move || format!("row-{selector}"))
        .role(Role::ListItem)
        .aria_label(SharedString::from(message.spoken(&opened)))
        .relative()
        .w_full()
        .flex()
        .items_start()
        .pl(px(8.))
        .pr(px(9.))
        .pt(parts.style.pad)
        .pb(parts.style.pad + px(1.))
        .border_b_1()
        .border_color(c.base)
        .when(parts.jumped, |this| this.bg(c.selection))
        .when(hovered, |this| this.bg(c.bar))
        .when_some(height, |this, height| this.min_h(px(height)))
        .font_family(theme.fonts.chat.clone())
        .text_size(size)
        .line_height(m.line_height(size))
        .text_color(c.ink)
        .on_mouse_down(MouseButton::Right, move |event: &MouseDownEvent, _, cx| {
            emit(
                &owner,
                ChatEvent::ContextMenu {
                    id: id.clone(),
                    position: event.position,
                },
                cx,
            )
        })
        .children(avatar)
        .child(column)
        .children(tools)
        .child(
            canvas(
                move |bounds, window, _| {
                    placed.borrow_mut().push((key, bounds));
                    // Inserted after the quick actions, so what they block stays part of
                    // their own row.
                    window.insert_hitbox(bounds, HitboxBehavior::Normal)
                },
                move |_, hitbox, window, cx| {
                    track_hover(hover, hover_id, hovered, hitbox, window, cx)
                },
            )
            .absolute()
            .top_0()
            .left_0()
            .right_0()
            // Takes in the line under the row: nothing lies between two rows.
            .bottom(px(-1.)),
        )
        .into_any_element()
}

/// Keeps [`ChatList::hovered`] on the row under the pointer.
fn track_hover(
    owner: WeakEntity<ChatList>,
    id: SharedString,
    shown: bool,
    hitbox: Hitbox,
    window: &mut Window,
    cx: &mut App,
) {
    // Rows also move under a resting pointer: a new message, a picture that has loaded.
    // A selection drag is left to the pointer moves below.
    let over = hitbox.is_hovered(window);
    if over != shown {
        let (owner, id) = (owner.clone(), id.clone());
        window.defer(cx, move |_, cx| {
            let _ = owner.update(cx, |list, cx| {
                if !list.selection.read(cx).is_dragging() {
                    list.point_at(&id, over, cx);
                }
            });
        });
    }
    let left = owner.clone();
    window.on_mouse_event(move |_: &MouseMoveEvent, phase, window, cx| {
        if phase != DispatchPhase::Capture {
            return;
        }
        let over = hitbox.is_hovered(window);
        let _ = owner.update(cx, |list, cx| {
            list.await_move = false;
            let over = over && !list.selection.read(cx).is_dragging();
            list.point_at(&id, over, cx);
        });
    });
    // The pointer can leave the window without a last move.
    window.on_mouse_event(move |_: &MouseExitEvent, phase, _, cx| {
        if phase == DispatchPhase::Capture {
            let _ = left.update(cx, |list, cx| list.drop_hover(cx));
        }
    });
}

impl Render for ChatList {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        // Dropped by the window when a frame goes by without this list: a hidden tab.
        let self_weak = cx.weak_entity();
        window.use_keyed_state(("chat-media", cx.entity_id()), cx, |_, cx| {
            cx.on_release(move |_, cx| {
                let _ = self_weak.update(cx, |list, _| list.inline.release());
            })
            .detach();
        });
        // Filled again by the boxes that are painted.
        self.inline.seen.borrow_mut().clear();
        let mut theme = theme(cx).clone();
        let style = self.style.clone().unwrap_or_else(|| {
            let m = theme.metrics;
            ChatStyle {
                text: m.chat_text,
                avatar: Some(m.avatar),
                round_avatars: m.round_avatars,
                pad: m.message_pad,
                image_width: m.image_width,
                chat_font: theme.fonts.chat.clone(),
                code_font: theme.fonts.code.clone(),
            }
        });
        theme.metrics.chat_text = style.text;
        theme.metrics.round_avatars = style.round_avatars;
        theme.fonts.chat = style.chat_font.clone();
        theme.fonts.code = style.code_font.clone();
        let theme = Rc::new(theme);
        let c = theme.colors;
        let surface = theme.surface(c.panel);
        let owner = cx.entity().downgrade();
        let link_owner = owner.clone();
        let on_link: OnLink = Rc::new(move |link: &Link, _: &mut Window, cx: &mut App| {
            emit(&link_owner, ChatEvent::Link(link.clone()), cx)
        });
        let entity = cx.entity();
        let selection = self.selection.clone();
        let focus = self.selection.read(cx).focus_handle().clone();
        // Asked here: the list state is borrowed while it lays out its rows.
        let width = self.state.viewport_bounds().size.width;
        // Check before clearing `placed` so `at_end()` can inspect the last drawn rows when
        // off-screen or newly added rows are still unmeasured.
        let below = self.detached || !self.at_end();
        if std::mem::replace(&mut self.below, below) && !below {
            cx.emit(ChatEvent::ReachedEnd);
        }
        if !below {
            self.unread = 0;
        }
        let jump: SharedString = if self.unread > 0 {
            format!("{} new   ·   Jump to latest ↓", self.unread).into()
        } else {
            "Jump to latest ↓".into()
        };
        // Filled again as the rows are laid out.
        self.placed.borrow_mut().clear();
        let placed = self.placed.clone();
        let items = list(self.state.clone(), move |index, _, cx| {
            let this = entity.read(cx);
            let Some(row) = this.rows.get(index).cloned() else {
                return div().into_any_element();
            };
            let id = &row.message.id;
            let parts = RowParts {
                selection: selection.clone(),
                owner: owner.clone(),
                theme: theme.clone(),
                style: style.clone(),
                on_link: on_link.clone(),
                jumped: this.jumped.as_ref() == Some(id),
                hovered: this.hovered.as_ref() == Some(id),
                opened: this
                    .opened
                    .iter()
                    .filter(|(message, _)| message == id)
                    .map(|(_, key)| key.clone())
                    .collect(),
                narrow: width > px(0.) && width < px(385.),
                placed: placed.clone(),
                media: this.inline.row(id),
            };
            render_row(&row, &parts, cx)
        })
        .size_full();

        div()
            .id("chat")
            .role(Role::List)
            .aria_label("Messages")
            .key_context(CONTEXT)
            .track_focus(&focus)
            .on_action(cx.listener(Self::copy))
            .on_action(cx.listener(Self::select_all))
            .on_action(cx.listener(Self::clear_selection))
            // A press that no text block or control claimed drops the selection.
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    if !window.default_prevented() {
                        this.selection.update(cx, |selection, cx| {
                            selection.clear();
                            cx.notify();
                        });
                    }
                }),
            )
            .size_full()
            .relative()
            .bg(surface)
            .child(items)
            // After the rows have painted: what they did not draw is dropped.
            .child({
                let list = cx.weak_entity();
                canvas(
                    |_, _, _| {},
                    move |_, (), window, cx| {
                        let idle = list.read_with(cx, |list, _| list.inline.is_idle());
                        if !idle.unwrap_or(true) {
                            let list = list.clone();
                            window.defer(cx, move |_, cx| {
                                let _ = list.update(cx, |list, _| list.inline.sweep());
                            });
                        }
                    },
                )
                .absolute()
                .top_0()
                .left_0()
            })
            .child(self.gestures(cx))
            .child(Scrollbar::new(
                "chat-scroll",
                ScrollSource::List(self.state.clone()),
            ))
            .when(below, |this| {
                this.child(
                    div()
                        .absolute()
                        .right(px(9.))
                        .bottom(px(9.))
                        .child(
                            crate::ui::Button::new("jump-latest", jump)
                                .flat()
                                .height(px(26.))
                                .padding_x(px(12.))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    if this.detached {
                                        cx.emit(ChatEvent::LoadLatest);
                                    } else {
                                        this.scroll_to_latest(cx);
                                    }
                                })),
                        )
                        .bg(c.selection)
                        .rounded(px(2.)),
                )
            })
    }
}

/// Creates an empty list entity.
pub fn chat_list(cx: &mut App) -> Entity<ChatList> {
    cx.new(ChatList::new)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{TestAppContext, VisualTestContext};

    fn message(n: usize) -> ChatMessage {
        ChatMessage::new(
            format!("m{n}"),
            "nico",
            "9:00 PM",
            RichContent::plain(&format!("message {n}")),
        )
    }

    struct Host {
        chat: Entity<ChatList>,
    }

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            div().w(px(500.)).h(px(300.)).child(self.chat.clone())
        }
    }

    fn open(count: usize, cx: &mut TestAppContext) -> (Entity<ChatList>, &mut VisualTestContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::install(cx, Default::default(), false);
            init(cx);
        });
        let (host, cx) = cx.add_window_view(|_, cx| {
            let chat = cx.new(ChatList::new);
            chat.update(cx, |chat, cx| {
                chat.set_messages((0..count).map(message).collect(), cx)
            });
            Host { chat }
        });
        let chat = cx.read(|cx| host.read(cx).chat.clone());
        cx.run_until_parked();
        (chat, cx)
    }

    fn draw(cx: &mut VisualTestContext) {
        cx.run_until_parked();
        cx.update(|window, cx| window.draw(cx).clear(cx));
        cx.run_until_parked();
    }

    fn top(chat: &Entity<ChatList>, cx: &mut VisualTestContext) -> (String, Pixels) {
        cx.read(|cx| {
            let chat = chat.read(cx);
            let offset = chat.state.logical_scroll_top();
            let id = chat.message(offset.item_ix).map(|m| m.id.to_string());
            (id.unwrap_or_default(), offset.offset_in_item)
        })
    }

    #[gpui::test]
    fn opens_at_the_bottom_and_follows_new_messages(cx: &mut TestAppContext) {
        let (chat, cx) = open(100, cx);
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_following()));
        chat.update(cx, |chat, cx| chat.append(vec![message(100)], cx));
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_following()));
        let newest = cx
            .debug_bounds("row-m100")
            .expect("the newest row is drawn");
        assert_eq!(newest.bottom(), px(300.));
    }

    #[gpui::test]
    fn prepending_history_keeps_the_reading_position(cx: &mut TestAppContext) {
        let (chat, cx) = open(100, cx);
        draw(cx);
        chat.update(cx, |chat, cx| {
            chat.jump_to("m40", cx);
        });
        draw(cx);
        let before = top(&chat, cx);
        chat.update(cx, |chat, cx| {
            chat.prepend((1000..1050).map(message).collect(), cx)
        });
        draw(cx);
        assert_eq!(top(&chat, cx), before);
        assert_eq!(cx.read(|cx| chat.read(cx).len()), 150);
    }

    #[gpui::test]
    fn new_messages_do_not_move_a_reader_who_scrolled_up(cx: &mut TestAppContext) {
        let (chat, cx) = open(100, cx);
        draw(cx);
        chat.update(cx, |chat, cx| {
            chat.jump_to("m10", cx);
        });
        draw(cx);
        let before = top(&chat, cx);
        chat.update(cx, |chat, cx| {
            chat.append(vec![message(100), message(101)], cx)
        });
        draw(cx);
        assert_eq!(top(&chat, cx), before);
        assert!(!cx.read(|cx| chat.read(cx).is_following()));
        chat.update(cx, |chat, cx| chat.scroll_to_latest(cx));
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_following()));
    }

    #[gpui::test]
    fn coming_back_to_the_newest_message_is_told_once(cx: &mut TestAppContext) {
        let (chat, cx) = open(100, cx);
        let told = Rc::new(std::cell::Cell::new(0));
        let count = told.clone();
        let _watch = cx.update(|_, cx| {
            cx.subscribe(&chat, move |_, event: &ChatEvent, _| {
                if matches!(event, ChatEvent::ReachedEnd) {
                    count.set(count.get() + 1);
                }
            })
        });
        draw(cx);
        assert_eq!(told.get(), 0, "it never left");
        chat.update(cx, |chat, cx| {
            chat.jump_to("m10", cx);
        });
        draw(cx);
        chat.update(cx, |chat, cx| chat.append(vec![message(100)], cx));
        draw(cx);
        assert_eq!(told.get(), 0, "the reader is further up");
        chat.update(cx, |chat, cx| chat.scroll_to_latest(cx));
        draw(cx);
        draw(cx);
        assert_eq!(told.get(), 1);
    }

    #[gpui::test]
    fn select_all_and_copy_reach_the_clipboard(cx: &mut TestAppContext) {
        let (chat, cx) = open(3, cx);
        draw(cx);
        cx.update(|window, cx| chat.focus_handle(cx).focus(window, cx));
        draw(cx);
        cx.simulate_keystrokes("ctrl-a ctrl-c");
        assert_eq!(
            cx.read_from_clipboard().and_then(|item| item.text()),
            Some("message 0\nmessage 1\nmessage 2".into())
        );
    }

    #[gpui::test]
    fn dragging_across_two_messages_selects_both(cx: &mut TestAppContext) {
        let (chat, cx) = open(2, cx);
        draw(cx);
        let first = cx.debug_bounds("row-m0").expect("first row");
        let second = cx.debug_bounds("row-m1").expect("second row");
        // The body is the second line of the row, right of the avatar.
        let body = |row: gpui::Bounds<Pixels>, x: f32| gpui::point(px(x), row.top() + px(28.));
        let start = body(first, 46.);
        let end = body(second, 480.);
        cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::default());
        cx.simulate_mouse_move(end, Some(MouseButton::Left), gpui::Modifiers::default());
        cx.simulate_mouse_up(end, MouseButton::Left, gpui::Modifiers::default());
        draw(cx);
        assert_eq!(
            cx.read(|cx| chat.read(cx).selected_text(cx)),
            Some("message 0\nmessage 1".into())
        );
        // Pressing beside the text, on the avatar column, drops it.
        cx.simulate_click(body(first, 4.), gpui::Modifiers::default());
        draw(cx);
        assert_eq!(cx.read(|cx| chat.read(cx).selected_text(cx)), None);
    }

    #[gpui::test]
    fn selecting_part_of_message_does_not_scroll_up(cx: &mut TestAppContext) {
        let (chat, cx) = open(60, cx);
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_following()));
        let before = top(&chat, cx);
        let bodies = message_bodies(60, cx);
        assert!(bodies.len() >= 2, "more than one message body is visible");
        let near_top = bodies[0];
        let middle = bodies[bodies.len() / 2];
        for (label, y) in [("near the top", near_top), ("in the middle", middle)] {
            let start = point(px(60.), y);
            let end = point(px(300.), y);
            cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::default());
            draw(cx);
            cx.simulate_mouse_move(end, Some(MouseButton::Left), gpui::Modifiers::default());
            cx.executor().advance_clock(SCROLL_TICK * 5);
            draw(cx);
            assert_eq!(top(&chat, cx), before, "{label}");
            let (speed, task) = cx.read(|cx| {
                let chat = chat.read(cx);
                (chat.drag.speed, chat.drag.task.is_some())
            });
            assert_eq!(speed, 0., "{label}");
            assert!(!task, "{label}: no scroll task starts inside the list");
            cx.simulate_mouse_up(end, MouseButton::Left, gpui::Modifiers::default());
            draw(cx);
        }
    }

    #[gpui::test]
    fn dragging_past_viewport_edges_scrolls_up_and_down(cx: &mut TestAppContext) {
        let (chat, cx) = open(60, cx);
        draw(cx);
        let bodies = message_bodies(60, cx);
        let y = bodies[bodies.len() / 2];
        let start = point(px(60.), y);
        cx.simulate_mouse_down(start, MouseButton::Left, gpui::Modifiers::default());
        draw(cx);

        let before = scroll_top(&chat, cx);
        cx.simulate_mouse_move(
            point(px(300.), px(-20.)),
            Some(MouseButton::Left),
            gpui::Modifiers::default(),
        );
        assert!(cx.read(|cx| chat.read(cx).drag.speed < 0.));
        cx.executor().advance_clock(SCROLL_TICK * 5);
        draw(cx);
        let after_up = scroll_top(&chat, cx);
        assert!(
            higher(after_up, before),
            "dragging above the list scrolls up: {before:?} -> {after_up:?}"
        );

        cx.simulate_mouse_move(
            point(px(300.), px(320.)),
            Some(MouseButton::Left),
            gpui::Modifiers::default(),
        );
        assert!(cx.read(|cx| chat.read(cx).drag.speed > 0.));
        cx.executor().advance_clock(SCROLL_TICK * 5);
        draw(cx);
        let after_down = scroll_top(&chat, cx);
        assert!(
            higher(after_up, after_down),
            "dragging below the list scrolls down: {after_up:?} -> {after_down:?}"
        );

        cx.simulate_mouse_up(
            point(px(250.), y),
            MouseButton::Left,
            gpui::Modifiers::default(),
        );
        draw(cx);
        assert!(!cx.read(|cx| chat.read(cx).selection.read(cx).is_dragging()));
        cx.executor().advance_clock(SCROLL_TICK);
        draw(cx);
        let (speed, task) = cx.read(|cx| {
            let chat = chat.read(cx);
            (chat.drag.speed, chat.drag.task.is_some())
        });
        assert_eq!(speed, 0.);
        assert!(!task, "releasing the pointer stops the scroll task");
    }

    #[gpui::test]
    fn a_click_opens_a_link_or_reveals_a_spoiler(cx: &mut TestAppContext) {
        let (chat, cx) = open(0, cx);
        let body = RichContent::builder()
            .url("wwwwwwwwww", "https://example.invalid/notes")
            .text(" ")
            .spoiler(1, |b| b.text("wwwwwwwwwwwwwwwwwwww"))
            .build();
        chat.update(cx, |chat, cx| {
            chat.set_messages(vec![ChatMessage::new("m0", "nico", "9:00 PM", body)], cx)
        });
        let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = seen.clone();
        cx.update(|_, cx| {
            cx.subscribe(&chat, move |_, event: &ChatEvent, _| {
                if let ChatEvent::Link(link) = event {
                    log.borrow_mut().push(link.clone());
                }
            })
            .detach();
        });
        draw(cx);
        let row = cx.debug_bounds("row-m0").expect("the row");
        let at = |x: f32| gpui::point(px(x), row.top() + px(28.));
        cx.simulate_click(at(60.), gpui::Modifiers::default());
        draw(cx);
        assert_eq!(
            *seen.borrow(),
            [Link::Url("https://example.invalid/notes".into())]
        );
        // Past the ten wide letters of the link sits the hidden spoiler.
        let revealed = |cx: &mut VisualTestContext| {
            cx.read(|cx| {
                let chat = chat.read(cx);
                chat.selection.read(cx).revealed_in(0, 0).contains(&1)
            })
        };
        assert!(!revealed(cx));
        cx.simulate_click(at(160.), gpui::Modifiers::default());
        draw(cx);
        assert!(revealed(cx));
        assert_eq!(seen.borrow().len(), 1);
    }

    #[gpui::test]
    fn reveal_visible_opens_spoilers_at_the_bottom_and_when_short(cx: &mut TestAppContext) {
        // Fewer messages than the viewport height.
        let (chat, cx) = open(0, cx);
        let body = RichContent::builder()
            .text("before ")
            .spoiler(1, |b| b.url("secret", "https://example.invalid/s"))
            .build();
        chat.update(cx, |chat, cx| {
            chat.set_messages(vec![ChatMessage::new("m0", "nico", "9:00 PM", body)], cx)
        });
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_covered("m0", cx)));
        chat.update(cx, |chat, cx| chat.reveal_visible(cx));
        draw(cx);
        assert!(!cx.read(|cx| chat.read(cx).is_covered("m0", cx)));

        // Many messages, sitting at the tail.
        let mut messages: Vec<ChatMessage> = (0..60).map(message).collect();
        let last_body = RichContent::builder()
            .spoiler(2, |b| b.text("hidden at bottom"))
            .build();
        messages.push(ChatMessage::new("m60", "nico", "9:00 PM", last_body));
        chat.update(cx, |chat, cx| chat.set_messages(messages, cx));
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_following()));
        assert!(cx.read(|cx| chat.read(cx).is_covered("m60", cx)));
        chat.update(cx, |chat, cx| chat.reveal_visible(cx));
        draw(cx);
        assert!(!cx.read(|cx| chat.read(cx).is_covered("m60", cx)));
    }

    #[gpui::test]
    fn scrolling_up_from_tail_moves_and_counts_unreads_with_unmeasured_rows(
        cx: &mut TestAppContext,
    ) {
        let (chat, cx) = open(80, cx);
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_following()));
        let before = top(&chat, cx);
        chat.update(cx, |chat, cx| chat.scroll_by(px(-80.), cx));
        draw(cx);
        assert!(!cx.read(|cx| chat.read(cx).is_following()));
        assert_ne!(top(&chat, cx), before);
        chat.update(cx, |chat, cx| {
            chat.append(vec![message(80), message(81)], cx)
        });
        draw(cx);
        assert_eq!(cx.read(|cx| chat.read(cx).unread), 2);
        chat.update(cx, |chat, cx| chat.scroll_to_latest(cx));
        draw(cx);
        assert!(cx.read(|cx| chat.read(cx).is_following()));
        assert_eq!(cx.read(|cx| chat.read(cx).unread), 0);
    }

    fn quick_message(n: usize) -> ChatMessage {
        ChatMessage {
            quick: Some(Quick {
                react: true,
                reply: true,
                edit: true,
            }),
            ..message(n)
        }
    }

    fn hovered(chat: &Entity<ChatList>, cx: &mut VisualTestContext) -> Option<String> {
        cx.read(|cx| chat.read(cx).hovered.as_ref().map(ToString::to_string))
    }

    fn move_to(at: Point<Pixels>, button: Option<MouseButton>, cx: &mut VisualTestContext) {
        cx.simulate_mouse_move(at, button, gpui::Modifiers::default());
        draw(cx);
        draw(cx);
    }

    fn bounds_of(name: String, cx: &mut VisualTestContext) -> Bounds<Pixels> {
        cx.debug_bounds(Box::leak(name.into_boxed_str()))
            .unwrap_or_else(|| panic!("not drawn"))
    }

    fn visible_rows(count: usize, cx: &mut VisualTestContext) -> Vec<Bounds<Pixels>> {
        (0..count)
            .filter_map(|n| cx.debug_bounds(Box::leak(format!("row-m{n}").into_boxed_str())))
            .collect()
    }

    fn message_bodies(count: usize, cx: &mut VisualTestContext) -> Vec<Pixels> {
        visible_rows(count, cx)
            .into_iter()
            .map(|row| row.top() + px(28.))
            .filter(|y| *y >= px(8.) && *y <= px(292.))
            .collect()
    }

    fn scroll_top(chat: &Entity<ChatList>, cx: &mut VisualTestContext) -> (usize, Pixels) {
        cx.read(|cx| {
            let top = chat.read(cx).state.logical_scroll_top();
            (top.item_ix, top.offset_in_item)
        })
    }

    fn higher(above: (usize, Pixels), below: (usize, Pixels)) -> bool {
        above.0 < below.0 || (above.0 == below.0 && above.1 < below.1)
    }

    /// Counts redraws asked for, and stops a hover that feeds itself instead of hanging.
    fn count_changes(
        chat: &Entity<ChatList>,
        cx: &mut VisualTestContext,
    ) -> Rc<std::cell::Cell<usize>> {
        let changes = Rc::new(std::cell::Cell::new(0));
        let counted = changes.clone();
        cx.update(|_, cx| {
            cx.observe(chat, move |_, _| {
                counted.set(counted.get() + 1);
                assert!(counted.get() < 2000, "the hover never settles");
            })
            .detach()
        });
        changes
    }

    #[gpui::test]
    fn the_hovered_row_is_steady_across_every_edge_of_its_quick_actions(cx: &mut TestAppContext) {
        let (chat, cx) = open(0, cx);
        chat.update(cx, |chat, cx| {
            chat.set_messages((0..5).map(quick_message).collect(), cx)
        });
        draw(cx);
        let rows: Vec<_> = (0..5).map(|n| bounds_of(format!("row-m{n}"), cx)).collect();
        let changes = count_changes(&chat, cx);
        move_to(rows[2].center(), None, cx);
        assert_eq!(hovered(&chat, cx).as_deref(), Some("m2"));
        let bar = bounds_of("bar-m2".into(), cx);
        assert!(bar.top() >= rows[2].top() && bar.bottom() <= rows[2].bottom());

        let row_at = |at: Point<Pixels>| {
            rows.iter()
                .position(|row| row.contains(&at))
                .map(|n| format!("m{n}"))
        };
        let x = bar.center().x;
        let y = bar.center().y;
        let above = point(x, rows[1].top() + px(0.5));
        let below = point(x, rows[3].bottom() - px(0.5));
        let left = point(bar.left() - px(20.5), y);
        let right = point(px(499.5), y);
        for (from, to) in [
            (above, below),
            (below, above),
            (left, right),
            (right, left),
            // Along the bar's own top and bottom edges.
            (point(left.x, bar.top()), point(right.x, bar.top())),
            (point(left.x, bar.bottom()), point(right.x, bar.bottom())),
        ] {
            move_to(from, None, cx);
            let mut seen = vec![hovered(&chat, cx)];
            let steps = (to.x - from.x)
                .as_f32()
                .abs()
                .max((to.y - from.y).as_f32().abs())
                .ceil() as usize;
            for step in 1..=steps {
                let part = step as f32 / steps as f32;
                let at = point(
                    from.x + (to.x - from.x) * part,
                    from.y + (to.y - from.y) * part,
                );
                move_to(at, None, cx);
                let now = hovered(&chat, cx);
                assert_eq!(now, row_at(at), "at {at:?}");
                if seen.last() != Some(&now) {
                    assert!(!seen.contains(&now), "back to {now:?} at {at:?}");
                    seen.push(now);
                }
                // Resting there changes nothing.
                let before = changes.get();
                move_to(at, None, cx);
                draw(cx);
                assert_eq!(changes.get(), before, "redrawn at rest at {at:?}");
                assert_eq!(hovered(&chat, cx), row_at(at), "at rest at {at:?}");
            }
        }
    }

    #[gpui::test]
    fn hover_clears_outside_the_list_on_the_wheel_and_in_a_selection_drag(cx: &mut TestAppContext) {
        let (chat, cx) = open(0, cx);
        chat.update(cx, |chat, cx| {
            chat.set_messages((0..40).map(quick_message).collect(), cx)
        });
        draw(cx);
        count_changes(&chat, cx);
        let last = bounds_of("row-m39".into(), cx);
        move_to(last.center(), None, cx);
        let bar = bounds_of("bar-m39".into(), cx);

        move_to(point(px(600.), last.center().y), None, cx);
        assert_eq!(hovered(&chat, cx), None);
        move_to(bar.center(), None, cx);
        assert_eq!(hovered(&chat, cx).as_deref(), Some("m39"));
        cx.simulate_event(gpui::MouseExitEvent {
            position: point(px(-1.), px(-1.)),
            pressed_button: None,
            modifiers: gpui::Modifiers::default(),
        });
        draw(cx);
        assert_eq!(hovered(&chat, cx), None);

        // The wheel works over the bar too, and no row is hovered until the pointer moves.
        move_to(bar.center(), None, cx);
        let before = top(&chat, cx);
        cx.simulate_event(ScrollEvent {
            position: bar.center(),
            delta: gpui::ScrollDelta::Pixels(point(px(0.), px(100.))),
            ..Default::default()
        });
        draw(cx);
        draw(cx);
        assert_ne!(top(&chat, cx), before);
        assert_eq!(hovered(&chat, cx), None);
        move_to(bar.center() + point(px(1.), px(0.)), None, cx);
        assert!(hovered(&chat, cx).is_some());

        // A press on the text that does not move keeps the row, a drag drops it.
        move_to(point(px(60.), px(150.)), None, cx);
        let row = bounds_of(format!("row-{}", hovered(&chat, cx).unwrap()), cx);
        let text = point(px(60.), row.top() + px(28.));
        move_to(text, None, cx);
        let held = hovered(&chat, cx);
        assert!(held.is_some());
        cx.simulate_mouse_down(text, MouseButton::Left, gpui::Modifiers::default());
        draw(cx);
        assert_eq!(hovered(&chat, cx), held);
        move_to(text + point(px(30.), px(0.)), Some(MouseButton::Left), cx);
        assert_eq!(hovered(&chat, cx), None);
        cx.simulate_mouse_up(text, MouseButton::Left, gpui::Modifiers::default());
        draw(cx);
        move_to(text, None, cx);
        assert_eq!(hovered(&chat, cx), held);
    }

    #[gpui::test]
    fn the_quick_actions_never_reach_past_their_row(cx: &mut TestAppContext) {
        let (chat, cx) = open(0, cx);
        let short = ChatMessage {
            system: Some(System {
                glyph: "+".into(),
                font: "Segoe UI".into(),
                good: true,
            }),
            ..quick_message(0)
        };
        chat.update(cx, |chat, cx| {
            chat.set_messages(vec![short, quick_message(1)], cx);
            let m = theme(cx).metrics;
            let style = ChatStyle {
                text: m.chat_text,
                avatar: None,
                round_avatars: false,
                pad: px(0.),
                image_width: m.image_width,
                chat_font: theme(cx).fonts.chat.clone(),
                code_font: theme(cx).fonts.code.clone(),
            };
            chat.set_style(Some(style), cx);
        });
        draw(cx);
        for n in 0..2 {
            let row = bounds_of(format!("row-m{n}"), cx);
            move_to(point(px(100.), row.center().y), None, cx);
            let bar = bounds_of(format!("bar-m{n}"), cx);
            assert!(
                bar.top() >= row.top() && bar.bottom() <= row.bottom(),
                "{bar:?} leaves {row:?}"
            );
        }
    }
}
