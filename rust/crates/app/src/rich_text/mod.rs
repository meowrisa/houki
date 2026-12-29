//! Message text with inline pictures. GPUI's `StyledText` cannot place an image inside a
//! wrapped line, so this element wraps runs and boxes itself (`layout`), shapes each piece
//! with the window's text system and handles links, spoilers and mouse selection.

mod content;
pub mod layout;
mod selection;

pub use content::{Builder, Fill, Link, RichContent, Run, RunKind, SpanStyle, Tone};
pub use selection::{Selection, TextPos};

use crate::{
    media,
    theme::{Theme, theme},
};
use gpui::{
    App, AvailableSpace, Bounds, CursorStyle, DispatchPhase, Element, ElementId, Entity, Font,
    FontStyle, FontWeight, GlobalElementId, Hitbox, HitboxBehavior, Hsla, InspectorElementId,
    LayoutId, MouseButton, MouseDownEvent, MouseMoveEvent, MouseUpEvent, ObjectFit, Pixels, Point,
    ShapedLine, SharedString, StrikethroughStyle, Style, TextAlign, TextRun, TextStyle,
    UnderlineStyle, Window, fill, point, px, size,
};
use layout::{FontBox, Layout, Measure, Piece, PieceKind, SPOILER_LABEL, baseline_drop};
use std::{collections::HashSet, rc::Rc, sync::Arc};

pub type OnLink = Rc<dyn Fn(&Link, &mut Window, &mut App)>;

/// One block of rich text. Font, size and ink come from the surrounding text style.
pub struct RichText {
    /// Fonts and sizes of this list, when they differ from the application theme.
    theme: Option<Rc<Theme>>,
    content: Arc<RichContent>,
    selection: Entity<Selection>,
    message: i64,
    block: u32,
    on_link: Option<OnLink>,
}

impl RichText {
    pub fn new(
        content: Arc<RichContent>,
        selection: Entity<Selection>,
        message: i64,
        block: u32,
    ) -> Self {
        Self {
            content,
            selection,
            message,
            block,
            on_link: None,
            theme: None,
        }
    }

    pub fn theme(mut self, theme: Rc<Theme>) -> Self {
        self.theme = Some(theme);
        self
    }

    pub fn on_link(mut self, on_link: OnLink) -> Self {
        self.on_link = Some(on_link);
        self
    }
}

/// Everything needed to measure and style runs, captured while the text style is current.
#[derive(Clone)]
struct Styler {
    content: Arc<RichContent>,
    base: TextStyle,
    size: Pixels,
    theme: Theme,
}

impl Styler {
    fn span(&self, run: Option<usize>) -> Option<&SpanStyle> {
        run.map(|run| &self.content.runs()[run].style)
    }

    fn size(&self, run: Option<usize>) -> Pixels {
        self.span(run)
            .and_then(|style| style.size)
            .map_or(self.size, px)
    }

    fn font(&self, run: Option<usize>) -> Font {
        let mut font = self.base.font();
        let Some(style) = self.span(run) else {
            return font;
        };
        if style.code {
            font.family = self.theme.fonts.code.clone();
        }
        if style.bold {
            font.weight = FontWeight::BOLD;
        } else if style.semibold {
            font.weight = FontWeight::SEMIBOLD;
        }
        if style.italic {
            font.style = FontStyle::Italic;
        }
        font
    }

    fn color(&self, tone: Tone) -> Hsla {
        let colors = &self.theme.colors;
        match tone {
            Tone::Ink => self.base.color,
            Tone::Faint => colors.faint,
            Tone::Accent => colors.accent,
            Tone::Danger => colors.danger,
            Tone::Good => colors.good,
        }
    }

    fn fill_color(&self, style: &SpanStyle) -> Option<Hsla> {
        let colors = &self.theme.colors;
        style.fill.map(|fill| match fill {
            Fill::Selection => colors.selection,
            Fill::Base => colors.base,
            Fill::Hover => colors.hover,
            Fill::Bar => colors.bar,
        })
    }

