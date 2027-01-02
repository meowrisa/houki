//! The themed title bar and window border.
//! The caption buttons and drag region are native hit-test areas, so Windows provides Snap
//! Layouts, double-click maximise, Aero shake, Alt+Space and the system menu itself.

use crate::{
    icons::{glyph, symbol},
    theme::theme,
    ui::tooltip,
};
use gpui::{
    AnyElement, App, Bounds, DisplayId, FocusHandle, FontWeight, ImageSource,
    InteractiveElement as _, IntoElement, KeyBinding, ParentElement as _, Pixels, RenderImage,
    RenderOnce, Role, SharedString, Size, StatefulInteractiveElement as _, Styled as _,
    TitlebarOptions, Window, WindowBounds, WindowControlArea, WindowOptions, actions, div, img,
    prelude::FluentBuilder as _, px, rgb, size,
};
use std::sync::Arc;

#[cfg(target_os = "linux")]
use crate::platform::linux::window as linux;

actions!(frame, [ToggleFullscreen, LeaveFullscreen]);

const CONTEXT: &str = "Frame";

/// Binds F11 and Escape. Call once at startup.
pub fn init(cx: &mut App) {
    cx.bind_keys([
        KeyBinding::new("f11", ToggleFullscreen, Some(CONTEXT)),
        KeyBinding::new("escape", LeaveFullscreen, Some(CONTEXT)),
    ]);
}

/// Options for a window that draws its own caption.
pub fn window_options(
    title: impl Into<SharedString>,
    bounds: Bounds<Pixels>,
    minimum: Size<Pixels>,
) -> WindowOptions {
    WindowOptions {
        window_bounds: Some(WindowBounds::Windowed(bounds)),
        window_min_size: Some(minimum),
        titlebar: Some(TitlebarOptions {
            title: Some(title.into()),
            appears_transparent: true,
            traffic_light_position: None,
        }),
        app_id: Some("houki".into()),
        ..Default::default()
    }
}

/// The height of the title bar of a window.
pub const CAPTION: f32 = 30.;

/// The smallest allowed main window size.
pub fn minimum_size() -> Size<Pixels> {
    size(px(640.), px(420.))
}

/// Maximises or restores. `zoom_window` only ever maximises on Windows.
pub fn toggle_maximize(window: &mut Window) {
    #[cfg(windows)]
    if window.is_maximized() {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{SW_RESTORE, ShowWindowAsync},
        };
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            // SAFETY: the handle belongs to this live window.
            let _ = unsafe { ShowWindowAsync(HWND(handle.hwnd.get() as _), SW_RESTORE) };
        }
        return;
    }
    window.zoom_window();
}

/// Wayland lets a window neither stay on top nor leave the screen and come back.
pub fn is_wayland(cx: &App) -> bool {
    cx.compositor_name() == "Wayland"
}

/// Whether a taskbar entry can be flashed. GNOME on Wayland would answer with a second
/// notification instead.
pub fn can_flash(cx: &App) -> bool {
    #[cfg(target_os = "linux")]
    return !(is_wayland(cx) && linux::on_gnome());
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cx;
        true
    }
}

/// Whether the window can be put out of sight and had back: not on a Wayland compositor
/// that cannot minimize, or one that offers no way to restore.
pub fn can_hide(window: &Window) -> bool {
    #[cfg(target_os = "linux")]
    return linux::can_hide(window);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
        true
    }
}

/// Whether [`hide_window`] took the window off the screen altogether.
pub fn is_hidden(window: &Window) -> bool {
    #[cfg(target_os = "linux")]
    return linux::is_hidden(window);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
        false
    }
}

/// Asks `guard` before the window closes; `false` keeps it open.
pub fn on_should_close(
    window: &mut Window,
    cx: &mut App,
    guard: impl Fn(&mut Window, &mut App) -> bool + 'static,
) {
    let guard = std::rc::Rc::new(guard);
    #[cfg(target_os = "linux")]
    linux::guard_close(window, cx, guard.clone());
    window.on_window_should_close(cx, move |window, cx| guard(window, cx));
}

