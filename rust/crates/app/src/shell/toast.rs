//! The in-app toast: a card shown as an overlay inside the main Houki window, anchored to
//! a corner of the client area. No separate top-level window is opened.

use super::{
    Shell,
    alerts::{AlertPayload, TOAST_LIFETIME, ToastEvent, ToastView},
};
use aaacord_state::settings::Corner;
use gpui::{
    AppContext as _, Bounds, Context, Entity, Pixels, Point, Size, Subscription, point, px, size,
};

/// The gap between the card and the edges of the main window.
pub(super) const MARGIN: f32 = 14.;

/// An alert on its way to a toast.
pub(super) struct Note {
    pub payload: AlertPayload,
    pub corner: Corner,
}

#[derive(Default)]
pub(super) enum Toast {
    #[default]
    Closed,
    Open {
        view: Entity<ToastView>,
        corner: Corner,
        _sub: Subscription,
    },
}

impl Toast {
    /// The card view when a toast is open, for the shell to render as an overlay.
    pub(super) fn view(&self) -> Option<Entity<ToastView>> {
        match self {
            Self::Open { view, .. } => Some(view.clone()),
            Self::Closed => None,
        }
    }

    /// Which corner of the client area the open card occupies.
    pub(super) fn corner(&self) -> Option<Corner> {
        match self {
            Self::Open { corner, .. } => Some(*corner),
            Self::Closed => None,
        }
    }

    /// Dismisses the toast. The caller clears `toast_dismiss` and notifies the shell.
    pub(super) fn close(&mut self) {
        *self = Self::Closed;
    }
}

/// The top-left corner of a card of `size` in `corner` of `area`, kept inside `area`.
pub(super) fn corner_origin(
    area: Bounds<Pixels>,
    size: Size<Pixels>,
    margin: Pixels,
    corner: Corner,
) -> Point<Pixels> {
    let x = match corner {
        Corner::BottomLeft | Corner::TopLeft => area.left() + margin,
        Corner::BottomRight | Corner::TopRight => area.right() - size.width - margin,
    };
    let y = match corner {
        Corner::TopLeft | Corner::TopRight => area.top() + margin,
        Corner::BottomLeft | Corner::BottomRight => area.bottom() - size.height - margin,
    };
    let x = x
        .max(area.left())
        .min((area.right() - size.width).max(area.left()));
    let y = y
        .max(area.top())
        .min((area.bottom() - size.height).max(area.top()));
    point(x, y)
}

/// The card's bounds inside the main window's `area`, clamped to fit and anchored in
/// `corner` with [`MARGIN`] around it. All values are logical pixels.
pub(super) fn card_bounds(
    area: Bounds<Pixels>,
    card: Size<Pixels>,
    corner: Corner,
) -> Bounds<Pixels> {
    let max_width = (area.size.width - px(2. * MARGIN))
        .max(px(160.))
        .min(area.size.width.max(px(1.)));
    let width = card.width.min(max_width);
    let height = card
        .height
        .min((area.size.height - px(2. * MARGIN)).max(px(1.)));
    let bounds_size = size(width, height);
    Bounds::new(
        corner_origin(area, bounds_size, px(MARGIN), corner),
        bounds_size,
    )
}

impl Shell {
    pub(super) fn show_toast(&mut self, note: Note, cx: &mut Context<Self>) {
        if !self.interactive {
            return;
        }
        if let Toast::Open { view, corner, .. } = &mut self.toast {
            view.update(cx, |view, cx| view.set_payload(note.payload, cx));
            *corner = note.corner;
        } else {
            let view = cx.new(|_| ToastView::new(note.payload));
            let _sub = cx.subscribe(&view, |this, _, event: &ToastEvent, cx| {
                this.toast_dismiss = None;
                this.toast.close();
                match event {
                    ToastEvent::Open(room) => {
                        if let Some(room) = room {
                            this.open(room.clone(), cx);
                        }
                    }
                    ToastEvent::Dismiss => {}
                }
                cx.notify();
            });
            self.toast = Toast::Open {
                view,
                corner: note.corner,
                _sub,
            };
        }
        self.toast_dismiss = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_LIFETIME).await;
            let _ = this.update(cx, |shell, cx| {
                shell.toast.close();
                shell.toast_dismiss = None;
                cx.notify();
            });
        }));
        cx.notify();
    }
}

#[cfg(test)]
#[path = "toast_tests.rs"]
mod tests;