    fn shape(
        &self,
        run: usize,
        text: &str,
        color: Hsla,
        cover: bool,
        window: &mut Window,
    ) -> ShapedLine {
        let mut style = self.span(Some(run)).cloned().unwrap_or_default();
        // A cover says nothing about what is under it: no underline, strike or font clues.
        if cover {
            style.underline = false;
            style.strike = false;
        }
        let font = if cover {
            self.base.font()
        } else {
            self.font(Some(run))
        };
        let runs = [TextRun {
            len: text.len(),
            font,
            color,
            background_color: None,
            underline: style.underline.then(|| UnderlineStyle {
                thickness: px(1.),
                color: Some(color),
                wavy: false,
            }),
            strikethrough: style.strike.then(|| StrikethroughStyle {
                thickness: px(1.),
                color: Some(color),
            }),
        }];
        window
            .text_system()
            .shape_line(text.to_string().into(), self.size(Some(run)), &runs, None)
    }

    /// An emoji without artwork: the system glyph or an initial, centred in its box.
    fn paint_label(
        &self,
        label: &SharedString,
        area: Bounds<Pixels>,
        window: &mut Window,
        cx: &mut App,
    ) {
        let letter = label.chars().count() == 1 && label.chars().all(char::is_alphanumeric);
        if letter {
            window.paint_quad(fill(area, self.theme.colors.hover).corner_radii(px(3.)));
        }
        let size = (area.size.height * if letter { 0.6 } else { 0.8 }).max(px(9.));
        let mut font = self.base.font();
        font.weight = FontWeight::SEMIBOLD;
        let line = window.text_system().shape_line(
            label.clone(),
            size,
            &[TextRun {
                len: label.len(),
                font,
                color: self.base.color,
                background_color: None,
                underline: None,
                strikethrough: None,
            }],
            None,
        );
        let left = area.origin.x + (area.size.width - line.width()).max(px(0.)) / 2.;
        let _ = line.paint(
            point(left, area.origin.y),
            area.size.height,
            TextAlign::Left,
            None,
            window,
            cx,
        );
    }

    /// The line box of a run's font: distance above and below the baseline.
    fn line_box(&self, run: Option<usize>, window: &mut Window) -> FontBox {
        let size = self.size(run);
        let height = self.theme.metrics.line_height(size);
        let system = window.text_system();
        let font = system.resolve_font(&self.font(run));
        let above = system.baseline_offset(font, size, height).as_f32().round();
        FontBox {
            above,
            below: height.as_f32() - above,
        }
    }

    fn wrap(&self, width: Option<f32>, revealed: &HashSet<u32>, window: &mut Window) -> Layout {
        struct WindowMeasure<'a> {
            styler: &'a Styler,
            window: &'a mut Window,
        }
        impl Measure for WindowMeasure<'_> {
            fn width(&mut self, run: usize, text: &str) -> f32 {
                self.styler
                    .shape(run, text, self.styler.base.color, false, self.window)
                    .width()
                    .as_f32()
            }
            fn cover_width(&mut self, run: usize, text: &str) -> f32 {
                self.styler
                    .shape(run, text, self.styler.base.color, true, self.window)
                    .width()
                    .as_f32()
            }
            fn font_box(&mut self, run: Option<usize>) -> FontBox {
                self.styler.line_box(run, self.window)
            }
        }
        layout::wrap(
            &self.content,
            width,
            revealed,
            &mut WindowMeasure {
                styler: self,
                window,
            },
        )
    }
}

pub struct RequestState {
    styler: Styler,
    revealed: HashSet<u32>,
}

/// A wrapped block placed on screen, shared by the paint pass and the mouse handlers.
struct Placed {
    origin: Point<Pixels>,
    bounds: Bounds<Pixels>,
    layout: Layout,
    /// Per line, per piece; `None` for pictures.
    shaped: Vec<Vec<Option<ShapedLine>>>,
}

