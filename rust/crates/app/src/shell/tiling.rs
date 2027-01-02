//! Workspace tiling and split panes: pure slot state machine,
//! GPUI frame and multi-pane layout helpers, and the dockable `ToolsDock` panel.

use super::commands::{Cmd, VoiceMenu};
use crate::{
    icons::glyph,
    theme::theme,
    ui::{Activate, Button, Splitter, tooltip},
};
use aaacord_state::{Layout, shortcuts::Action};
use aaacord_types::Id;
use gpui::{
    AnyElement, App, Axis, Context, CursorStyle, ElementId, EventEmitter, InteractiveElement as _,
    IntoElement, ParentElement as _, Pixels, Render, Role, ScrollHandle, SharedString,
    StatefulInteractiveElement as _, Styled as _, Window, div, prelude::FluentBuilder as _, px,
    relative,
};
use std::rc::Rc;

/// Stored in `Layout::split_room_id` / `split_room_id2` when the tools dock occupies a slot.
pub const TOOLS_ID: &str = "@tools";
/// Minimum width of any tiled pane in logical pixels.
pub const MIN_PANE_WIDTH: f32 = 140.;
/// Minimum height of any tiled pane in logical pixels.
pub const MIN_PANE_HEIGHT: f32 = 100.;
/// Thickness of the resize splitter between tiled panes in logical pixels.
pub const SPLITTER_SIZE: f32 = 5.;

const DEFAULT_FRACTION_1: f64 = 0.4;
const DEFAULT_FRACTION_2: f64 = 0.3;
const TWO_PANE_MIN: f64 = 0.2;
const TWO_PANE_MAX: f64 = 0.75;
const THREE_PANE_MIN: f64 = 0.15;
const THREE_PANE_MAX: f64 = 0.6;
const THREE_PANE_SUM_MAX: f64 = 0.85;
const THREE_PANE_NORMALIZE_CAP: f64 = 0.55;

/// Drop zone inferred from pointer coordinates over the workspace.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TileZone {
    Main,
    Right,
    Below,
}

/// Computes the drop zone from pointer coordinates over the workspace.
///
/// Returns `None` when the workspace has non-positive or non-finite dimensions, or when
/// `(x, y)` lies outside `[0, width] × [0, height]`.
pub fn tile_zone(x: f32, y: f32, width: f32, height: f32, is_tools: bool) -> Option<TileZone> {
    if !width.is_finite()
        || !height.is_finite()
        || !x.is_finite()
        || !y.is_finite()
        || width <= 0.
        || height <= 0.
        || !(0.0..=width).contains(&x)
        || !(0.0..=height).contains(&y)
    {
        return None;
    }
    if y > height * 0.72 {
        Some(TileZone::Below)
    } else if x > width * 0.6 || is_tools {
        Some(TileZone::Right)
    } else {
        Some(TileZone::Main)
    }
}

/// What can occupy a secondary or tertiary workspace slot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TileContent {
    Room(Id),
    Tools,
    Mixer,
    Viewer,
}

/// One docked split slot and whether it splits below (`true`) or to the right (`false`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TileSlot {
    pub content: TileContent,
    pub below: bool,
}

/// All 7 supported workspace pane arrangements.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Arrangement {
    Single,
    SplitRight,
    SplitBelow,
    ThreeColumns,
    ThreeRows,
    RightThenBelow,
    BelowThenRight,
}

/// Result of attempting to split a room into the workspace.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SplitOutcome {
    pub changed: bool,
    /// Displaced occupant (if the workspace was full or a docked tool gave way),
    /// for the caller to reopen as a tab.
    pub replaced: Option<TileContent>,
}

/// Active tiling state synchronized with [`Layout`].
#[derive(Clone, Debug, PartialEq)]
pub struct TilingState {
    pub secondary: Option<TileSlot>,
    pub tertiary: Option<TileSlot>,
    pub fraction1: f64,
    pub fraction2: f64,
    pub drag_zone: Option<TileZone>,
}

impl Default for TilingState {
    fn default() -> Self {
        Self::new()
    }
}

fn sanitize_fraction(raw: f64, fallback: f64, min: f64, max: f64) -> f64 {
    if raw.is_finite() {
        raw.clamp(min, max)
    } else {
        fallback.clamp(min, max)
    }
}

fn placement_name(tertiary: bool, below: bool) -> &'static str {
    match (tertiary, below) {
        (false, false) => "Right",
        (false, true) => "Below",
        (true, false) => "Right2",
        (true, true) => "Below2",
    }
}

fn set_occupant_layout(content: &TileContent, tertiary: bool, below: bool, layout: &mut Layout) {
    match content {
        TileContent::Room(id) => {
            if tertiary {
                layout.split_room_id2 = Some(id.clone());
                layout.split_below2 = below;
            } else {
                layout.split_room_id = Some(id.clone());
                layout.split_below = below;
            }
        }
        TileContent::Tools => {
            if tertiary {
                layout.split_room_id2 = Some(TOOLS_ID.into());
                layout.split_below2 = below;
            } else {
                layout.split_room_id = Some(TOOLS_ID.into());
                layout.split_below = below;
            }
        }
        TileContent::Mixer => {
            layout.mixer_placement = placement_name(tertiary, below).into();
            if tertiary {
                layout.split_room_id2 = None;
                layout.split_below2 = below;
            } else {
                layout.split_room_id = None;
                layout.split_below = below;
            }
        }
        TileContent::Viewer => {
            layout.stream_placement = placement_name(tertiary, below).into();
            if tertiary {
                layout.split_room_id2 = None;
                layout.split_below2 = below;
            } else {
                layout.split_room_id = None;
                layout.split_below = below;
            }
        }
    }
}

fn clear_occupant_layout(
    content: &TileContent,
    tertiary: bool,
    displaced: bool,
    layout: &mut Layout,
) {
    if tertiary {
        layout.split_room_id2 = None;
    } else {
        layout.split_room_id = None;
    }
    if displaced {
        match content {
            TileContent::Mixer => layout.mixer_placement = "Tab".into(),
            TileContent::Viewer => layout.stream_placement = "Tab".into(),
            TileContent::Room(_) | TileContent::Tools => {}
        }
    }
}

impl TilingState {
    pub fn new() -> Self {
        Self {
            secondary: None,
            tertiary: None,
            fraction1: DEFAULT_FRACTION_1,
            fraction2: DEFAULT_FRACTION_2,
            drag_zone: None,
        }
    }

    pub fn is_split(&self) -> bool {
        self.secondary.is_some()
    }

    pub fn contains_room(&self, room: &str) -> bool {
        matches!(self.secondary.as_ref().map(|s| &s.content), Some(TileContent::Room(id)) if id.as_ref() == room)
            || matches!(self.tertiary.as_ref().map(|s| &s.content), Some(TileContent::Room(id)) if id.as_ref() == room)
    }

    pub fn contains_tools(&self) -> bool {
        matches!(
            self.secondary.as_ref().map(|s| &s.content),
            Some(TileContent::Tools)
        ) || matches!(
            self.tertiary.as_ref().map(|s| &s.content),
            Some(TileContent::Tools)
        )
    }

    /// Updates the hovered drop zone; returns `true` when it changed.
    pub fn set_drag_zone(&mut self, zone: Option<TileZone>) -> bool {
        if self.drag_zone == zone {
            return false;
        }
        self.drag_zone = zone;
        true
    }

