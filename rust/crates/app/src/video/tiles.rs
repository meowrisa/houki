//! The tiles of the stream view: what there is to show, how it is laid out and how one
//! tile looks. Clicks are answered by [`StreamViewer`].

use super::{
    common,
    viewer::{Look, StreamViewer},
};
use crate::{
    art,
    calls::{
        model::Person,
        stage::blend,
        widgets::{avatar, status_marks},
    },
    icons::glyph,
    theme::theme,
    ui::{Button, Slider},
};
use aaacord_session::calls::contract::MAX_WATCHED;
use aaacord_types::Id;
use gpui::{
    AnyElement, Context, FontWeight, Hsla, InteractiveElement as _, IntoElement, MouseButton,
    ParentElement as _, Role, SharedString, StatefulInteractiveElement as _, Styled as _, Window,
    div, prelude::FluentBuilder as _, px, rgb, rgba,
};

/// Between and around tiles.
pub(crate) const GAP: f32 = 4.;
/// Tiles get no narrower than this; the area scrolls instead.
const NARROWEST: f32 = 112.;
/// Below this a view has no room for a strip of small tiles.
const STRIP_FROM: f32 = 170.;
/// A tile this wide has room for its own volume slider.
const SLIDER_FROM: f32 = 190.;

/// One thing a tile can show.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tile {
    Stream(Id),
    Person(Id),
}