impl Placed {
    fn local(&self, position: Point<Pixels>) -> (f32, f32) {
        (
            (position.x - self.origin.x).as_f32(),
            (position.y - self.origin.y).as_f32(),
        )
    }

    fn offset_at(&self, position: Point<Pixels>) -> usize {
        let (x, y) = self.local(position);
        self.layout.offset_at(x, y, &|piece, x| {
            self.shaped_for(piece)
                .map_or(0, |line| line.closest_index_for_x(px(x)))
        })
    }

    fn shaped_for(&self, piece: &Piece) -> Option<&ShapedLine> {
        self.layout
            .lines
            .iter()
            .zip(&self.shaped)
            .find_map(|(line, shaped)| {
                let index = line.pieces.iter().position(|p| std::ptr::eq(p, piece))?;
                shaped[index].as_ref()
            })
    }

    fn piece_bounds(&self, line: &layout::Line, piece: &Piece) -> Bounds<Pixels> {
        Bounds::new(
            self.origin + point(px(piece.x), px(line.top)),
            size(px(piece.width), px(line.height)),
        )
    }

    /// How far a point is from this block, weighting rows far above columns.
    fn distance(&self, position: Point<Pixels>) -> f32 {
        let outside =
            |v: Pixels, from: Pixels, to: Pixels| (from - v).max(v - to).max(px(0.)).as_f32();
        outside(position.y, self.bounds.top(), self.bounds.bottom()) * 10_000.
            + outside(position.x, self.bounds.left(), self.bounds.right())
    }
}

pub struct PrepaintState {
    placed: Rc<Placed>,
    hitbox: Hitbox,
    /// Links and hidden spoilers, for the hand cursor.
    targets: Vec<Hitbox>,
}

impl Element for RichText {
    type RequestLayoutState = RequestState;
    type PrepaintState = PrepaintState;

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, RequestState) {
        let base = window.text_style();
        let styler = Styler {
            content: self.content.clone(),
            size: base.font_size.to_pixels(window.rem_size()),
            base,
            theme: self
                .theme
                .as_deref()
                .cloned()
                .unwrap_or_else(|| theme(cx).clone()),
        };
        let revealed = self
            .selection
            .read(cx)
            .revealed_in(self.message, self.block);
        let measure = (styler.clone(), revealed.clone());
        let layout_id =
            window.request_measured_layout(Style::default(), move |known, available, window, _| {
                let width = known.width.or(match available.width {
                    AvailableSpace::Definite(width) => Some(width),
                    _ => None,
                });
                let layout = measure
                    .0
                    .wrap(width.map(|w| w.as_f32()), &measure.1, window);
                size(px(layout.width.ceil()), px(layout.height))
            });
        (layout_id, RequestState { styler, revealed })
    }

    fn prepaint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut RequestState,
        window: &mut Window,
        _: &mut App,
    ) -> PrepaintState {
        let styler = &state.styler;
        let layout = styler.wrap(Some(bounds.size.width.as_f32()), &state.revealed, window);
        let shaped = layout
            .lines
            .iter()
            .map(|line| {
                line.pieces
                    .iter()
                    .map(|piece| {
                        let style = &self.content.runs()[piece.run].style;
                        let (text, color) = match piece.kind {
                            PieceKind::Text => (
                                &self.content.text()[piece.range.clone()],
                                styler.color(style.tone),
                            ),
                            PieceKind::Spoiler => (SPOILER_LABEL, styler.theme.colors.faint),
                            PieceKind::Image => return None,
                        };
                        let cover = piece.kind == PieceKind::Spoiler;
                        Some(styler.shape(piece.run, text, color, cover, window))
                    })
                    .collect()
            })
            .collect();
        let placed = Rc::new(Placed {
            origin: bounds.origin,
            bounds,
            layout,
            shaped,
        });
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        let mut targets = Vec::new();
        for line in &placed.layout.lines {
            for piece in &line.pieces {
                let style = &self.content.runs()[piece.run].style;
                if style.link.is_some() || piece.kind == PieceKind::Spoiler {
                    let area = placed.piece_bounds(line, piece);
                    targets.push(window.insert_hitbox(area, HitboxBehavior::Normal));
                }
            }
        }
        PrepaintState {
            placed,
            hitbox,
            targets,
        }
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        state: &mut RequestState,
        prepaint: &mut PrepaintState,
        window: &mut Window,
        cx: &mut App,
    ) {
        self.paint_text(&state.styler, &prepaint.placed, window, cx);
        window.set_cursor_style(CursorStyle::IBeam, &prepaint.hitbox);
        for target in &prepaint.targets {
            window.set_cursor_style(CursorStyle::PointingHand, target);
        }
        self.listen(prepaint.placed.clone(), prepaint.hitbox.clone(), window);
    }
}