    /// Overlay caption for this drop zone.
    pub fn drag_hint_text(&self) -> Option<&'static str> {
        let third = self.secondary.is_some() && self.tertiary.is_none();
        match self.drag_zone? {
            TileZone::Main => Some("Open as tab"),
            TileZone::Right => Some(if third {
                "Split right (third column)"
            } else {
                "Split right"
            }),
            TileZone::Below => Some(if third {
                "Split below (third row)"
            } else {
                "Split below"
            }),
        }
    }

    /// Current arrangement based on occupied slots and split orientations.
    pub fn arrangement(&self) -> Arrangement {
        match (self.secondary.as_ref(), self.tertiary.as_ref()) {
            (None, None) => Arrangement::Single,
            (Some(s), None) | (None, Some(s)) => {
                if s.below {
                    Arrangement::SplitBelow
                } else {
                    Arrangement::SplitRight
                }
            }
            (Some(s), Some(t)) => match (s.below, t.below) {
                (false, false) => Arrangement::ThreeColumns,
                (true, true) => Arrangement::ThreeRows,
                (false, true) => Arrangement::RightThenBelow,
                (true, false) => Arrangement::BelowThenRight,
            },
        }
    }

    /// Promotes tertiary to secondary if secondary is empty, and clears stale layout ids.
    pub fn normalize(&mut self, layout: &mut Layout) {
        if self.secondary.is_none()
            && let Some(slot) = self.tertiary.take()
        {
            self.fraction1 = self.fraction2;
            self.fraction2 = DEFAULT_FRACTION_2;
            layout.split_room_id2 = None;
            layout.split_below2 = false;
            set_occupant_layout(&slot.content, false, slot.below, layout);
            self.secondary = Some(slot);
        }
        match self.secondary.as_ref() {
            Some(slot) => set_occupant_layout(&slot.content, false, slot.below, layout),
            None => layout.split_room_id = None,
        }
        match self.tertiary.as_ref() {
            Some(slot) => set_occupant_layout(&slot.content, true, slot.below, layout),
            None => layout.split_room_id2 = None,
        }
        self.clamp_fractions();
        layout.split_fraction = self.fraction1;
        layout.split_fraction2 = self.fraction2;
    }

    /// Splits a room into the workspace, allowing up to 3 panes and mixed orientations.
    ///
    /// - If `room` is already in a split slot, updates its orientation.
    /// - If `secondary` holds a `Mixer` or `Viewer`, displaces it first.
    /// - If both slots are occupied, displaces `secondary` and returns it in `replaced`.
    pub fn split_room(&mut self, room: Id, below: bool, layout: &mut Layout) -> SplitOutcome {
        if let Some(slot) = self.secondary.as_mut()
            && matches!(&slot.content, TileContent::Room(id) if id == &room)
        {
            if slot.below == below {
                return SplitOutcome {
                    changed: false,
                    replaced: None,
                };
            }
            slot.below = below;
            layout.split_below = below;
            self.clamp_fractions();
            layout.split_fraction = self.fraction1;
            layout.split_fraction2 = self.fraction2;
            return SplitOutcome {
                changed: true,
                replaced: None,
            };
        }
        if let Some(slot) = self.tertiary.as_mut()
            && matches!(&slot.content, TileContent::Room(id) if id == &room)
        {
            if slot.below == below {
                return SplitOutcome {
                    changed: false,
                    replaced: None,
                };
            }
            slot.below = below;
            layout.split_below2 = below;
            self.clamp_fractions();
            layout.split_fraction = self.fraction1;
            layout.split_fraction2 = self.fraction2;
            return SplitOutcome {
                changed: true,
                replaced: None,
            };
        }

        let mut replaced = None;
        if matches!(
            self.secondary.as_ref().map(|s| &s.content),
            Some(TileContent::Mixer | TileContent::Viewer)
        ) && let Some(old) = self.secondary.take()
        {
            clear_occupant_layout(&old.content, false, true, layout);
            replaced = Some(old.content);
        }

        let extra = self.place_in_slot(TileContent::Room(room), below, true, true, true, layout);
        if replaced.is_none() {
            replaced = extra;
        }
        self.normalize(layout);
        SplitOutcome {
            changed: true,
            replaced,
        }
    }

    /// Removes any split slot holding the primary room.
    ///
    /// When a valid `replacement` is given (different from `primary` and not already in
    /// another split slot), the first matching slot takes its place; any other matching slot
    /// is closed. Otherwise matching slots are closed. Returns whether anything changed.
    pub fn dedupe_against_primary(
        &mut self,
        primary: &Id,
        replacement: Option<&Id>,
        layout: &mut Layout,
    ) -> bool {
        let mut deduped = false;
        loop {
            let in_secondary = matches!(
                self.secondary.as_ref().map(|slot| &slot.content),
                Some(TileContent::Room(id)) if id == primary
            );
            let in_tertiary = matches!(
                self.tertiary.as_ref().map(|slot| &slot.content),
                Some(TileContent::Room(id)) if id == primary
            );
            if !in_secondary && !in_tertiary {
                break;
            }
            let valid = replacement.filter(|&prev| prev != primary && !self.contains_room(prev));
            if in_secondary {
                if let Some(prev) = valid {
                    if let Some(slot) = self.secondary.as_mut() {
                        slot.content = TileContent::Room(prev.clone());
                    }
                    self.normalize(layout);
                } else {
                    self.close_slot(false, layout);
                }
            } else if let Some(prev) = valid {
                if let Some(slot) = self.tertiary.as_mut() {
                    slot.content = TileContent::Room(prev.clone());
                }
                self.normalize(layout);
            } else {
                self.close_slot(true, layout);
            }
            deduped = true;
        }
        deduped
    }

    /// Docks the tools panel into a split slot.
    ///
    /// If tools is already docked, updates its orientation and returns `None`.
    /// Otherwise displaces `secondary` (if occupied) and returns it.
    pub fn dock_tools(&mut self, below: bool, layout: &mut Layout) -> Option<TileContent> {
        if let Some(slot) = self.secondary.as_mut()
            && slot.content == TileContent::Tools
        {
            slot.below = below;
            layout.split_below = below;
            self.normalize(layout);
            return None;
        }
        if let Some(slot) = self.tertiary.as_mut()
            && slot.content == TileContent::Tools
        {
            slot.below = below;
            layout.split_below2 = below;
            self.normalize(layout);
            return None;
        }

        let replaced = if let Some(old) = self.secondary.take() {
            clear_occupant_layout(&old.content, false, true, layout);
            Some(old.content)
        } else {
            None
        };

        let slot = TileSlot {
            content: TileContent::Tools,
            below,
        };
        set_occupant_layout(&slot.content, false, below, layout);
        self.secondary = Some(slot);
        self.normalize(layout);
        replaced
    }

    /// Places a tool (`Mixer`, `Viewer`, or `Tools`) into the secondary or tertiary slot.
    ///
    /// If the tool is already docked in that slot, updates its orientation in place.
    /// If it occupies the other slot, it moves cleanly without reporting itself as replaced.
    pub fn place_tool(
        &mut self,
        tool: TileContent,
        below: bool,
        tertiary: bool,
        layout: &mut Layout,
    ) -> Option<TileContent> {
        // Already in the target slot: just update orientation.
        if tertiary {
            if let Some(slot) = self.tertiary.as_mut()
                && slot.content == tool
            {
                slot.below = below;
                set_occupant_layout(&slot.content, true, below, layout);
                self.normalize(layout);
                return None;
            }
            if let Some(slot) = self.secondary.as_ref()
                && slot.content == tool
            {
                self.secondary = None;
                layout.split_room_id = None;
            }
        } else {
            if let Some(slot) = self.secondary.as_mut()
                && slot.content == tool
            {
                slot.below = below;
                set_occupant_layout(&slot.content, false, below, layout);
                self.normalize(layout);
                return None;
            }
            if let Some(slot) = self.tertiary.as_ref()
                && slot.content == tool
            {
                self.tertiary = None;
                layout.split_room_id2 = None;
            }
        }

        let replaced = self.place_in_slot(tool, below, !tertiary, true, false, layout);
        self.normalize(layout);
        replaced
    }

    fn place_in_slot(
        &mut self,
        content: TileContent,
        below: bool,
        prefer_secondary: bool,
        add_third: bool,
        allow_mixed: bool,
        layout: &mut Layout,
    ) -> Option<TileContent> {
        if prefer_secondary {
            if self.secondary.is_none() {
                set_occupant_layout(&content, false, below, layout);
                self.secondary = Some(TileSlot { content, below });
                None
            } else if add_third
                && self.tertiary.is_none()
                && (allow_mixed || self.secondary.as_ref().is_some_and(|s| s.below == below))
            {
                set_occupant_layout(&content, true, below, layout);
                self.tertiary = Some(TileSlot { content, below });
                None
            } else {
                let old = self.secondary.take().map(|s| {
                    clear_occupant_layout(&s.content, false, true, layout);
                    s.content
                });
                set_occupant_layout(&content, false, below, layout);
                self.secondary = Some(TileSlot { content, below });
                old
            }
        } else if self.tertiary.is_none() {
            set_occupant_layout(&content, true, below, layout);
            self.tertiary = Some(TileSlot { content, below });
            None
        } else {
            let old = self.tertiary.take().map(|s| {
                clear_occupant_layout(&s.content, true, true, layout);
                s.content
            });
            set_occupant_layout(&content, true, below, layout);
            self.tertiary = Some(TileSlot { content, below });
            old
        }
    }

    /// Closes the specified slot (`tertiary = false` closes secondary), promoting tertiary
    /// if secondary was closed.
    pub fn close_slot(&mut self, tertiary: bool, layout: &mut Layout) -> Option<TileContent> {
        let removed = if tertiary {
            self.tertiary.take()
        } else {
            self.secondary.take()
        }?;
        clear_occupant_layout(&removed.content, tertiary, false, layout);
        self.normalize(layout);
        Some(removed.content)
    }

    /// Closes the tertiary slot if present, otherwise the secondary slot.
    pub fn close_last(&mut self, layout: &mut Layout) -> Option<TileContent> {
        self.close_slot(self.tertiary.is_some(), layout)
    }

    /// Closes whichever slot holds `content`, returning `true` if found.
    pub fn close_content(&mut self, content: &TileContent, layout: &mut Layout) -> bool {
        if self
            .tertiary
            .as_ref()
            .is_some_and(|slot| &slot.content == content)
        {
            self.close_slot(true, layout);
            return true;
        }
        if self
            .secondary
            .as_ref()
            .is_some_and(|slot| &slot.content == content)
        {
            self.close_slot(false, layout);
            return true;
        }
        false
    }

    /// Swaps a split room with the primary room and returns the new primary room id
    /// Returns `None` if the requested slot does not hold a room.
    pub fn swap_with_primary(
        &mut self,
        tertiary: bool,
        current_primary: &Id,
        layout: &mut Layout,
    ) -> Option<Id> {
        let target_room = {
            let slot = if tertiary {
                self.tertiary.as_ref()
            } else {
                self.secondary.as_ref()
            }?;
            match &slot.content {
                TileContent::Room(id) => id.clone(),
                _ => return None,
            }
        };

        if &target_room == current_primary {
            self.close_slot(tertiary, layout);
            return Some(target_room);
        }

        let other_is_primary = {
            let other = if tertiary {
                self.secondary.as_ref()
            } else {
                self.tertiary.as_ref()
            };
            matches!(other.map(|s| &s.content), Some(TileContent::Room(id)) if id == current_primary)
        };

        if other_is_primary {
            if let (Some(sec), Some(ter)) = (self.secondary.as_mut(), self.tertiary.as_mut()) {
                std::mem::swap(&mut sec.content, &mut ter.content);
            }
        } else {
            let slot = if tertiary {
                self.tertiary.as_mut()
            } else {
                self.secondary.as_mut()
            };
            if let Some(slot) = slot {
                slot.content = TileContent::Room(current_primary.clone());
            }
        }

        self.normalize(layout);
        Some(target_room)
    }

    /// Restores split slots from persisted [`Layout`], skipping missing rooms and promoting
    /// tertiary to secondary if secondary is absent or missing.
    pub fn restore_from_layout(&mut self, layout: &Layout, room_exists: impl Fn(&str) -> bool) {
        self.secondary = None;
        self.tertiary = None;

        if let Some(id) = layout.split_room_id.as_deref() {
            if id == TOOLS_ID {
                self.secondary = Some(TileSlot {
                    content: TileContent::Tools,
                    below: layout.split_below,
                });
            } else if room_exists(id) {
                self.secondary = Some(TileSlot {
                    content: TileContent::Room(id.into()),
                    below: layout.split_below,
                });
            }
        }

        if let Some(id2) = layout.split_room_id2.as_deref() {
            if id2 == TOOLS_ID {
                let dup_tools = matches!(
                    self.secondary.as_ref().map(|s| &s.content),
                    Some(TileContent::Tools)
                );
                if !dup_tools {
                    self.tertiary = Some(TileSlot {
                        content: TileContent::Tools,
                        below: layout.split_below2,
                    });
                }
            } else if room_exists(id2) && !self.contains_room(id2) {
                self.tertiary = Some(TileSlot {
                    content: TileContent::Room(id2.into()),
                    below: layout.split_below2,
                });
            }
        }

        if self.secondary.is_none()
            && let Some(slot) = self.tertiary.take()
        {
            self.secondary = Some(slot);
            self.fraction1 = layout.split_fraction2;
            self.fraction2 = DEFAULT_FRACTION_2;
            self.clamp_fractions();
        } else {
            self.apply_fractions(layout);
        }
    }

    /// Reads and clamps split fractions from [`Layout`] for the current arrangement.
    pub fn apply_fractions(&mut self, layout: &Layout) {
        self.fraction1 = layout.split_fraction;
        self.fraction2 = layout.split_fraction2;
        self.clamp_fractions();
    }

    /// Updates `fraction1` (`which = 1`) or `fraction2` (`which = 2`), enforcing
    /// pane minimum clamps and syncing back to `layout`.
    pub fn set_fraction(&mut self, which: usize, raw: f64, layout: &mut Layout) {
        match which {
            1 => {
                let arr = self.arrangement();
                match arr {
                    Arrangement::ThreeColumns | Arrangement::ThreeRows => {
                        let f1 = sanitize_fraction(
                            raw,
                            DEFAULT_FRACTION_1,
                            THREE_PANE_MIN,
                            THREE_PANE_MAX,
                        );
                        let mut f2 = sanitize_fraction(
                            self.fraction2,
                            DEFAULT_FRACTION_2,
                            THREE_PANE_MIN,
                            THREE_PANE_MAX,
                        );
                        if f1 + f2 > THREE_PANE_SUM_MAX {
                            f2 = (THREE_PANE_SUM_MAX - f1).max(THREE_PANE_MIN);
                        }
                        self.fraction1 = f1;
                        self.fraction2 = f2;
                    }
                    Arrangement::RightThenBelow | Arrangement::BelowThenRight => {
                        self.fraction1 =
                            sanitize_fraction(raw, DEFAULT_FRACTION_1, TWO_PANE_MIN, TWO_PANE_MAX);
                        self.fraction2 = sanitize_fraction(
                            self.fraction2,
                            DEFAULT_FRACTION_2,
                            THREE_PANE_MIN,
                            THREE_PANE_MAX,
                        );
                    }
                    Arrangement::SplitRight | Arrangement::SplitBelow => {
                        self.fraction1 =
                            sanitize_fraction(raw, DEFAULT_FRACTION_1, TWO_PANE_MIN, TWO_PANE_MAX);
                    }
                    Arrangement::Single => {
                        self.fraction1 = sanitize_fraction(
                            raw,
                            DEFAULT_FRACTION_1,
                            THREE_PANE_MIN,
                            TWO_PANE_MAX,
                        );
                    }
                }
            }
            2 => {
                let arr = self.arrangement();
                match arr {
                    Arrangement::ThreeColumns | Arrangement::ThreeRows => {
                        let mut f1 = sanitize_fraction(
                            self.fraction1,
                            DEFAULT_FRACTION_1,
                            THREE_PANE_MIN,
                            THREE_PANE_MAX,
                        );
                        let f2 = sanitize_fraction(
                            raw,
                            DEFAULT_FRACTION_2,
                            THREE_PANE_MIN,
                            THREE_PANE_MAX,
                        );
                        if f1 + f2 > THREE_PANE_SUM_MAX {
                            f1 = (THREE_PANE_SUM_MAX - f2).max(THREE_PANE_MIN);
                        }
                        self.fraction1 = f1;
                        self.fraction2 = f2;
                    }
                    Arrangement::RightThenBelow | Arrangement::BelowThenRight => {
                        self.fraction1 = sanitize_fraction(
                            self.fraction1,
                            DEFAULT_FRACTION_1,
                            TWO_PANE_MIN,
                            TWO_PANE_MAX,
                        );
                        self.fraction2 = sanitize_fraction(
                            raw,
                            DEFAULT_FRACTION_2,
                            THREE_PANE_MIN,
                            THREE_PANE_MAX,
                        );
                    }
                    Arrangement::SplitRight | Arrangement::SplitBelow => {
                        self.fraction2 = sanitize_fraction(
                            raw,
                            DEFAULT_FRACTION_2,
                            THREE_PANE_MIN,
                            TWO_PANE_MAX,
                        );
                    }
                    Arrangement::Single => {
                        self.fraction2 = sanitize_fraction(
                            raw,
                            DEFAULT_FRACTION_2,
                            THREE_PANE_MIN,
                            TWO_PANE_MAX,
                        );
                    }
                }
            }
            _ => return,
        }
        layout.split_fraction = self.fraction1;
        layout.split_fraction2 = self.fraction2;
    }

    /// Adjusts split fractions from a pixel drag delta on splitter `which` (`1` or `2`).
    ///
    /// Positive `delta` moves the divider right or down, shrinking the trailing pane.
    pub fn drag_by_pixels(&mut self, which: usize, delta: f32, extent: f32, layout: &mut Layout) {
        if !delta.is_finite() || !extent.is_finite() || extent <= 0. {
            return;
        }
        let d = f64::from(delta) / f64::from(extent);
        match (self.arrangement(), which) {
            (Arrangement::ThreeColumns | Arrangement::ThreeRows, 2) => {
                // Keep primary width steady by trading space between secondary and tertiary.
                let new_f2 = sanitize_fraction(
                    self.fraction2 - d,
                    DEFAULT_FRACTION_2,
                    THREE_PANE_MIN,
                    THREE_PANE_MAX,
                );
                let applied = self.fraction2 - new_f2;
                let new_f1 = sanitize_fraction(
                    self.fraction1 + applied,
                    DEFAULT_FRACTION_1,
                    THREE_PANE_MIN,
                    THREE_PANE_MAX,
                );
                if new_f1 + new_f2 <= THREE_PANE_SUM_MAX {
                    self.fraction1 = new_f1;
                    self.fraction2 = new_f2;
                    layout.split_fraction = self.fraction1;
                    layout.split_fraction2 = self.fraction2;
                } else {
                    self.set_fraction(2, new_f2, layout);
                }
            }
            (_, 1) => self.set_fraction(1, self.fraction1 - d, layout),
            (_, 2) => self.set_fraction(2, self.fraction2 - d, layout),
            _ => {}
        }
    }

    fn clamp_fractions(&mut self) {
        match self.arrangement() {
            Arrangement::Single => {
                self.fraction1 = sanitize_fraction(
                    self.fraction1,
                    DEFAULT_FRACTION_1,
                    THREE_PANE_MIN,
                    TWO_PANE_MAX,
                );
                self.fraction2 = sanitize_fraction(
                    self.fraction2,
                    DEFAULT_FRACTION_2,
                    THREE_PANE_MIN,
                    TWO_PANE_MAX,
                );
            }
            Arrangement::SplitRight | Arrangement::SplitBelow => {
                self.fraction1 = sanitize_fraction(
                    self.fraction1,
                    DEFAULT_FRACTION_1,
                    TWO_PANE_MIN,
                    TWO_PANE_MAX,
                );
                self.fraction2 = sanitize_fraction(
                    self.fraction2,
                    DEFAULT_FRACTION_2,
                    THREE_PANE_MIN,
                    TWO_PANE_MAX,
                );
            }
            Arrangement::ThreeColumns | Arrangement::ThreeRows => {
                let mut f1 = sanitize_fraction(
                    self.fraction1,
                    DEFAULT_FRACTION_1,
                    THREE_PANE_MIN,
                    THREE_PANE_MAX,
                );
                let mut f2 = sanitize_fraction(
                    self.fraction2,
                    DEFAULT_FRACTION_2,
                    THREE_PANE_MIN,
                    THREE_PANE_MAX,
                );
                if f1 + f2 > THREE_PANE_SUM_MAX {
                    f1 = f1.min(THREE_PANE_NORMALIZE_CAP);
                    f2 = f2.min(THREE_PANE_SUM_MAX - f1).max(THREE_PANE_MIN);
                }
                self.fraction1 = f1;
                self.fraction2 = f2;
            }
            Arrangement::RightThenBelow | Arrangement::BelowThenRight => {
                self.fraction1 = sanitize_fraction(
                    self.fraction1,
                    DEFAULT_FRACTION_1,
                    TWO_PANE_MIN,
                    TWO_PANE_MAX,
                );
                self.fraction2 = sanitize_fraction(
                    self.fraction2,
                    DEFAULT_FRACTION_2,
                    THREE_PANE_MIN,
                    THREE_PANE_MAX,
                );
            }
        }
    }
}

