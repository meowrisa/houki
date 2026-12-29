//! One mouse selection shared by every text block of a list. Positions order by message,
//! then block within the message, then byte offset, so a drag can cross messages.

use gpui::{Context, FocusHandle, Pixels, Point};
use std::{collections::HashSet, ops::Range};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct TextPos {
    /// Order of the message in its list; stable when older messages are prepended.
    pub message: i64,
    /// Which text block of the message, top to bottom.
    pub block: u32,
    pub offset: usize,
}

pub struct Selection {
    anchor: Option<TextPos>,
    head: TextPos,
    dragging: bool,
    /// The last drag event, and how far the best block so far was from it.
    drag_event: Option<Point<Pixels>>,
    drag_distance: f32,
    /// The block and run pressed, so release on the same link counts as a click.
    pub(crate) pressed: Option<(i64, u32, usize)>,
    /// Revealed spoilers, keyed by message and block.
    revealed: HashSet<(i64, u32, u32)>,
    pub(crate) focus: FocusHandle,
}

impl Selection {
    pub fn new(cx: &mut Context<Self>) -> Self {
        Self::with_focus(cx.focus_handle().tab_index(0).tab_stop(true))
    }

    pub fn with_focus(focus: FocusHandle) -> Self {
        Self {
            anchor: None,
            head: TextPos::default(),
            dragging: false,
            drag_event: None,
            drag_distance: 0.,
            pressed: None,
            revealed: HashSet::new(),
            focus,
        }
    }

    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus
    }

    pub fn is_dragging(&self) -> bool {
        self.dragging
    }

    /// Start and end of a non-empty selection.
    pub fn range(&self) -> Option<(TextPos, TextPos)> {
        let anchor = self.anchor?;
        if anchor == self.head {
            return None;
        }
        Some((anchor.min(self.head), anchor.max(self.head)))
    }

    /// The selected bytes of one block of length `len`.
    pub fn range_in(&self, message: i64, block: u32, len: usize) -> Option<Range<usize>> {
        let (start, end) = self.range()?;
        let at = (message, block);
        let (first, last) = ((start.message, start.block), (end.message, end.block));
        if at < first || at > last {
            return None;
        }
        let from = if at == first {
            start.offset.min(len)
        } else {
            0
        };
        let to = if at == last { end.offset.min(len) } else { len };
        (from < to).then_some(from..to)
    }

    /// Mouse down: a caret, or a word or block on a repeated click.
    pub fn begin(&mut self, start: TextPos, end: TextPos) {
        self.anchor = Some(start);
        self.head = end;
        self.dragging = true;
        self.drag_event = None;
    }

    /// Shift-click keeps the anchor.
    pub fn extend(&mut self, head: TextPos) {
        if self.anchor.is_none() {
            self.anchor = Some(head);
        }
        self.head = head;
        self.dragging = true;
        self.drag_event = None;
    }

    /// A drag candidate from one block. Blocks all see the same event; the nearest wins.
    /// Returns whether the selection changed.
    pub fn drag_to(&mut self, event: Point<Pixels>, distance: f32, head: TextPos) -> bool {
        if !self.dragging {
            return false;
        }
        if self.drag_event != Some(event) {
            self.drag_event = Some(event);
            self.drag_distance = f32::INFINITY;
        }
        if distance > self.drag_distance {
            return false;
        }
        self.drag_distance = distance;
        let changed = self.head != head;
        self.head = head;
        changed
    }

    pub fn end_drag(&mut self) -> bool {
        std::mem::take(&mut self.dragging)
    }

    pub fn clear(&mut self) {
        self.anchor = None;
        self.dragging = false;
        self.pressed = None;
    }

    pub fn toggle_spoiler(&mut self, message: i64, block: u32, id: u32) {
        let key = (message, block, id);
        if !self.revealed.remove(&key) {
            self.revealed.insert(key);
        }
    }

    pub fn reveal(&mut self, message: i64, block: u32, id: u32) {
        self.revealed.insert((message, block, id));
    }

    /// Hides the spoilers of one message again, after its text changed.
    pub fn forget(&mut self, message: i64) {
        self.revealed.retain(|(m, _, _)| *m != message);
    }

    /// Drops the selection and every revealed spoiler, for a different list of messages.
    pub fn reset(&mut self) {
        self.clear();
        self.revealed.clear();
    }

    /// Lets the next drag event pick a new block after the list moved under a still pointer.
    pub fn redrag(&mut self) {
        self.drag_event = None;
    }

    pub fn revealed_in(&self, message: i64, block: u32) -> HashSet<u32> {
        self.revealed
            .iter()
            .filter(|(m, b, _)| *m == message && *b == block)
            .map(|(_, _, id)| *id)
            .collect()
    }
}
