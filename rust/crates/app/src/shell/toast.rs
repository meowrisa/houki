//! The in-app popup's window: a card in a corner of the screen that never takes focus. On
//! Wayland that takes the layer shell, and without it the system's notification stands in.

use super::{
    Shell,
    alerts::{AlertPayload, TOAST_LIFETIME, ToastEvent, ToastView},
};
use crate::{frame, theme::theme};
use aaacord_state::settings::Corner;
use gpui::{
    AnyWindowHandle, App, AppContext as _, Bounds, Context, DisplayId, Pixels, Point, Size,
    WeakEntity, Window, WindowBounds, WindowHandle, WindowId, WindowKind, WindowOptions, point, px,
};

/// The gap between the card and the edges of the usable screen.
const MARGIN: f32 = 14.;

/// An alert on its way to a popup.
pub(super) struct Note {
    pub payload: AlertPayload,
    pub corner: Corner,
    /// The system already showed a notification of it.
    pub notified: bool,
}

#[derive(Default)]
pub(super) enum Toast {
    #[default]
    Closed,
    /// Asked for. `waiting` holds the alert it is made for and any that came meanwhile.
    Opening { serial: u64, waiting: Vec<Note> },
    Open {
        window: AnyWindowHandle,
        view: WeakEntity<ToastView>,
        spot: Spot,
    },
}

impl Toast {
    #[cfg(test)]
    pub(super) fn view(&self) -> Option<gpui::Entity<ToastView>> {
        match self {
            Self::Open { view, .. } => view.upgrade(),
            _ => None,
        }
    }

    pub(super) fn in_window(&self, id: WindowId) -> bool {
        matches!(self, Self::Open { window, .. } if window.window_id() == id)
    }

    pub(super) fn close(&mut self, cx: &mut App) {
        if let Self::Open { window, .. } = std::mem::take(self) {
            remove(window, cx);
        }
    }
}

fn remove<C: gpui::AppContext>(window: AnyWindowHandle, cx: &mut C) {
    let _ = window.update(cx, |_, window, _| window.remove_window());
}

/// The top-left corner of a window of `size` in `corner` of `area`.
fn corner_origin(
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
    point(x.max(area.left()), y.max(area.top()))
}

/// The card's rectangle in the corner of `area`, which is in screen pixels, as is the
/// answer. `size` and the margin are logical.
fn device_bounds(
    area: Bounds<Pixels>,
    scale: f32,
    size: Size<Pixels>,
    corner: Corner,
) -> Bounds<Pixels> {
    let device = |side: Pixels| px((f32::from(side) * scale).round());
    let size = size.map(device);
    Bounds::new(corner_origin(area, size, device(px(MARGIN)), corner), size)
}

/// Where a popup goes. `logical` is what GPUI is told, `exact` where it is then moved to in
/// screen pixels. A Wayland compositor places it by the layer shell and reads only the size.
#[derive(Clone, Copy, PartialEq)]
pub(super) struct Spot {
    corner: Corner,
    logical: Bounds<Pixels>,
    exact: Option<Bounds<Pixels>>,
    display: Option<DisplayId>,
}

/// On the monitor of the main window, else on the primary one.
fn spot(main: &Window, size: Size<Pixels>, corner: Corner, cx: &App) -> Spot {
    let mut spot = Spot {
        corner,
        logical: Bounds::new(Point::default(), size),
        exact: None,
        display: None,
    };
    if cx.compositor_name() == "Wayland" {
        spot.display = main.display(cx).map(|display| display.id());
    } else if let Some((area, scale, display)) = frame::popup_monitor(main) {
        let exact = device_bounds(area, scale, size, corner);
        spot.logical = exact.map(|side| side / scale);
        spot.exact = Some(exact);
        spot.display = display;
    } else if let Some(display) = cx.primary_display() {
        spot.logical.origin = corner_origin(display.visible_bounds(), size, px(MARGIN), corner);
        spot.display = Some(display.id());
    }
    spot
}

/// Two edges hold it in the corner, and the compositor keeps it clear of panels.
#[cfg(target_os = "linux")]
fn layer(corner: Corner) -> WindowKind {
    use gpui::layer_shell::{Anchor, KeyboardInteractivity, Layer, LayerShellOptions};
    let anchor = match corner {
        Corner::BottomRight => Anchor::BOTTOM | Anchor::RIGHT,
        Corner::BottomLeft => Anchor::BOTTOM | Anchor::LEFT,
        Corner::TopRight => Anchor::TOP | Anchor::RIGHT,
        Corner::TopLeft => Anchor::TOP | Anchor::LEFT,
    };
    let margin = px(MARGIN);
    WindowKind::LayerShell(LayerShellOptions {
        namespace: "houki-popup".into(),
        layer: Layer::Overlay,
        anchor,
        margin: Some((margin, margin, margin, margin)),
        keyboard_interactivity: KeyboardInteractivity::None,
        ..Default::default()
    })
}