/// Content and accessibility labels for a framed split pane header.
pub struct TileChrome {
    pub title: SharedString,
    pub swap_label: Option<&'static str>,
    pub toggle_axis: Option<(&'static str, &'static str, Activate)>,
    pub close_label: &'static str,
    pub body: AnyElement,
}

/// Renders a themed split pane container with a compact `c.bar` header, `c.line` border,
/// optional swap/focus title button, and a `CAPTION_CLOSE` button.
pub fn render_tile_frame(
    id: impl Into<ElementId>,
    chrome: TileChrome,
    on_swap: Option<Activate>,
    on_close: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let base_id = id.into();
    let c = theme(cx).colors;
    let header_title: AnyElement = match on_swap {
        Some(swap) => {
            let swap_label = chrome.swap_label.unwrap_or("Swap with primary pane");
            let swap_a11y = swap.clone();
            div()
                .id((base_id.clone(), "swap"))
                .role(Role::Button)
                .aria_label(swap_label)
                .flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .items_center()
                .px(px(4.))
                .rounded(px(2.))
                .cursor(CursorStyle::PointingHand)
                .text_color(c.ink)
                .hover(move |s| s.bg(c.hover).text_color(c.accent))
                .active(move |s| s.bg(c.selection))
                .focusable()
                .tab_index(0)
                .focus_visible(move |s| s.bg(c.hover).border_1().border_color(c.accent))
                .tooltip(tooltip(swap_label))
                .on_click(move |_, window, cx| swap(window, cx))
                .on_a11y_action(gpui::AccessibleAction::Click, move |_, window, cx| {
                    swap_a11y(window, cx)
                })
                .child(div().min_w_0().truncate().child(chrome.title))
                .into_any_element()
        }
        None => div()
            .flex_1()
            .min_w_0()
            .px(px(4.))
            .truncate()
            .text_color(c.faint)
            .child(chrome.title)
            .into_any_element(),
    };

    div()
        .id(base_id.clone())
        .flex()
        .flex_col()
        .size_full()
        .min_w_0()
        .min_h_0()
        .bg(theme(cx).backing(c.panel))
        .border_1()
        .border_color(c.line)
        .overflow_hidden()
        .child(
            div()
                .flex()
                .flex_none()
                .items_center()
                .justify_between()
                .gap(px(4.))
                .h(px(26.))
                .px(px(4.))
                .bg(theme(cx).surface(c.bar))
                .border_b_1()
                .border_color(c.line)
                .text_size(px(12.))
                .child(header_title)
                .when_some(chrome.toggle_axis, |this, (label, code, on_toggle)| {
                    this.child(
                        Button::glyph((base_id.clone(), "axis"), code, label)
                            .width(px(22.))
                            .height(px(20.))
                            .glyph_size(px(10.))
                            .tab_stop(false)
                            .on_click(move |_, window, cx| on_toggle(window, cx)),
                    )
                })
                .child(
                    Button::glyph((base_id, "close"), glyph::CAPTION_CLOSE, chrome.close_label)
                        .width(px(22.))
                        .height(px(20.))
                        .glyph_size(px(10.))
                        .tab_stop(false)
                        .on_click(move |_, window, cx| on_close(window, cx)),
                ),
        )
        .child(
            div()
                .flex()
                .flex_col()
                .flex_1()
                .min_w_0()
                .min_h_0()
                .overflow_hidden()
                .child(chrome.body),
        )
        .into_any_element()
}