impl RichText {
    fn paint_text(&self, styler: &Styler, placed: &Placed, window: &mut Window, cx: &mut App) {
        let selected =
            self.selection
                .read(cx)
                .range_in(self.message, self.block, self.content.len());
        let highlight = if styler.theme.matched() {
            styler.theme.colors.selection
        } else {
            styler.theme.colors.accent.opacity(0.35)
        };
        for (line, shaped) in placed.layout.lines.iter().zip(&placed.shaped) {
            let baseline = placed.origin.y + px(line.top + line.baseline);
            for (piece, shaped) in line.pieces.iter().zip(shaped) {
                let run = &self.content.runs()[piece.run];
                let left = placed.origin.x + px(piece.x);
                let font = styler.line_box(Some(piece.run), window);
                let text_top = baseline - px(font.above);
                let line_height = px(font.above + font.below);
                let back = match piece.kind {
                    PieceKind::Spoiler => Some(styler.theme.colors.hover),
                    _ => styler.fill_color(&run.style),
                };
                if let Some(color) = back {
                    let area =
                        Bounds::new(point(left, text_top), size(px(piece.width), line_height));
                    window.paint_quad(fill(area, color).corner_radii(px(3.)));
                }
                match (&run.kind, shaped) {
                    (
                        RunKind::Image {
                            image,
                            source,
                            label,
                            width,
                            height,
                        },
                        _,
                    ) if piece.kind == PieceKind::Image => {
                        let top = baseline + px(baseline_drop(*height) - *height);
                        let area = Bounds::new(point(left, top), size(px(*width), px(*height)));
                        let found = image
                            .clone()
                            .or_else(|| source.as_ref().and_then(|source| media::get(source, cx)));
                        match found {
                            Some(image) => {
                                let corners = Default::default();
                                let area = ObjectFit::Contain.get_bounds(area, image.size(0));
                                let frame = if window.content_mask().bounds.intersects(&area) {
                                    crate::motion::frame(&image, window, cx)
                                } else {
                                    0
                                };
                                // A failed upload leaves the space blank.
                                let _ =
                                    window.paint_image(area, area, corners, image, frame, false);
                            }
                            None => {
                                if let Some(label) = label {
                                    styler.paint_label(label, area, window, cx);
                                }
                            }
                        }
                    }
                    (_, Some(shaped)) => {
                        // `paint` centres the font in the line height, matching `line_box`.
                        let _ = shaped.paint(
                            point(left, text_top),
                            line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        );
                    }
                    _ => {}
                }
                let Some(selected) = &selected else {
                    continue;
                };
                let from = selected.start.max(piece.range.start);
                let to = selected.end.min(piece.range.end);
                if from >= to {
                    continue;
                }
                let (start, end) = match (piece.kind, shaped) {
                    (PieceKind::Text, Some(shaped)) => (
                        shaped.x_for_index(from - piece.range.start),
                        shaped.x_for_index(to - piece.range.start),
                    ),
                    _ => (px(0.), px(piece.width)),
                };
                window.paint_quad(fill(
                    Bounds::new(
                        point(left + start, placed.origin.y + px(line.top)),
                        size(end - start, px(line.height)),
                    ),
                    highlight,
                ));
            }
        }
    }