/// A bare window of the card's size that is never given the focus. `layered` names the
/// corner for a Wayland compositor to anchor it to.
fn window_options(
    bounds: Bounds<Pixels>,
    display: Option<DisplayId>,
    layered: Option<Corner>,
) -> WindowOptions {
    let kind = match layered {
        #[cfg(target_os = "linux")]
        Some(corner) => layer(corner),
        _ => WindowKind::PopUp,
    };
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        titlebar: None,
        focus: false,
        show: true,
        kind,
        is_movable: false,
        is_resizable: false,
        is_minimizable: false,
        display_id: display,
        app_id: Some("houki".into()),
        ..Default::default()
    }
}

/// The alerts of a popup that could not be made which the system has not shown.
fn unsent(waiting: Vec<Note>) -> impl Iterator<Item = AlertPayload> {
    waiting
        .into_iter()
        .filter(|note| !note.notified)
        .map(|note| note.payload)
}

impl Shell {
    pub(super) fn show_toast(&mut self, note: Note, cx: &mut Context<Self>) {
        if !self.interactive {
            return;
        }
        if !frame::can_place_popups(cx) {
            self.notify_instead(vec![note], cx);
            return;
        }
        self.in_main(cx, move |shell, main, cx| {
            if let Toast::Opening { waiting, .. } = &mut shell.toast {
                waiting.push(note);
                return;
            }
            // The main window may have moved to another monitor since the last alert.
            let wanted = spot(main, ToastView::size(theme(cx)), note.corner, cx);
            if let Toast::Open { view, spot, .. } = &shell.toast
                && *spot == wanted
                && let Some(view) = view.upgrade()
            {
                view.update(cx, |view, cx| view.set_payload(note.payload, cx));
            } else {
                shell.open_toast(note, wanted, cx);
            }
        });
        self.toast_dismiss = Some(cx.spawn(async move |this, cx| {
            cx.background_executor().timer(TOAST_LIFETIME).await;
            let _ = this.update(cx, |shell, cx| {
                shell.toast.close(cx);
                shell.toast_dismiss = None;
            });
        }));
    }

    fn open_toast(&mut self, note: Note, spot: Spot, cx: &mut Context<Self>) {
        self.toast.close(cx);
        let serial = self.voice.next();
        let payload = note.payload.clone();
        self.toast = Toast::Opening {
            serial,
            waiting: vec![note],
        };
        let layered = (cx.compositor_name() == "Wayland").then_some(spot.corner);
        let options = window_options(spot.logical, spot.display, layered);
        let opened = cx.open_window(options, move |window, cx| {
            if let Some(exact) = spot.exact {
                frame::pin(window, exact, cx);
            }
            cx.new(|_| ToastView::new(payload))
        });
        cx.spawn(async move |shell, cx| {
            let opened = opened.await;
            let window = opened.as_ref().ok().copied();
            let told = shell.update(cx, |shell, cx| {
                shell.toast_opened(serial, spot, opened.ok(), cx);
            });
            if told.is_err()
                && let Some(window) = window
            {
                remove(window.into(), cx);
            }
        })
        .detach();
    }

    fn toast_opened(
        &mut self,
        serial: u64,
        spot: Spot,
        opened: Option<WindowHandle<ToastView>>,
        cx: &mut Context<Self>,
    ) {
        let mut waiting = match &mut self.toast {
            Toast::Opening {
                serial: wanted,
                waiting,
            } if *wanted == serial => std::mem::take(waiting),
            // Given up on while it was being made.
            _ => {
                if let Some(window) = opened {
                    remove(window.into(), cx);
                }
                return;
            }
        };
        let Some((window, view)) =
            opened.and_then(|window| Some((window.into(), window.entity(cx).ok()?)))
        else {
            self.toast = Toast::Closed;
            self.toast_dismiss = None;
            self.notify_instead(waiting, cx);
            return;
        };
        cx.subscribe(&view, |this, _, event: &ToastEvent, cx| {
            this.toast_dismiss = None;
            this.toast.close(cx);
            if let ToastEvent::Open(Some(room)) = event {
                this.open(room.clone(), cx);
                this.show_main(cx);
            }
        })
        .detach();
        self.voice.adopt(window);
        self.toast = Toast::Open {
            window,
            view: view.downgrade(),
            spot,
        };
        // The window shows the first of them.
        if waiting.len() > 1
            && let Some(latest) = waiting.pop()
        {
            self.show_toast(latest, cx);
        }
    }

    fn notify_instead(&mut self, waiting: Vec<Note>, cx: &mut Context<Self>) {
        // A balloon shows only from the tray icon, which may be off.
        #[cfg(windows)]
        if let Some(note) = waiting.last() {
            let line = format!("{}: {}", note.payload.title, note.payload.balloon_text);
            self.tell(line, cx);
        }
        for payload in unsent(waiting) {
            self.notify_system(payload.title, payload.balloon_text, payload.room_id, cx);
        }
    }
}

#[cfg(test)]
#[path = "toast_tests.rs"]
mod tests;