/// Flex-star child with proportional weight.
fn star_pane(weight: f64, min_w: f32, min_h: f32, child: AnyElement) -> gpui::Div {
    let mut pane = div()
        .flex()
        .flex_col()
        .flex_shrink(1.)
        .min_w(px(min_w))
        .min_h(px(min_h))
        .overflow_hidden()
        .child(child);
    let style = pane.style();
    style.flex_grow = Some(weight.max(0.01) as f32);
    style.flex_basis = Some(px(0.).into());
    pane
}

fn drag_overlay(state: &TilingState, cx: &App) -> Option<AnyElement> {
    let zone = state.drag_zone?;
    let label = state.drag_hint_text()?;
    let c = theme(cx).colors;

    let hint = div()
        .absolute()
        .flex()
        .items_center()
        .justify_center()
        .bg(c.accent.opacity(0.14))
        .border_2()
        .border_color(c.accent)
        .when(zone == TileZone::Main, |this| this.inset_0())
        .when(zone == TileZone::Right, |this| {
            this.top_0().bottom_0().right_0().left(relative(0.6))
        })
        .when(zone == TileZone::Below, |this| {
            this.left_0().right_0().bottom_0().top(relative(0.72))
        })
        .child(
            div()
                .px(px(10.))
                .py(px(4.))
                .rounded(px(3.))
                .bg(c.bar)
                .border_1()
                .border_color(c.accent)
                .text_size(px(12.))
                .text_color(c.ink)
                .child(label),
        );

    Some(hint.into_any_element())
}