/// Keeps the window above others, or stops doing so.
pub fn set_topmost(window: &Window, topmost: bool) {
    #[cfg(windows)]
    {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::{
            Foundation::HWND,
            UI::WindowsAndMessaging::{
                HWND_NOTOPMOST, HWND_TOPMOST, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOMOVE,
                SWP_NOSIZE, SetWindowPos,
            },
        };
        if let Ok(handle) = HasWindowHandle::window_handle(window)
            && let RawWindowHandle::Win32(handle) = handle.as_raw()
        {
            let above = if topmost {
                HWND_TOPMOST
            } else {
                HWND_NOTOPMOST
            };
            // SAFETY: the handle belongs to this live window.
            let _ = unsafe {
                SetWindowPos(
                    HWND(handle.hwnd.get() as _),
                    Some(above),
                    0,
                    0,
                    0,
                    0,
                    SWP_NOMOVE | SWP_NOSIZE | SWP_NOACTIVATE | SWP_ASYNCWINDOWPOS,
                )
            };
        }
    }
    #[cfg(target_os = "linux")]
    linux::set_topmost(window, topmost);
}

#[cfg(windows)]
fn hwnd(window: &Window) -> Option<windows::Win32::Foundation::HWND> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows::Win32::Foundation::HWND;
    let handle = HasWindowHandle::window_handle(window).ok()?;
    match handle.as_raw() {
        RawWindowHandle::Win32(handle) => Some(HWND(handle.hwnd.get() as _)),
        _ => None,
    }
}

/// Hides the window asynchronously (for minimize/close-to-tray).
pub fn hide_window(window: &Window) {
    #[cfg(windows)]
    if let Some(handle) = hwnd(window) {
        use windows::Win32::UI::WindowsAndMessaging::{SW_HIDE, ShowWindowAsync};
        // SAFETY: the handle belongs to this live window.
        let _ = unsafe { ShowWindowAsync(handle, SW_HIDE) };
    }
    #[cfg(target_os = "linux")]
    linux::hide(window);
}

/// What has to be done to a window before it can be brought forward.
#[cfg(any(windows, test))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Reveal {
    Maximize,
    Restore,
    /// Shown at the size it has, maximized or full screen.
    Show,
}

/// A window on the screen is left as it is: restoring it would unsnap it, or shrink one
/// that went full screen from maximized.
#[cfg(any(windows, test))]
fn reveal(minimized: bool, visible: bool, was_maximized: bool) -> Option<Reveal> {
    match (minimized, visible) {
        (true, _) if was_maximized => Some(Reveal::Maximize),
        (true, _) => Some(Reveal::Restore),
        (false, false) => Some(Reveal::Show),
        (false, true) => None,
    }
}

/// Restores a hidden or minimized window and brings it to the foreground.
pub fn show_and_activate(window: &Window, was_maximized: bool) {
    #[cfg(windows)]
    if let Some(handle) = hwnd(window) {
        use windows::Win32::UI::WindowsAndMessaging::{
            IsIconic, IsWindowVisible, SW_RESTORE, SW_SHOW, SW_SHOWMAXIMIZED, SetForegroundWindow,
            ShowWindowAsync,
        };
        // SAFETY: the handle belongs to this live window.
        unsafe {
            let minimized = IsIconic(handle).as_bool();
            let visible = IsWindowVisible(handle).as_bool();
            if let Some(reveal) = reveal(minimized, visible, was_maximized) {
                let command = match reveal {
                    Reveal::Maximize => SW_SHOWMAXIMIZED,
                    Reveal::Restore => SW_RESTORE,
                    Reveal::Show => SW_SHOW,
                };
                let _ = ShowWindowAsync(handle, command);
            }
            let _ = SetForegroundWindow(handle);
        }
    }
    // The window's own state says whether it was maximised.
    #[cfg(target_os = "linux")]
    {
        let _ = was_maximized;
        linux::show(window);
    }
}

/// Whether the window is currently minimized to the taskbar.
pub fn is_minimized(window: &Window) -> bool {
    #[cfg(windows)]
    if let Some(handle) = hwnd(window) {
        use windows::Win32::UI::WindowsAndMessaging::IsIconic;
        // SAFETY: the handle belongs to this live window.
        return unsafe { IsIconic(handle).as_bool() };
    }
    #[cfg(target_os = "linux")]
    return linux::is_minimized(window);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = window;
        false
    }
}

