//! `--shot`: draws one view in a window that is never shown, saves it and exits.

use crate::Looks;
use gpui::App;
use std::{
    path::PathBuf,
    process::ExitCode,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum View {
    /// The main window in the default dark palette.
    Shell,
    /// The main window in Catppuccin Latte.
    ShellLight,
    /// A small compact window.
    Compact,
    /// The Preferences appearance page.
    Appearance,
    /// The main window with text in the sidebar's filter box.
    SidebarFilter,
    /// Every widget, with keyboard focus on one of them.
    Gallery,
    /// The gallery with a menu and its submenu open.
    Menu,
    Dialog,
    Popover,
    /// The main window, then the native hit-test code of each caption area.
    Probe,
}

impl View {
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "shell" | "chat" => View::Shell,
            "shell-light" => View::ShellLight,
            "compact" => View::Compact,
            "appearance" => View::Appearance,
            "sidebar-filter" => View::SidebarFilter,
            "gallery" => View::Gallery,
            "menu" => View::Menu,
            "dialog" => View::Dialog,
            "popover" => View::Popover,
            "probe" => View::Probe,
            _ => return None,
        })
    }
}

/// Whether the run failed; becomes the exit code.
#[derive(Clone, Default)]
pub struct Status(Arc<AtomicBool>);

impl Status {
    pub fn fail(&self, problem: impl std::fmt::Display) {
        eprintln!("houki: {problem}");
        self.0.store(true, Ordering::SeqCst);
    }

    pub fn code(&self) -> ExitCode {
        if self.0.load(Ordering::SeqCst) {
            ExitCode::FAILURE
        } else {
            ExitCode::SUCCESS
        }
    }
}

#[cfg(not(feature = "shots"))]
pub fn run(_: View, _: PathBuf, _: Looks, status: Status, cx: &mut App) {
    status.fail("this build has no screenshot support; rebuild with --features shots");
    cx.quit();
}

#[cfg(feature = "shots")]
pub use capture::run;

#[cfg(feature = "shots")]
mod capture {
    use super::*;
    use aaacord::{
        frame,
        gallery::Gallery,
        shell::{Preferences, Shell},
        store::Store,
        theme::Palette,
    };
    use aaacord_state::Settings;
    use gpui::{
        AppContext as _, AsyncWindowContext, Entity, Keystroke, Pixels, Render, Size, Window,
        WindowOptions, point, px, size,
    };
    use std::time::Duration;

    #[derive(Clone)]
    enum Shown {
        Gallery(Entity<Gallery>),
        Shell(Entity<Shell>),
        Preferences,
    }

    /// The settings and window size each view is drawn with.
    fn scene(view: View) -> (Settings, Size<Pixels>) {
        let mut settings = Settings::default();
        let mut window = size(px(1024.), px(754.));
        match view {
            View::ShellLight => {
                settings.light = true;
                settings.palette = Palette::Catppuccin;
            }
            View::Compact => {
                settings.light = true;
                settings.palette = Palette::TokyoNight;
                settings.compact = true;
                window = size(px(650.), px(430.));
            }
            View::Appearance => {
                settings.palette = Palette::Catppuccin;
                settings.chat_font = "Consolas".into();
                settings.code_font = "Consolas".into();
                settings.sidebar_font = "Arial".into();
                settings.size = 16;
                settings.sidebar_height = 27;
                settings.compact = true;
                settings.extra_spacing = 6;
                settings.show_member_list = false;
                settings.show_status = false;
                window = size(px(706.), px(532.));
            }
            _ => {}
        }
        (settings, window)
    }

    fn hidden(size: Size<Pixels>) -> WindowOptions {
        WindowOptions {
            show: false,
            focus: false,
            ..frame::window_options(
                "Houki",
                gpui::Bounds::new(point(px(0.), px(0.)), size),
                frame::minimum_size(),
            )
        }
    }

    fn root<V: Render>(
        view: Entity<V>,
        window: &mut Window,
        cx: &mut App,
    ) -> Entity<gpui_component::Root> {
        cx.new(|cx| gpui_component::Root::new(view, window, cx))
    }

    /// A few frames, so lists measure and scrollbars see the previous layout.
    async fn settle(cx: &mut AsyncWindowContext) -> gpui::Result<()> {
        for _ in 0..3 {
            cx.background_executor()
                .timer(Duration::from_millis(60))
                .await;
            cx.update(|window, cx| {
                window.refresh();
                window.draw(cx).clear(cx);
            })?;
        }
        Ok(())
    }

    fn press(keys: &'static str, window: &mut Window, cx: &mut App) {
        for key in keys.split_whitespace() {
            if let Ok(key) = Keystroke::parse(key) {
                window.dispatch_keystroke(key, cx);
                window.draw(cx).clear(cx);
            }
        }
    }

    fn arrange(view: View, shown: &Shown, window: &mut Window, cx: &mut App) {
        match shown {
            Shown::Shell(shell) => {
                if view == View::SidebarFilter {
                    shell.update(cx, |shell, cx| shell.filter("ge", window, cx));
                }
            }
            Shown::Preferences => {}
            Shown::Gallery(gallery) => match view {
                View::Gallery => press("tab tab tab tab tab tab", window, cx),
                View::Menu => {
                    let menu = gallery.read(cx).menu_bar().clone();
                    menu.update(cx, |menu, cx| menu.open(0, true, window, cx));
                    window.draw(cx).clear(cx);
                    press("down down down right", window, cx);
                }
                View::Dialog => gallery.update(cx, |gallery, cx| gallery.open_dialog(window, cx)),
                View::Popover => gallery.update(cx, |gallery, cx| {
                    gallery.open_popover(point(px(120.), px(130.)), cx)
                }),
                _ => {}
            },
        }
    }