/// Arranges primary, secondary, and optional tertiary panes using [`Splitter`] controls,
/// enforcing exact fractions, minimum pane dimensions, and optional drag-zone overlay.
#[allow(clippy::too_many_arguments)]
pub fn render_tiled_workspace(
    primary: AnyElement,
    secondary: Option<AnyElement>,
    tertiary: Option<AnyElement>,
    state: &TilingState,
    on_drag_1: impl Fn(Pixels, &mut Window, &mut App) + 'static,
    on_drag_2: impl Fn(Pixels, &mut Window, &mut App) + 'static,
    on_release: impl Fn(&mut Window, &mut App) + 'static,
    cx: &App,
) -> AnyElement {
    let mut clamped = state.clone();
    clamped.clamp_fractions();
    let f1 = clamped.fraction1;
    let f2 = clamped.fraction2;
    let release = Rc::new(on_release);

    let splitter_1 = |axis: Axis| {
        let rel = release.clone();
        Splitter::new("tile-splitter-1", "Resize split pane", axis, on_drag_1)
            .thickness(px(SPLITTER_SIZE))
            .on_release(move |w, cx| rel(w, cx))
    };
    let splitter_2 = |axis: Axis| {
        let rel = release.clone();
        Splitter::new("tile-splitter-2", "Resize third pane", axis, on_drag_2)
            .thickness(px(SPLITTER_SIZE))
            .on_release(move |w, cx| rel(w, cx))
    };

    let layout: AnyElement = match (secondary, tertiary) {
        (None, None) => div()
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .child(primary)
            .into_any_element(),
        (Some(sec), None) | (None, Some(sec)) => {
            let below = match clamped.arrangement() {
                Arrangement::SplitBelow => true,
                Arrangement::SplitRight => false,
                _ => clamped
                    .secondary
                    .as_ref()
                    .or(clamped.tertiary.as_ref())
                    .is_some_and(|s| s.below),
            };
            if below {
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(star_pane(1.0 - f1, 0., MIN_PANE_HEIGHT, primary))
                    .child(splitter_1(Axis::Vertical))
                    .child(star_pane(f1, 0., MIN_PANE_HEIGHT, sec))
                    .into_any_element()
            } else {
                div()
                    .flex()
                    .flex_row()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(star_pane(1.0 - f1, MIN_PANE_WIDTH, 0., primary))
                    .child(splitter_1(Axis::Horizontal))
                    .child(star_pane(f1, MIN_PANE_WIDTH, 0., sec))
                    .into_any_element()
            }
        }
        (Some(sec), Some(ter)) => match clamped.arrangement() {
            Arrangement::ThreeRows => div()
                .flex()
                .flex_col()
                .size_full()
                .min_w_0()
                .min_h_0()
                .child(star_pane(1.0 - f1 - f2, 0., MIN_PANE_HEIGHT, primary))
                .child(splitter_1(Axis::Vertical))
                .child(star_pane(f1, 0., MIN_PANE_HEIGHT, sec))
                .child(splitter_2(Axis::Vertical))
                .child(star_pane(f2, 0., MIN_PANE_HEIGHT, ter))
                .into_any_element(),
            Arrangement::RightThenBelow => {
                let right_col = div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(star_pane(1.0 - f2, 0., MIN_PANE_HEIGHT, sec))
                    .child(splitter_2(Axis::Vertical))
                    .child(star_pane(f2, 0., MIN_PANE_HEIGHT, ter));
                div()
                    .flex()
                    .flex_row()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(star_pane(1.0 - f1, MIN_PANE_WIDTH, 0., primary))
                    .child(splitter_1(Axis::Horizontal))
                    .child(star_pane(
                        f1,
                        MIN_PANE_WIDTH,
                        0.,
                        right_col.into_any_element(),
                    ))
                    .into_any_element()
            }
            Arrangement::BelowThenRight => {
                let bottom_row = div()
                    .flex()
                    .flex_row()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(star_pane(1.0 - f2, MIN_PANE_WIDTH, 0., sec))
                    .child(splitter_2(Axis::Horizontal))
                    .child(star_pane(f2, MIN_PANE_WIDTH, 0., ter));
                div()
                    .flex()
                    .flex_col()
                    .size_full()
                    .min_w_0()
                    .min_h_0()
                    .child(star_pane(1.0 - f1, 0., MIN_PANE_HEIGHT, primary))
                    .child(splitter_1(Axis::Vertical))
                    .child(star_pane(
                        f1,
                        0.,
                        MIN_PANE_HEIGHT,
                        bottom_row.into_any_element(),
                    ))
                    .into_any_element()
            }
            _ => div()
                .flex()
                .flex_row()
                .size_full()
                .min_w_0()
                .min_h_0()
                .child(star_pane(1.0 - f1 - f2, MIN_PANE_WIDTH, 0., primary))
                .child(splitter_1(Axis::Horizontal))
                .child(star_pane(f1, MIN_PANE_WIDTH, 0., sec))
                .child(splitter_2(Axis::Horizontal))
                .child(star_pane(f2, MIN_PANE_WIDTH, 0., ter))
                .into_any_element(),
        },
    };

    div()
        .relative()
        .flex()
        .flex_col()
        .size_full()
        .min_w_0()
        .min_h_0()
        .child(layout)
        .when_some(drag_overlay(state, cx), |this, overlay| this.child(overlay))
        .into_any_element()
}