/// The monitor a popup beside `main` goes on, where the platform tells: the part windows
/// may use in screen pixels, its scale, and GPUI's id for it. `None` without a real window.
pub fn popup_monitor(main: &Window) -> Option<(Bounds<Pixels>, f32, Option<DisplayId>)> {
    #[cfg(windows)]
    {
        use windows::Win32::{
            Graphics::Gdi::{
                GetMonitorInfoW, MONITOR_DEFAULTTOPRIMARY, MONITORINFO, MonitorFromWindow,
            },
            UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI},
        };
        let handle = hwnd(main)?;
        // MonitorFromWindow uses the pre-minimize bounds for a minimized window.
        // SAFETY: the handle belongs to this live window.
        let monitor = unsafe { MonitorFromWindow(handle, MONITOR_DEFAULTTOPRIMARY) };
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let (mut dpi, mut other) = (0, 0);
        // SAFETY: both are given room of the size they ask for.
        unsafe {
            GetMonitorInfoW(monitor, &mut info).ok().ok()?;
            GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &mut dpi, &mut other).ok()?;
        }
        let work = info.rcWork;
        let area = Bounds::new(
            gpui::point(px(work.left as f32), px(work.top as f32)),
            size(
                px((work.right - work.left) as f32),
                px((work.bottom - work.top) as f32),
            ),
        );
        // GPUI names a display by its monitor handle.
        let id = DisplayId::new(monitor.0 as u64);
        Some((area, dpi as f32 / 96., Some(id)))
    }
    // GPUI's X11 display is every monitor at once, and knows of no panel.
    #[cfg(target_os = "linux")]
    return linux::usable_area(main).map(|area| (area, main.scale_factor(), None));
    #[cfg(not(any(windows, target_os = "linux")))]
    {
        let _ = main;
        None
    }
}

/// Whether a popup can be put in a corner of the screen. A Wayland compositor without the
/// layer shell places windows itself.
pub fn can_place_popups(cx: &App) -> bool {
    #[cfg(target_os = "linux")]
    return !is_wayland(cx) || crate::platform::linux::toplevels::layer_shell();
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cx;
        true
    }
}

/// Moves a popup just made to `bounds`, in screen pixels. GPUI is a little off on X11, and
/// Windows rescales a window moved to a monitor with another DPI than the one it was made on.
pub fn pin(window: &Window, bounds: Bounds<Pixels>, cx: &App) {
    let whole = |side: Pixels| f32::from(side).round() as i32;
    let (x, y) = (whole(bounds.origin.x), whole(bounds.origin.y));
    #[cfg(windows)]
    if let Some(handle) = hwnd(window) {
        use windows::Win32::{
            Foundation::RECT,
            UI::WindowsAndMessaging::{GetWindowRect, SWP_NOACTIVATE, SWP_NOZORDER, SetWindowPos},
        };
        let (width, height) = (whole(bounds.size.width), whole(bounds.size.height));
        // Once GPUI is done: the move calls back into it.
        cx.foreground_executor()
            .spawn(async move {
                let wanted = RECT {
                    left: x,
                    top: y,
                    right: x + width,
                    bottom: y + height,
                };
                // A move that changes the DPI is answered with a rescale; the next holds.
                for _ in 0..2 {
                    let flags = SWP_NOACTIVATE | SWP_NOZORDER;
                    let mut now = RECT::default();
                    // SAFETY: a window that is gone by now is refused.
                    let held = unsafe {
                        SetWindowPos(handle, None, x, y, width, height, flags).is_ok()
                            && GetWindowRect(handle, &mut now).is_ok()
                    };
                    if !held || now == wanted {
                        break;
                    }
                }
            })
            .detach();
    }
    #[cfg(target_os = "linux")]
    linux::move_to(window, x, y);
    let _ = (x, y, window, cx);
}

/// Flashes the window's taskbar button `count` times.
pub fn flash_taskbar(window: &Window, count: u32) {
    #[cfg(windows)]
    if count > 0
        && let Some(handle) = hwnd(window)
    {
        use windows::Win32::UI::WindowsAndMessaging::{FLASHW_TRAY, FLASHWINFO, FlashWindowEx};
        let info = FLASHWINFO {
            cbSize: std::mem::size_of::<FLASHWINFO>() as u32,
            hwnd: handle,
            dwFlags: FLASHW_TRAY,
            uCount: count,
            dwTimeout: 0,
        };
        // SAFETY: `info` is valid and `hwnd` belongs to this live window.
        let _ = unsafe { FlashWindowEx(&info) };
    }
    #[cfg(target_os = "linux")]
    if count > 0 {
        linux::flash(window);
    }
}