    fn listen(&self, placed: Rc<Placed>, hitbox: Hitbox, window: &mut Window) {
        let (message, block) = (self.message, self.block);
        let at = move |offset| TextPos {
            message,
            block,
            offset,
        };

        let selection = self.selection.clone();
        let content = self.content.clone();
        let down = placed.clone();
        window.on_mouse_event(move |event: &MouseDownEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble
                || event.button != MouseButton::Left
                || !hitbox.is_hovered(window)
            {
                return;
            }
            let offset = down.offset_at(event.position);
            let (x, y) = down.local(event.position);
            let target = down
                .layout
                .piece_at(x, y)
                .filter(|piece| {
                    content.runs()[piece.run].style.link.is_some()
                        || piece.kind == PieceKind::Spoiler
                })
                .map(|piece| (message, block, piece.run));
            let focus = selection.read(cx).focus_handle().clone();
            window.focus(&focus, cx);
            window.prevent_default();
            selection.update(cx, |selection, cx| {
                match event.click_count {
                    _ if event.modifiers.shift => selection.extend(at(offset)),
                    2 => {
                        let word = layout::word_at(content.text(), offset);
                        selection.begin(at(word.start), at(word.end));
                    }
                    n if n >= 3 => selection.begin(at(0), at(content.len())),
                    _ => selection.begin(at(offset), at(offset)),
                }
                selection.pressed = target;
                cx.notify();
            });
            window.refresh();
        });

        let selection = self.selection.clone();
        let moved = placed.clone();
        window.on_mouse_event(move |event: &MouseMoveEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || !selection.read(cx).is_dragging() {
                return;
            }
            let changed = selection.update(cx, |selection, cx| {
                if event.pressed_button != Some(MouseButton::Left) {
                    // Released outside the window.
                    return selection.end_drag();
                }
                let offset = moved.offset_at(event.position);
                let changed =
                    selection.drag_to(event.position, moved.distance(event.position), at(offset));
                if changed {
                    cx.notify();
                }
                changed
            });
            if changed {
                window.refresh();
            }
        });

        let selection = self.selection.clone();
        let content = self.content.clone();
        let on_link = self.on_link.clone();
        window.on_mouse_event(move |event: &MouseUpEvent, phase, window, cx| {
            if phase != DispatchPhase::Bubble || event.button != MouseButton::Left {
                return;
            }
            let (x, y) = placed.local(event.position);
            let released = placed
                .layout
                .piece_at(x, y)
                .map(|piece| (message, block, piece.run));
            let clicked = selection.update(cx, |selection, cx| {
                selection.end_drag();
                let pressed = selection.pressed;
                // A drag that selected text is not a click.
                if pressed.is_none() || pressed != released || selection.range().is_some() {
                    return None;
                }
                selection.pressed = None;
                cx.notify();
                pressed
            });
            let Some((_, _, run)) = clicked else {
                return;
            };
            let style = &content.runs()[run].style;
            if let Some(id) = style.spoiler
                && !selection.read(cx).revealed_in(message, block).contains(&id)
            {
                selection.update(cx, |selection, cx| {
                    selection.toggle_spoiler(message, block, id);
                    cx.notify();
                });
                window.refresh();
            } else if let (Some(link), Some(on_link)) = (&style.link, &on_link) {
                on_link(link, window, cx);
            }
        });
    }
}

/// A selection for one list of messages.
pub fn selection(cx: &mut App) -> Entity<Selection> {
    use gpui::AppContext as _;
    cx.new(Selection::new)
}