struct ToolEntry {
    id: &'static str,
    label: SharedString,
    cmd: Cmd,
    enabled: bool,
}

/// Dockable quick-actions panel.
///
/// Groups commands from `Channel`, `Voice`, and `Tools` with compact themed headers
/// and flat left-aligned buttons, emitting [`Cmd`] when clicked.
pub struct ToolsDock {
    scroll: ScrollHandle,
    has_room: bool,
    has_threads: bool,
    voice: VoiceMenu,
}

impl Default for ToolsDock {
    fn default() -> Self {
        Self::new()
    }
}

impl EventEmitter<Cmd> for ToolsDock {}

impl ToolsDock {
    pub fn new() -> Self {
        Self {
            scroll: ScrollHandle::new(),
            has_room: true,
            has_threads: true,
            voice: VoiceMenu::default(),
        }
    }

    pub fn set_context(
        &mut self,
        has_room: bool,
        has_threads: bool,
        voice: VoiceMenu,
        cx: &mut Context<Self>,
    ) {
        self.has_room = has_room;
        self.has_threads = has_threads;
        self.voice = voice;
        cx.notify();
    }

    #[cfg(test)]
    pub fn is_tool_enabled(&self, id: &str) -> Option<bool> {
        self.sections()
            .into_iter()
            .flat_map(|(_, entries)| entries)
            .find(|entry| entry.id == id)
            .map(|entry| entry.enabled)
    }

    fn sections(&self) -> Vec<(&'static str, Vec<ToolEntry>)> {
        let has_room = self.has_room;
        let voice = &self.voice;
        let mute_label = if voice.muted == Some(true) {
            "Unmute"
        } else {
            "Mute"
        };
        let deafen_label = if voice.deafened == Some(true) {
            "Undeafen"
        } else {
            "Deafen"
        };
        let live_label = if voice.sharing_open {
            "Show my stream"
        } else {
            "Go Live…"
        };

        vec![
            (
                "Channel",
                vec![
                    ToolEntry {
                        id: "tool-star",
                        label: "Toggle favorite".into(),
                        cmd: Cmd::Run(Action::Star),
                        enabled: has_room,
                    },
                    ToolEntry {
                        id: "tool-find",
                        label: "Find in this channel".into(),
                        cmd: Cmd::Run(Action::Find),
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-search",
                        label: "Search conversations…".into(),
                        cmd: Cmd::OpenSearch,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-pins",
                        label: "Pinned messages…".into(),
                        cmd: Cmd::Pins,
                        enabled: has_room,
                    },
                    ToolEntry {
                        id: "tool-bookmarks",
                        label: "Bookmarks…".into(),
                        cmd: Cmd::Run(Action::Bookmarks),
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-threads",
                        label: "Threads…".into(),
                        cmd: Cmd::ToggleThreads,
                        enabled: self.has_threads,
                    },
                    ToolEntry {
                        id: "tool-mark-read",
                        label: "Mark read".into(),
                        cmd: Cmd::Run(Action::MarkChannel),
                        enabled: has_room,
                    },
                    ToolEntry {
                        id: "tool-mark-all",
                        label: "Mark all loaded channels read".into(),
                        cmd: Cmd::MarkAll,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-refresh",
                        label: "Refresh messages".into(),
                        cmd: Cmd::Run(Action::Refresh),
                        enabled: has_room,
                    },
                    ToolEntry {
                        id: "tool-older",
                        label: "Load older messages".into(),
                        cmd: Cmd::LoadOlder,
                        enabled: has_room,
                    },
                    ToolEntry {
                        id: "tool-attach",
                        label: "Attach files…".into(),
                        cmd: Cmd::Run(Action::Attach),
                        enabled: has_room,
                    },
                ],
            ),
            (
                "Voice",
                vec![
                    ToolEntry {
                        id: "tool-mixer",
                        label: "Open voice mixer…".into(),
                        cmd: Cmd::Run(Action::CallDetails),
                        enabled: voice.in_call,
                    },
                    ToolEntry {
                        id: "tool-mute",
                        label: mute_label.into(),
                        cmd: Cmd::Run(Action::MuteVoice),
                        enabled: voice.muted.is_some(),
                    },
                    ToolEntry {
                        id: "tool-deafen",
                        label: deafen_label.into(),
                        cmd: Cmd::Run(Action::DeafenVoice),
                        enabled: voice.deafened.is_some(),
                    },
                    ToolEntry {
                        id: "tool-leave",
                        label: "Leave voice".into(),
                        cmd: Cmd::LeaveCall,
                        enabled: voice.in_call,
                    },
                    ToolEntry {
                        id: "tool-live",
                        label: live_label.into(),
                        cmd: Cmd::Run(Action::ShareScreen),
                        enabled: voice.sharing_open || voice.can_share,
                    },
                    ToolEntry {
                        id: "tool-voice-settings",
                        label: "Voice & video settings…".into(),
                        cmd: Cmd::VoiceSettings,
                        enabled: true,
                    },
                ],
            ),
            (
                "Tools",
                vec![
                    ToolEntry {
                        id: "tool-profile",
                        label: "My profile…".into(),
                        cmd: Cmd::OpenSelfProfile,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-friends",
                        label: "Friends…".into(),
                        cmd: Cmd::OpenFriends,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-notifications",
                        label: "Notifications…".into(),
                        cmd: Cmd::OpenNotifications,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-join-server",
                        label: "Add a server…".into(),
                        cmd: Cmd::OpenJoinServer,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-msg-log",
                        label: "Message log…".into(),
                        cmd: Cmd::OpenMessageLog,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-addons",
                        label: "Add-ons…".into(),
                        cmd: Cmd::OpenAddons,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-accounts",
                        label: "Accounts…".into(),
                        cmd: Cmd::OpenAccounts,
                        enabled: true,
                    },
                    ToolEntry {
                        id: "tool-prefs",
                        label: "Preferences…".into(),
                        cmd: Cmd::Run(Action::Preferences),
                        enabled: true,
                    },
                ],
            ),
        ]
    }
}

impl Render for ToolsDock {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let sections = self.sections();

        let mut list = div().flex().flex_col().w_full().p(px(6.)).gap(px(1.));
        for (idx, (heading, entries)) in sections.into_iter().enumerate() {
            list = list.child(
                div()
                    .when(idx > 0, |this| this.mt(px(6.)))
                    .px(px(8.))
                    .py(px(2.))
                    .text_size(px(11.))
                    .text_color(c.faint)
                    .child(heading),
            );
            for entry in entries {
                let cmd = entry.cmd;
                let cmd_a11y = cmd.clone();
                let mut row = div()
                    .id(entry.id)
                    .role(Role::Button)
                    .aria_label(entry.label.clone())
                    .flex()
                    .items_center()
                    .w_full()
                    .px(px(8.))
                    .py(px(3.5))
                    .rounded(px(2.))
                    .text_size(px(12.5))
                    .text_color(c.ink)
                    .truncate()
                    .child(entry.label);

                if entry.enabled {
                    let weak = cx.weak_entity();
                    row = row
                        .cursor(CursorStyle::Arrow)
                        .focusable()
                        .tab_index(0)
                        .hover(move |s| s.bg(c.hover))
                        .active(move |s| s.bg(c.selection))
                        .focus_visible(move |s| s.bg(c.hover).border_1().border_color(c.accent))
                        .on_click(cx.listener(move |_, _, _, cx| {
                            cx.emit(cmd.clone());
                        }))
                        .on_a11y_action(gpui::AccessibleAction::Click, move |_, _, cx| {
                            let cmd = cmd_a11y.clone();
                            let _ = weak.update(cx, |_, cx| {
                                cx.emit(cmd);
                            });
                        });
                } else {
                    row = row.opacity(0.38);
                }
                list = list.child(row);
            }
        }