/// A window's content under the caption. `focus` should be focused when the window opens so
/// the frame's keys work before anything else has been clicked.
#[derive(IntoElement)]
pub struct Frame {
    title: SharedString,
    icon: Option<Arc<RenderImage>>,
    transparent: bool,
    compact: bool,
    focus: FocusHandle,
    active: Option<bool>,
    content: AnyElement,
}

impl Frame {
    pub fn new(
        title: impl Into<SharedString>,
        focus: &FocusHandle,
        content: impl IntoElement,
    ) -> Self {
        Self {
            title: title.into(),
            icon: None,
            transparent: false,
            compact: false,
            focus: focus.clone(),
            active: None,
            content: content.into_any_element(),
        }
    }

    pub(crate) fn transparent(mut self, transparent: bool) -> Self {
        self.transparent = transparent;
        self
    }

    pub fn icon(mut self, icon: Option<Arc<RenderImage>>) -> Self {
        self.icon = icon;
        self
    }

    /// Overrides whether the title is drawn as focused; screenshots have no focus.
    pub fn active(mut self, active: bool) -> Self {
        self.active = Some(active);
        self
    }

    /// The 24 px caption used by popouts and compact mode.
    pub fn compact(mut self, compact: bool) -> Self {
        self.compact = compact;
        self
    }
}

/// Our own close button, which the platform does not hear of.
fn close_window(window: &mut Window, cx: &mut App) {
    #[cfg(target_os = "linux")]
    linux::close(window, cx);
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cx;
        window.remove_window();
    }
}

#[derive(Clone, Copy)]
enum Caption {
    Minimize,
    Maximize,
    Close,
}

fn caption_button(kind: Caption, compact: bool, maximized: bool, cx: &App) -> impl IntoElement {
    let c = theme(cx).colors;
    let (id, name, tip, code, area) = match kind {
        Caption::Minimize => (
            "caption-minimize",
            "Minimize window",
            "Minimize",
            glyph::CAPTION_MINIMIZE,
            WindowControlArea::Min,
        ),
        Caption::Maximize if maximized => (
            "caption-maximize",
            "Restore window",
            "Restore",
            glyph::CAPTION_RESTORE,
            WindowControlArea::Max,
        ),
        Caption::Maximize => (
            "caption-maximize",
            "Maximize window",
            "Maximize",
            glyph::CAPTION_MAXIMIZE,
            WindowControlArea::Max,
        ),
        Caption::Close => (
            "caption-close",
            "Close window",
            "Close",
            glyph::CAPTION_CLOSE,
            WindowControlArea::Close,
        ),
    };
    let close = matches!(kind, Caption::Close);
    let width = if close && compact { px(32.) } else { px(42.) };
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(name)
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .w(width)
        .h_full()
        .occlude()
        .window_control_area(area)
        .when(cfg!(target_os = "linux"), |this| {
            this.on_click(move |_, window, cx| match kind {
                Caption::Minimize => window.minimize_window(),
                Caption::Maximize => toggle_maximize(window),
                Caption::Close => close_window(window, cx),
            })
        })
        .map(|this| {
            if close {
                this.hover(|style| style.bg(rgb(0xC42B1C)).text_color(gpui::white()))
                    .active(|style| style.bg(rgb(0xA02010)).text_color(gpui::white()))
            } else {
                this.hover(move |style| style.bg(c.hover))
                    .active(move |style| style.bg(c.selection))
            }
        })
        .tooltip(tooltip(tip))
        // Pointer clicks are handled by Windows; this serves assistive technology.
        .on_a11y_action(
            gpui::AccessibleAction::Click,
            move |_, window, _| match kind {
                Caption::Minimize => window.minimize_window(),
                Caption::Maximize => toggle_maximize(window),
                Caption::Close => window.remove_window(),
            },
        )
        .child(symbol(code, px(10.), cx))
}

impl RenderOnce for Frame {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let theme = theme(cx);
        let c = theme.colors;
        let font = theme.fonts.ui.clone();
        let ui_text = theme.metrics.ui_text;
        let line = theme.metrics.line_height(ui_text);
        let fullscreen = window.is_fullscreen();
        let maximized = window.is_maximized();
        let title_color = if self.active.unwrap_or_else(|| window.is_window_active()) {
            c.ink
        } else {
            c.faint
        };
        let title_size = if self.compact { px(11.) } else { px(12.) };