impl Tile {
    pub(crate) fn key(&self) -> SharedString {
        match self {
            Self::Stream(id) => format!("stream-{id}").into(),
            Self::Person(id) => format!("person-{id}").into(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) struct Grid {
    pub columns: usize,
    pub width: f32,
    pub height: f32,
}

/// The columns that make `count` 16:9 tiles as large as they can be in an area.
pub(crate) fn grid(count: usize, width: f32, height: f32) -> Grid {
    let count = count.max(1);
    let across = |columns: usize| (width - GAP * (columns + 1) as f32) / columns as f32;
    let mut best = (1, 0.);
    for columns in 1..=count {
        let rows = count.div_ceil(columns) as f32;
        let down = (height - GAP * (rows + 1.)) / rows;
        let tile = across(columns).min(down * 16. / 9.);
        if tile > best.1 {
            best = (columns, tile);
        }
    }
    let (mut columns, mut tile) = best;
    if tile < NARROWEST {
        columns = (((width - GAP) / (NARROWEST + GAP)) as usize).clamp(1, count);
        tile = across(columns).clamp(1., NARROWEST * 1.5);
    }
    Grid {
        columns,
        width: tile.floor(),
        height: (tile * 9. / 16.).floor(),
    }
}

/// The height of the strip of small tiles, or `None` where there is no room for one.
pub(crate) fn strip(height: f32) -> Option<f32> {
    (height >= STRIP_FROM).then(|| (height * 0.18).clamp(56., 92.).round())
}

/// How one tile is drawn.
#[derive(Clone, Copy)]
pub(crate) struct Place {
    pub width: f32,
    pub height: f32,
    /// In the large area rather than the strip.
    pub large: bool,
    /// Fills the area instead of keeping to 16:9.
    pub fill: bool,
    /// The only tile there is.
    pub alone: bool,
}

/// Whether there is a stream of theirs to watch.
pub(crate) fn offers(person: &Person) -> bool {
    person.streaming && !person.me
}

fn over() -> Hsla {
    rgba(0x090A0DC0).into()
}

fn light() -> Hsla {
    rgb(0xE8E9F1).into()
}

impl StreamViewer {
    /// Streams first, those being watched before the others, then the people of the call.
    /// Someone who shares is only there as their stream.
    pub(crate) fn tiles(&self, people: &[Person]) -> Vec<Tile> {
        let watched = self.watched().iter().map(|w| w.owner.clone());
        let others = people
            .iter()
            .filter(|p| offers(p) && !self.watches(&p.id))
            .map(|p| p.id.clone());
        let people = people
            .iter()
            .filter(|p| self.look().people && !offers(p) && !self.watches(&p.id))
            .map(|p| Tile::Person(p.id.clone()));
        let streams = watched.chain(others).map(Tile::Stream);
        streams.chain(people).collect()
    }

    /// Splits the tiles into the large ones and the strip.
    pub(crate) fn split(&self, tiles: Vec<Tile>) -> (Vec<Tile>, Vec<Tile>) {
        let Look { focus, .. } = self.look();
        if focus.is_empty() {
            return (tiles, Vec::new());
        }
        tiles.into_iter().partition(|tile| focus.contains(tile))
    }

    /// The name on a dark plate in the corner of a tile.
    fn plate(&self, person: &Person, live: bool, cx: &Context<Self>) -> impl IntoElement + use<> {
        let marked =
            person.muted || person.deafened || person.speaking || person.streaming && !live;
        div()
            .absolute()
            .left(px(2.))
            .bottom(px(2.))
            .max_w_full()
            .flex()
            .items_center()
            .gap(px(4.))
            .px(px(5.))
            .h(px(18.))
            .rounded(px(3.))
            .bg(over())
            .text_size(px(11.))
            .text_color(light())
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .font_weight(FontWeight::SEMIBOLD)
                    .child(SharedString::from(person.name.to_string())),
            )
            .when(live, |plate| plate.child(common::badge("LIVE", true, cx)))
            .when(marked, |plate| plate.child(status_marks(person, !live, cx)))
    }

    /// The buttons shown while the pointer is over a tile.
    fn tile_buttons(
        &self,
        tile: &Tile,
        place: Place,
        group: SharedString,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let key = tile.key();
        let id = |name: &str| SharedString::from(format!("{name}-{key}"));
        let several = self.look().focus.len() > 1;
        let button = |id, code, name| {
            Button::glyph(id, code, name)
                .width(px(22.))
                .height(px(22.))
                .glyph_size(px(11.))
                .color(light())
                // Unseen without the pointer. The bars do the same for the large stream.
                .tab_stop(false)
        };
        let mut row = div()
            .absolute()
            .top(px(4.))
            .right(px(4.))
            .flex()
            .items_center()
            .rounded(px(3.))
            .bg(over())
            .invisible()
            .group_hover(group, |row| row.visible())
            // Not a click on the tile.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation());
        // Beside what is large already, or out of a group of large ones.
        if !place.large {
            let add = tile.clone();
            row = row.child(
                button(id("beside"), "\u{e89a}", "Show side by side").on_click(cx.listener(
                    move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_beside(add.clone(), cx);
                    },
                )),
            );
        } else if several {
            let remove = tile.clone();
            row = row.child(
                button(id("beside"), "\u{e73f}", "Shrink tile").on_click(cx.listener(
                    move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_beside(remove.clone(), cx);
                    },
                )),
            );
        }
        if let Tile::Stream(owner) = tile
            && let Some(volume) = self.volume_of(owner)
        {
            let (mute, stop) = (owner.clone(), owner.clone());
            let silent = volume == 0;
            if place.large && place.width >= SLIDER_FROM && !place.fill {
                let (weak, owner) = (cx.weak_entity(), owner.clone());
                row = row.child(
                    div().px(px(5.)).child(
                        Slider::new(id("volume"), "Stream volume", volume as f32, 0.0..=200.0)
                            .width(px(70.))
                            .tab_stop(false)
                            .on_change(move |value, _, cx| {
                                let _ = weak.update(cx, |this, cx| {
                                    this.set_volume(&owner, value.round() as i32, cx)
                                });
                            }),
                    ),
                );
            }
            row = row
                .child(
                    button(
                        id("mute"),
                        if silent { glyph::MUTE } else { "\u{e767}" },
                        if silent {
                            "Unmute stream"
                        } else {
                            "Mute stream"
                        },
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.toggle_mute(&mute, cx);
                    })),
                )
                .child(
                    button(id("stop"), glyph::CAPTION_CLOSE, "Stop watching").on_click(
                        cx.listener(move |this, _, _, cx| {
                            cx.stop_propagation();
                            this.stop(&stop, cx);
                        }),
                    ),
                );
        }
        row
    }

    /// A picture with whatever has to be said over it.
    fn stream_face(
        &self,
        person: &Person,
        place: Place,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let owner = person.id.clone();
        if let Some(watched) = self.watched().iter().find(|w| w.owner == owner) {
            let small = (!place.fill).then(|| (place.height * window.scale_factor()).ceil() as u32);
            watched
                .picture
                .update(cx, |picture, _| picture.draw_small(small));
            let note = self.note(watched, cx);
            return div()
                .size_full()
                .child(watched.picture.clone())
                // A last picture under a paused or lost stream stays, dimmed.
                .children(note.map(common::overlay))
                .into_any_element();
        }
        let full = self.watched().len() >= MAX_WATCHED;
        let blocked = full || !self.available(cx);
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            // Clear of the name in a small tile.
            .when(place.height < 80., |this| this.items_start().pt(px(2.)))
            .child(
                Button::new(SharedString::from(format!("watch-{owner}")), "Watch")
                    .danger()
                    .text_size(px(11.))
                    .height(px(22.))
                    .padding_x(px(7.))
                    .disabled(blocked)
                    .tooltip(if full {
                        format!("You can watch {MAX_WATCHED} streams at once")
                    } else {
                        format!("Watch {}’s stream", person.name)
                    })
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.ask(owner.clone(), cx);
                    })),
            )
            .into_any_element()
    }

    pub(crate) fn tile(
        &self,
        tile: &Tile,
        person: &Person,
        place: Place,
        window: &Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let theme = theme(cx).clone();
        let c = theme.colors;
        let key = tile.key();
        let stream = matches!(tile, Tile::Stream(_));
        let playing = stream && self.watches(&person.id);
        let surface = if stream {
            common::stage_color()
        } else {
            blend(c.bar, theme.name_color(art::index(&person.name)))
        };
        let face = if stream {
            self.stream_face(person, place, window, cx)
        } else {
            let size = (place.height * 0.44).clamp(20., 96.).round();
            let store = self.store().clone();
            let scale = window.scale_factor();
            div()
                .size_full()
                .flex()
                .items_center()
                .justify_center()
                .pb(px(if place.large { 0. } else { 16. }))
                .child(avatar(&store, person, px(size), surface, scale, false, cx))
                .into_any_element()
        };
        // The bars around a stream that fills the view say all of this already.
        let bare = place.fill && stream;
        let name = if stream {
            format!("{}’s stream", person.name)
        } else {
            person.describe()
        };
        let enlarge = !place.large || self.look().focus.is_empty();
        let buttons = (!place.fill && (playing || !stream))
            .then(|| self.tile_buttons(tile, place, key.clone(), cx));
        // One shown alone has nothing to change places with.
        let clickable = !place.alone && (playing || !stream);
        let chosen = tile.clone();
        let selector = key.clone();
        div()
            .id(key.clone())
            .group(key)
            .debug_selector(move || selector.to_string())
            .role(if clickable { Role::Button } else { Role::Group })
            .aria_label(name)
            .relative()
            .flex_none()
            .overflow_hidden()
            .bg(surface)
            .map(|this| {
                if place.fill {
                    this.size_full()
                } else {
                    this.w(px(place.width)).h(px(place.height))
                }
            })
            .when(!place.fill, |this| this.rounded(px(5.)))
            .when(!place.alone, |this| {
                this.border_2()
                    .border_color(if person.speaking && !place.fill {
                        c.good
                    } else {
                        gpui::transparent_black()
                    })
            })
            .when(clickable, |this| {
                this.when_some(self.focus_of(tile), |this, handle| {
                    this.track_focus(&handle.clone().tab_index(0).tab_stop(true))
                })
                .focus_visible(move |s| s.border_color(c.accent))
                .cursor_pointer()
                .when(enlarge, |this| {
                    this.hover(move |s| s.border_color(c.accent))
                })
                .on_click(cx.listener(
                    move |this, event: &gpui::ClickEvent, _, cx| {
                        // The second click of a double click is for full screen.
                        if event.click_count() < 2 {
                            this.toggle_focus(chosen.clone(), cx);
                        }
                    },
                ))
            })
            .child(face)
            .children((!bare).then(|| self.plate(person, stream, cx)))
            .children(buttons)
            .into_any_element()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tiles_are_as_large_as_the_area_allows() {
        // Two side by side in a wide area, stacked in a tall one.
        assert_eq!(grid(2, 1200., 400.).columns, 2);
        assert_eq!(grid(2, 400., 900.).columns, 1);
        assert_eq!(grid(4, 800., 450.).columns, 2);
        for count in 1..=12 {
            let fit = grid(count, 900., 560.);
            let rows = count.div_ceil(fit.columns) as f32;
            assert!(fit.columns as f32 * (fit.width + GAP) + GAP <= 900.);
            assert!(rows * (fit.height + GAP) + GAP <= 560., "{count}: {fit:?}");
        }
    }

    #[test]
    fn a_crowd_scrolls_instead_of_shrinking_away() {
        let fit = grid(40, 500., 200.);
        assert!(fit.width >= 100., "{fit:?}");
        assert!(fit.columns as f32 * (fit.width + GAP) + GAP <= 500.);
        let narrow = grid(3, 60., 60.);
        assert_eq!(narrow.columns, 1);
        assert!(narrow.width <= 60. && narrow.height > 0.);
    }

    #[test]
    fn the_strip_needs_room() {
        assert_eq!(strip(120.), None);
        assert_eq!(strip(200.), Some(56.));
        assert_eq!(strip(2000.), Some(92.));
    }
}