        div()
            .id("tools-dock")
            .flex()
            .flex_col()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(theme(cx).dock_panel())
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(list)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(name: &str) -> Id {
        name.into()
    }

    fn approx(a: f64, b: f64) {
        assert!((a - b).abs() < 1e-6, "expected {b}, got {a}");
    }

    #[test]
    fn tile_zone_matches_csharp_thresholds_and_bounds() {
        assert_eq!(tile_zone(10., 10., 0., 100., false), None);
        assert_eq!(tile_zone(10., 10., 100., -1., false), None);
        assert_eq!(tile_zone(f32::NAN, 10., 100., 100., false), None);
        assert_eq!(tile_zone(-1., 10., 100., 100., false), None);
        assert_eq!(tile_zone(101., 10., 100., 100., false), None);
        assert_eq!(tile_zone(10., 101., 100., 100., false), None);

        // Main area
        assert_eq!(tile_zone(50., 50., 100., 100., false), Some(TileZone::Main));
        assert_eq!(tile_zone(60., 72., 100., 100., false), Some(TileZone::Main));
        // Right edge threshold (> 0.6 * w)
        assert_eq!(
            tile_zone(60.1, 50., 100., 100., false),
            Some(TileZone::Right)
        );
        // Tools handle forces Right unless in the Below strip
        assert_eq!(tile_zone(20., 20., 100., 100., true), Some(TileZone::Right));
        assert_eq!(tile_zone(20., 73., 100., 100., true), Some(TileZone::Below));
        // Below edge threshold (> 0.72 * h) wins over Right
        assert_eq!(
            tile_zone(90., 72.1, 100., 100., false),
            Some(TileZone::Below)
        );
    }

    #[test]
    fn all_seven_arrangements_report_correctly() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        assert_eq!(state.arrangement(), Arrangement::Single);

        state.split_room(id("b"), false, &mut layout);
        assert_eq!(state.arrangement(), Arrangement::SplitRight);

        state.split_room(id("b"), true, &mut layout);
        assert_eq!(state.arrangement(), Arrangement::SplitBelow);

        state.split_room(id("c"), true, &mut layout);
        assert_eq!(state.arrangement(), Arrangement::ThreeRows);

        state.split_room(id("b"), false, &mut layout);
        assert_eq!(state.arrangement(), Arrangement::RightThenBelow);

        state.split_room(id("c"), false, &mut layout);
        assert_eq!(state.arrangement(), Arrangement::ThreeColumns);