    async fn capture(
        view: View,
        shown: Shown,
        out: PathBuf,
        cx: &mut AsyncWindowContext,
    ) -> Result<(), String> {
        let gone = |error: gpui::private::anyhow::Error| error.to_string();
        settle(cx).await.map_err(gone)?;
        cx.update(|window, cx| arrange(view, &shown, window, cx))
            .map_err(gone)?;
        settle(cx).await.map_err(gone)?;
        let image = cx
            .update(|window, _| window.render_to_image())
            .map_err(gone)?
            .map_err(gone)?;
        if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        image.save(&out).map_err(|e| e.to_string())?;
        println!("{} {}x{}", out.display(), image.width(), image.height());
        if view == View::Probe {
            probe(cx).await?;
        }
        Ok(())
    }

    pub fn run(view: View, out: PathBuf, looks: Looks, status: Status, cx: &mut App) {
        let (mut settings, default_size) = scene(view);
        looks.apply(&mut settings);
        let size = looks.size.unwrap_or(default_size);
        aaacord::init(cx, settings.palette, settings.light);
        let report = status.clone();
        let opened = cx.open_window(hidden(size), move |window, cx| {
            window.resize(size);
            let (shown, root) = match view {
                View::Gallery | View::Menu | View::Dialog | View::Popover => {
                    let entity = cx.new(|cx| {
                        let mut gallery = Gallery::new(window, cx);
                        gallery.assume_active(true);
                        gallery
                    });
                    (Shown::Gallery(entity.clone()), root(entity, window, cx))
                }
                View::Appearance => {
                    let store = cx.new(|_| Store::demo(settings, None));
                    let entity = cx.new(|cx| {
                        let mut preferences = Preferences::new(store, window, cx);
                        preferences.assume_active(true);
                        preferences.set_feedback("Preferences applied", cx);
                        preferences
                    });
                    (Shown::Preferences, root(entity, window, cx))
                }
                View::Shell
                | View::ShellLight
                | View::Compact
                | View::SidebarFilter
                | View::Probe => {
                    let store = cx.new(|_| Store::demo(settings, None));
                    let entity = cx.new(|cx| {
                        let mut shell = Shell::new(store, window, cx);
                        shell.assume_active(true);
                        shell
                    });
                    (Shown::Shell(entity.clone()), root(entity, window, cx))
                }
            };
            window
                .spawn(cx, async move |cx| {
                    if let Err(problem) = capture(view, shown, out, cx).await {
                        report.fail(problem);
                    }
                    let _ = cx.update(|_, cx| cx.quit());
                })
                .detach();
            root
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opened.await {
                status.fail(format!("could not open the hidden window: {error:#}"));
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    }

    /// Asks Windows' own hit test what each caption area is, without showing the window.
    /// The questions are sent from another thread, so this one stays free to answer them.
    #[cfg(windows)]
    async fn probe(cx: &mut AsyncWindowContext) -> Result<(), String> {
        use raw_window_handle::{HasWindowHandle, RawWindowHandle};
        use windows::Win32::{
            Foundation::{HWND, LPARAM, POINT, WPARAM},
            Graphics::Gdi::ClientToScreen,
            UI::WindowsAndMessaging::{
                GetClientRect, IsWindowVisible, SendMessageW, WM_NCHITTEST, WM_NCMOUSEMOVE,
            },
        };

        let handle = cx
            .update(|window, _| {
                HasWindowHandle::window_handle(window)
                    .ok()
                    .and_then(|handle| match handle.as_raw() {
                        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get()),
                        _ => None,
                    })
            })
            .map_err(|error| error.to_string())?
            .ok_or("no native window handle")?;

        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let hwnd = HWND(handle as _);
            let mut client = Default::default();
            // SAFETY: the window outlives this thread, which the caller waits for.
            if unsafe { GetClientRect(hwnd, &mut client) }.is_err() {
                return;
            }
            let width = client.right;
            let areas = [
                ("title", 100, 15),
                ("minimize", width - 106, 15),
                ("maximize", width - 64, 15),
                ("close", width - 22, 15),
                ("content", width / 2, client.bottom / 2),
            ];
            let mut lines = vec![format!(
                "client {width}x{} visible={}",
                client.bottom,
                unsafe { IsWindowVisible(hwnd) }.as_bool()
            )];
            for (name, x, y) in areas {
                let mut point = POINT { x, y };
                // SAFETY: as above; these messages only read and hover.
                let code = unsafe {
                    let _ = ClientToScreen(hwnd, &mut point);
                    let at = LPARAM(
                        ((point.y as u16 as u32) << 16 | point.x as u16 as u32) as i32 as isize,
                    );
                    // The first move updates GPUI's pointer position for the hit test.
                    SendMessageW(hwnd, WM_NCMOUSEMOVE, Some(WPARAM(2)), Some(at));
                    SendMessageW(hwnd, WM_NCHITTEST, Some(WPARAM(0)), Some(at)).0
                };
                lines.push(format!("{name} at {x},{y}: hit {code}"));
            }
            let _ = send.send(lines);
        });
        for _ in 0..100 {
            cx.background_executor()
                .timer(Duration::from_millis(20))
                .await;
            if let Ok(lines) = receive.try_recv() {
                for line in lines {
                    println!("{line}");
                }
                return Ok(());
            }
        }
        Err("the hit test did not answer".into())
    }

    #[cfg(not(windows))]
    async fn probe(_: &mut AsyncWindowContext) -> Result<(), String> {
        Err("the hit-test probe is Windows only".into())
    }
}