        // Let the window manager own the frame when available. Compositors
        // without server decorations need explicit pointer handlers.
        #[cfg(target_os = "linux")]
        let custom = matches!(
            window.window_decorations(),
            gpui::Decorations::Client { .. }
        );
        #[cfg(not(target_os = "linux"))]
        let custom = true;
        let caption_bg = if self.transparent {
            theme.surface(c.base)
        } else {
            c.base
        };
        let caption = (custom && !fullscreen).then(|| {
            div()
                .flex()
                .flex_none()
                .h(px(if self.compact { 24. } else { CAPTION }))
                .bg(caption_bg)
                .border_b_1()
                .border_color(c.line)
                .child(
                    div()
                        .id("caption-drag")
                        .flex()
                        .flex_1()
                        .min_w_0()
                        .items_center()
                        .window_control_area(WindowControlArea::Drag)
                        .when(cfg!(target_os = "linux"), |this| {
                            this.on_mouse_down(gpui::MouseButton::Left, |event, window, _| {
                                if event.click_count == 2 {
                                    toggle_maximize(window);
                                } else {
                                    window.start_window_move();
                                }
                            })
                        })
                        .child(
                            div()
                                .flex_none()
                                .ml(px(9.))
                                .mr(px(7.))
                                .size(px(16.))
                                .when_some(self.icon.clone(), |this, icon| {
                                    this.child(img(ImageSource::Render(icon)).size(px(16.)))
                                }),
                        )
                        .child(
                            div()
                                .min_w_0()
                                .mr(px(8.))
                                .truncate()
                                .text_size(title_size)
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(title_color)
                                .child(self.title.clone()),
                        ),
                )
                .child(caption_button(
                    Caption::Minimize,
                    self.compact,
                    maximized,
                    cx,
                ))
                .child(caption_button(
                    Caption::Maximize,
                    self.compact,
                    maximized,
                    cx,
                ))
                .child(caption_button(Caption::Close, self.compact, maximized, cx))
        });

        div()
            .id("frame")
            .role(Role::Window)
            .aria_label(self.title.clone())
            .key_context(CONTEXT)
            .track_focus(&self.focus)
            .on_action(|_: &ToggleFullscreen, window, _| window.toggle_fullscreen())
            .on_action(|_: &LeaveFullscreen, window, cx| {
                if window.is_fullscreen() {
                    window.toggle_fullscreen();
                } else {
                    cx.propagate();
                }
            })
            .size_full()
            .flex()
            .flex_col()
            .when(!self.transparent, |frame| frame.bg(c.panel))
            .font_family(font)
            .text_size(ui_text)
            .line_height(line)
            .text_color(c.ink)
            .when(!fullscreen && !maximized, |this| {
                this.border_1().border_color(c.line)
            })
            .children(caption)
            .child(div().flex_1().min_h_0().child(self.content))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{Context, Render, TestAppContext};

    struct Host(FocusHandle);

    impl Render for Host {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            Frame::new("test", &self.0, div())
        }
    }

    #[test]
    fn only_a_window_out_of_sight_is_shown_before_it_is_raised() {
        // On the screen: normal, maximized, snapped or full screen.
        for was_maximized in [false, true] {
            assert_eq!(reveal(false, true, was_maximized), None);
            // Hidden to the tray, it keeps its size.
            assert_eq!(reveal(false, false, was_maximized), Some(Reveal::Show));
        }
        // Minimized, whether or not it was then hidden to the tray.
        for visible in [false, true] {
            assert_eq!(reveal(true, visible, true), Some(Reveal::Maximize));
            assert_eq!(reveal(true, visible, false), Some(Reveal::Restore));
        }
    }

    #[gpui::test]
    fn f11_enters_full_screen_and_escape_leaves_it(cx: &mut TestAppContext) {
        cx.update(|cx| {
            gpui_component::init(cx);
            crate::theme::install(cx, Default::default(), false);
            init(cx);
        });
        let (_, cx) = cx.add_window_view(|window, cx| {
            let focus = cx.focus_handle();
            window.focus(&focus, cx);
            Host(focus)
        });
        let mut press = |key: &'static str| {
            cx.update(|window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_keystroke(gpui::Keystroke::parse(key).expect("a key"), cx);
            });
            cx.run_until_parked();
            cx.update(|window, _| window.is_fullscreen())
        };
        assert!(press("f11"));
        assert!(!press("escape"));
        assert!(press("f11"));
        assert!(!press("f11"));
    }
}