        state.split_room(id("b"), true, &mut layout);
        assert_eq!(state.arrangement(), Arrangement::BelowThenRight);
    }

    #[test]
    fn split_room_promotes_two_to_three_and_displaces_oldest_secondary_when_full() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();

        let r1 = state.split_room(id("r2"), false, &mut layout);
        assert!(r1.changed);
        assert_eq!(r1.replaced, None);
        assert_eq!(layout.split_room_id.as_deref(), Some("r2"));
        assert!(!layout.split_below);

        // No-op when same room and orientation
        let dup = state.split_room(id("r2"), false, &mut layout);
        assert!(!dup.changed);
        assert_eq!(dup.replaced, None);

        // Mixed orientation promotion to tertiary
        let r2 = state.split_room(id("r3"), true, &mut layout);
        assert!(r2.changed);
        assert_eq!(r2.replaced, None);
        assert_eq!(state.arrangement(), Arrangement::RightThenBelow);
        assert_eq!(layout.split_room_id2.as_deref(), Some("r3"));
        assert!(layout.split_below2);

        // Full: displaces secondary (r2), keeps tertiary (r3)
        let r3 = state.split_room(id("r4"), false, &mut layout);
        assert!(r3.changed);
        assert_eq!(r3.replaced, Some(TileContent::Room(id("r2"))));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("r4")))
        );
        assert_eq!(
            state.tertiary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("r3")))
        );
        assert_eq!(layout.split_room_id.as_deref(), Some("r4"));
        assert_eq!(layout.split_room_id2.as_deref(), Some("r3"));
    }

    #[test]
    fn split_room_displaces_mixer_or_viewer_from_secondary() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();

        assert_eq!(
            state.place_tool(TileContent::Mixer, false, false, &mut layout),
            None
        );
        assert_eq!(layout.mixer_placement, "Right");

        let outcome = state.split_room(id("r2"), true, &mut layout);
        assert!(outcome.changed);
        assert_eq!(outcome.replaced, Some(TileContent::Mixer));
        assert_eq!(layout.mixer_placement, "Tab");
        assert_eq!(layout.split_room_id.as_deref(), Some("r2"));
        assert!(layout.split_below);
    }

    #[test]
    fn dedupe_against_primary_replaces_secondary_and_tertiary_with_valid_replacement() {
        // Matching secondary slot is replaced in place, preserving orientation.
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("a"), false, &mut layout);
        state.split_room(id("c"), true, &mut layout);
        assert!(state.dedupe_against_primary(&id("a"), Some(&id("b")), &mut layout));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("b")))
        );
        assert_eq!(
            state.tertiary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("c")))
        );
        assert_eq!(layout.split_room_id.as_deref(), Some("b"));
        assert_eq!(layout.split_room_id2.as_deref(), Some("c"));

        // Matching tertiary slot is replaced in place, preserving orientation.
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);
        state.split_room(id("a"), true, &mut layout);
        assert!(state.dedupe_against_primary(&id("a"), Some(&id("c")), &mut layout));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("b")))
        );
        assert_eq!(
            state.tertiary,
            Some(TileSlot {
                content: TileContent::Room(id("c")),
                below: true,
            })
        );
        assert_eq!(layout.split_room_id2.as_deref(), Some("c"));
        assert!(layout.split_below2);
    }

    #[test]
    fn dedupe_against_primary_closes_slot_without_valid_replacement() {
        // No replacement closes the matching secondary slot.
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("a"), false, &mut layout);
        assert!(state.dedupe_against_primary(&id("a"), None, &mut layout));
        assert!(state.secondary.is_none());
        assert!(state.tertiary.is_none());
        assert_eq!(layout.split_room_id, None);

        // Replacement equal to primary closes the slot.
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);
        state.split_room(id("a"), true, &mut layout);
        assert!(state.dedupe_against_primary(&id("a"), Some(&id("a")), &mut layout));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("b")))
        );
        assert!(state.tertiary.is_none());
        assert_eq!(layout.split_room_id2, None);

        // Replacement already present in the other split slot closes the matching slot.
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);
        state.split_room(id("a"), true, &mut layout);
        assert!(state.dedupe_against_primary(&id("a"), Some(&id("b")), &mut layout));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("b")))
        );
        assert!(state.tertiary.is_none());
    }

    #[test]
    fn dedupe_against_primary_removes_every_duplicate_when_both_slots_match() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.secondary = Some(TileSlot {
            content: TileContent::Room(id("a")),
            below: false,
        });
        state.tertiary = Some(TileSlot {
            content: TileContent::Room(id("a")),
            below: true,
        });
        assert!(state.dedupe_against_primary(&id("a"), Some(&id("b")), &mut layout));
        assert!(!state.contains_room(&id("a")));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("b")))
        );
        assert!(state.tertiary.is_none());
        assert_eq!(layout.split_room_id.as_deref(), Some("b"));
        assert_eq!(layout.split_room_id2, None);
    }

    #[test]
    fn dedupe_against_primary_is_noop_when_primary_is_not_split() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);
        state.split_room(id("c"), true, &mut layout);
        let before_state = state.clone();
        let before_layout = layout.clone();
        assert!(!state.dedupe_against_primary(&id("a"), Some(&id("d")), &mut layout));
        assert_eq!(state, before_state);
        assert_eq!(layout.split_room_id, before_layout.split_room_id);
        assert_eq!(layout.split_room_id2, before_layout.split_room_id2);
        assert_eq!(layout.split_below, before_layout.split_below);
        assert_eq!(layout.split_below2, before_layout.split_below2);
    }

    #[test]
    fn swap_with_primary_handles_regular_other_slot_and_same_room() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);
        state.split_room(id("c"), true, &mut layout);

        // Swap secondary ("b") with primary ("a")
        let next = state.swap_with_primary(false, &id("a"), &mut layout);
        assert_eq!(next, Some(id("b")));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("a")))
        );
        assert_eq!(layout.split_room_id.as_deref(), Some("a"));

        // Now primary is "b"; swap tertiary ("c") with primary ("b")
        let next = state.swap_with_primary(true, &id("b"), &mut layout);
        assert_eq!(next, Some(id("c")));
        assert_eq!(
            state.tertiary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("b")))
        );

        // Swap where other slot already holds current_primary ("a" is in secondary)
        let next = state.swap_with_primary(true, &id("a"), &mut layout);
        assert_eq!(next, Some(id("b")));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("b")))
        );
        assert_eq!(
            state.tertiary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("a")))
        );

        // Swapping a slot that equals current_primary closes that slot
        let next = state.swap_with_primary(false, &id("b"), &mut layout);
        assert_eq!(next, Some(id("b")));
        assert_eq!(
            state.secondary.as_ref().map(|s| &s.content),
            Some(&TileContent::Room(id("a")))
        );
        assert!(state.tertiary.is_none());
    }

    #[test]
    fn close_slot_close_last_close_content_and_normalize_promote_tertiary() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);
        state.split_room(id("c"), true, &mut layout);
        state.set_fraction(2, 0.25, &mut layout);

        // Close secondary -> tertiary promotes to secondary keeping its orientation and fraction
        let closed = state.close_slot(false, &mut layout);
        assert_eq!(closed, Some(TileContent::Room(id("b"))));
        assert_eq!(
            state.secondary,
            Some(TileSlot {
                content: TileContent::Room(id("c")),
                below: true,
            })
        );
        assert!(state.tertiary.is_none());
        assert_eq!(layout.split_room_id.as_deref(), Some("c"));
        assert!(layout.split_below);
        assert_eq!(layout.split_room_id2, None);
        approx(state.fraction1, 0.25);

        // close_last closes secondary when tertiary is empty
        assert_eq!(
            state.close_last(&mut layout),
            Some(TileContent::Room(id("c")))
        );
        assert!(!state.is_split());
        assert_eq!(layout.split_room_id, None);

        // close_content works for tools too
        state.dock_tools(true, &mut layout);
        assert!(state.contains_tools());
        assert!(state.close_content(&TileContent::Tools, &mut layout));
        assert!(!state.contains_tools());
        assert!(!state.close_content(&TileContent::Tools, &mut layout));
    }

    #[test]
    fn restore_from_layout_handles_tools_missing_rooms_and_promotion() {
        let mut state = TilingState::new();
        let layout = Layout {
            split_room_id: Some("missing".into()),
            split_below: false,
            split_room_id2: Some(TOOLS_ID.into()),
            split_below2: true,
            split_fraction: 0.55,
            split_fraction2: 0.35,
            ..Layout::default()
        };

        state.restore_from_layout(&layout, |rid| rid == "live");
        assert_eq!(
            state.secondary,
            Some(TileSlot {
                content: TileContent::Tools,
                below: true,
            })
        );
        assert!(state.tertiary.is_none());
        approx(state.fraction1, 0.35);

        // Duplicate @tools in both slots keeps only secondary
        let dup_tools = Layout {
            split_room_id: Some(TOOLS_ID.into()),
            split_room_id2: Some(TOOLS_ID.into()),
            ..Layout::default()
        };
        state.restore_from_layout(&dup_tools, |_| true);
        assert!(state.secondary.is_some());
        assert!(state.tertiary.is_none());
    }

    #[test]
    fn fraction_clamping_covers_nan_inf_bounds_and_three_pane_sum() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();

        // 2-pane clamps: 0.2..=0.75
        state.split_room(id("b"), false, &mut layout);
        state.set_fraction(1, f64::NAN, &mut layout);
        approx(state.fraction1, DEFAULT_FRACTION_1);
        state.set_fraction(1, f64::INFINITY, &mut layout);
        approx(state.fraction1, DEFAULT_FRACTION_1);
        state.set_fraction(1, 0.05, &mut layout);
        approx(state.fraction1, 0.2);
        state.set_fraction(1, 0.99, &mut layout);
        approx(state.fraction1, 0.75);

        // 3-pane same axis: each 0.15..=0.6, sum <= 0.85
        state.split_room(id("c"), false, &mut layout);
        state.set_fraction(1, 0.6, &mut layout);
        state.set_fraction(2, 0.6, &mut layout);
        approx(state.fraction2, 0.6);
        approx(state.fraction1, 0.25);
        assert!(state.fraction1 + state.fraction2 <= 0.85 + 1e-9);

        // apply_fractions enforces sum cap even if layout persisted > 0.85
        layout.split_fraction = 0.6;
        layout.split_fraction2 = 0.6;
        state.apply_fractions(&layout);
        assert!(state.fraction1 + state.fraction2 <= 0.85 + 1e-9);
        assert!(state.fraction1 >= 0.15 && state.fraction1 <= 0.6);
        assert!(state.fraction2 >= 0.15 && state.fraction2 <= 0.6);

        // 3-pane mixed axis: f1 in 0.2..=0.75, f2 in 0.15..=0.6 (independent)
        state.split_room(id("c"), true, &mut layout);
        state.set_fraction(1, 0.75, &mut layout);
        state.set_fraction(2, 0.6, &mut layout);
        approx(state.fraction1, 0.75);
        approx(state.fraction2, 0.6);
        state.set_fraction(1, 0.1, &mut layout);
        state.set_fraction(2, 0.05, &mut layout);
        approx(state.fraction1, 0.2);
        approx(state.fraction2, 0.15);
    }

    #[test]
    fn drag_hint_text_matches_slot_count() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        assert_eq!(state.drag_hint_text(), None);

        state.set_drag_zone(Some(TileZone::Main));
        assert_eq!(state.drag_hint_text(), Some("Open as tab"));
        state.set_drag_zone(Some(TileZone::Right));
        assert_eq!(state.drag_hint_text(), Some("Split right"));

        state.split_room(id("b"), false, &mut layout);
        assert_eq!(state.drag_hint_text(), Some("Split right (third column)"));
        state.set_drag_zone(Some(TileZone::Below));
        assert_eq!(state.drag_hint_text(), Some("Split below (third row)"));
    }

    #[test]
    fn drag_by_pixels_shrinks_trailing_pane_and_preserves_clamps() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);
        state.set_fraction(1, 0.4, &mut layout);

        // Moving divider right by 100px in a 1000px container shrinks right pane by 0.1
        state.drag_by_pixels(1, 100., 1000., &mut layout);
        approx(state.fraction1, 0.3);
        approx(layout.split_fraction, 0.3);

        // Invalid extent is ignored
        state.drag_by_pixels(1, 50., 0., &mut layout);
        approx(state.fraction1, 0.3);
    }

    #[test]
    fn dock_tools_updates_in_place_or_displaces_secondary() {
        let mut state = TilingState::new();
        let mut layout = Layout::default();
        state.split_room(id("b"), false, &mut layout);

        let replaced = state.dock_tools(true, &mut layout);
        assert_eq!(replaced, Some(TileContent::Room(id("b"))));
        assert_eq!(layout.split_room_id.as_deref(), Some(TOOLS_ID));
        assert!(layout.split_below);

        // Re-docking tools changes orientation without displacing itself
        assert_eq!(state.dock_tools(false, &mut layout), None);
        assert!(!layout.split_below);
        assert!(state.contains_tools());
    }
}
