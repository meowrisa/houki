#![cfg_attr(
    all(target_os = "windows", not(debug_assertions), not(test)),
    windows_subsystem = "windows"
)]

//! Houki desktop entry point: live by default, offline with `--demo`, plus `--signin`,
//! `--gallery`, `--bench`, and `--shot`.

mod bench;
mod crash;
mod shot;

use aaacord::{
    frame,
    gallery::Gallery,
    icons,
    live::accounts_path_beside,
    shell::Shell,
    signin::SignInMode,
    store::Store,
    theme::{self, Palette},
};
use aaacord_session::TransportGuard;
#[cfg(target_os = "linux")]
use aaacord_state::settings::MicMode;
use aaacord_state::{Settings, settings::default_settings_path};
use gpui::{App, AppContext as _, Bounds, Entity, Pixels, Size, WindowBounds, px, size};
use std::{path::PathBuf, process::ExitCode, sync::Arc, time::Instant};

const USAGE: &str = "usage: houki [--demo] [--signin] [--gallery] [--bench] \
[--shot <shell|shell-light|compact|appearance|sidebar-filter|gallery|menu|dialog|popover|probe> \
<out.png>] [--light] [--palette NAME] [--size WxH]";

#[derive(Clone, Debug, PartialEq)]
enum Mode {
    Live,
    Demo,
    SignIn,
    Gallery,
    Bench,
    Shot { view: shot::View, out: PathBuf },
}

#[derive(Debug, PartialEq)]
pub struct Looks {
    /// `--light`, `--palette` and `--size` override the settings only when given.
    light: bool,
    palette: Option<Palette>,
    size: Option<Size<Pixels>>,
}

impl Looks {
    fn apply(&self, settings: &mut Settings) {
        settings.light |= self.light;
        if let Some(palette) = self.palette {
            settings.palette = palette;
        }
    }
}

#[derive(Debug, PartialEq)]
struct Args {
    mode: Mode,
    looks: Looks,
}

fn parse(mut args: impl Iterator<Item = String>) -> Result<Args, String> {
    let mut parsed = Args {
        mode: Mode::Live,
        looks: Looks {
            light: false,
            palette: None,
            size: None,
        },
    };
    while let Some(arg) = args.next() {
        let mut value = |name: &str| args.next().ok_or(format!("{name} needs a value"));
        match arg.as_str() {
            "--demo" => parsed.mode = Mode::Demo,
            "--signin" => parsed.mode = Mode::SignIn,
            "--gallery" => parsed.mode = Mode::Gallery,
            "--bench" => parsed.mode = Mode::Bench,
            "--shot" => {
                let view = value("--shot")?;
                let view = shot::View::from_name(&view).ok_or(format!("unknown view {view}"))?;
                let out = value("--shot")?.into();
                parsed.mode = Mode::Shot { view, out };
            }
            "--light" => parsed.looks.light = true,
            "--palette" => {
                let name = value("--palette")?;
                let palette =
                    theme::palette_from_name(&name).ok_or(format!("unknown palette {name}"))?;
                parsed.looks.palette = Some(palette);
            }
            "--size" => {
                let text = value("--size")?;
                let (width, height) = text
                    .split_once('x')
                    .and_then(|(w, h)| Some((w.parse::<u16>().ok()?, h.parse::<u16>().ok()?)))
                    .filter(|(w, h)| *w >= 200 && *h >= 150)
                    .ok_or(format!("bad size {text}"))?;
                parsed.looks.size = Some(size(px(width.into()), px(height.into())));
            }
            other => return Err(format!("unknown argument {other}")),
        }
    }
    Ok(parsed)
}

/// The demo's settings and where to write them back. A file that exists but cannot be read
/// is never overwritten.
fn demo_settings(path: Option<PathBuf>) -> (Settings, Option<PathBuf>) {
    let Some(path) = path else {
        return (Settings::default(), None);
    };
    match Settings::read(&path) {
        Ok(settings) => (settings, Some(path)),
        Err(error) => {
            eprintln!("houki: settings could not be read and will not be saved: {error}");
            (Settings::default(), None)
        }
    }
}

/// The main window's size: `--size`, else the remembered one, no larger than the display.
fn initial_size(looks: &Looks, settings: &Settings, display: Option<Size<Pixels>>) -> Size<Pixels> {
    let remembered = settings.remember_size.then(|| {
        size(
            px(settings.window_width as f32),
            px(settings.window_height as f32),
        )
    });
    let mut wanted = looks
        .size
        .or(remembered)
        .unwrap_or(size(px(1024.), px(754.)));
    if let Some(display) = display {
        wanted.width = wanted.width.min(display.width);
        wanted.height = wanted.height.min(display.height);
    }
    wanted
}

/// Opens the main window (live by default, or strictly offline when `--demo` is passed)
/// and quits when it closes.
fn open_main(looks: Looks, offline_demo: bool, force_signin: bool, cx: &mut App) {
    let (mut settings, path) = demo_settings(default_settings_path());
    looks.apply(&mut settings);
    // Nothing reads global keys on Linux, so push to talk would never open the microphone.
    #[cfg(target_os = "linux")]
    if settings.audio.mode == MicMode::PushToTalk {
        settings.audio.mode = MicMode::VoiceActivity;
    }
    aaacord::init(cx, settings.palette, settings.light);
    let display = cx.primary_display().map(|display| display.bounds().size);
    let bounds = Bounds::centered(None, initial_size(&looks, &settings, display), cx);
    let maximized = settings.remember_size && settings.maximized;
    let mut options = frame::window_options("Houki", bounds, frame::minimum_size());
    if settings.transparent_backgrounds {
        options.window_background = gpui::WindowBackgroundAppearance::Transparent;
    }
    if maximized {
        options.window_bounds = Some(WindowBounds::Maximized(bounds));
    }
    let (store, has_saved, auto_slot) = if offline_demo {
        (cx.new(|_| Store::demo(settings, path)), false, None)
    } else {
        let accounts_path = path
            .as_deref()
            .filter(|_| cfg!(windows))
            .map(accounts_path_beside);
        let saved = accounts_path
            .as_deref()
            .and_then(|p| aaacord_net::accounts::AccountStore::new(p).load().ok())
            .unwrap_or_default();
        let has_saved = saved.iter().any(|a| !a.session_key.is_empty());
        let auto_slot = if settings.connect_on_startup {
            saved
                .iter()
                .find(|a| {
                    !settings.last_account_id.is_empty()
                        && a.id == settings.last_account_id
                        && !a.session_key.is_empty()
                })
                .or_else(|| saved.iter().find(|a| !a.session_key.is_empty()))
                .cloned()
        } else {
            None
        };
        let store = cx.new(|_| {
            Store::live_interactive(
                settings,
                path,
                Arc::new(TransportGuard::live()),
                accounts_path,
            )
        });
        (store, has_saved, auto_slot)
    };
    let saved = store.clone();
    cx.on_app_quit(move |cx| {
        // A failed write at exit has nowhere to be reported; the previous file stays.
        let _ = saved.update(cx, |store, _| store.save_now());
        async {}
    })
    .detach();
    cx.open_window(options, move |window, cx| {
        let shell: Entity<Shell> = cx.new(|cx| {
            let mut shell = Shell::new(store.clone(), window, cx);
            shell.set_interactive(window, cx);
            if !offline_demo {
                if force_signin || !has_saved {
                    shell.open_signin(SignInMode::Startup, window, cx);
                } else if let Some(slot) = auto_slot {
                    store.update(cx, |s, cx| {
                        let _ = s.live_connect(slot.session_key, slot.name, Some(slot.id), cx);
                    });
                } else {
                    shell.tell("Offline · Open Accounts to connect a saved account.", cx);
                }
            }
            shell
        });
        let weak = shell.downgrade();
        window.on_window_should_close(cx, move |window, cx| {
            let hide = weak
                .update(cx, |shell, cx| {
                    if shell.should_hide_on_close(cx) {
                        shell.close(window, cx);
                        frame::hide_window(window);
                        true
                    } else {
                        shell.release_tray();
                        shell.close(window, cx);
                        false
                    }
                })
                .unwrap_or(false);
            !hide
        });
        let main = window.window_handle().window_id();
        // Preferences does not keep the client running on its own.
        cx.on_window_closed(move |cx, closed| {
            if closed == main {
                cx.quit();
            }
        })
        .detach();
        cx.new(|cx| Shell::root(shell, window, cx))
    })
    .detach();
}

fn open_gallery(looks: Looks, cx: &mut App) {
    aaacord::init(cx, looks.palette.unwrap_or_default(), looks.light);
    let wanted = looks.size.unwrap_or(size(px(1024.), px(754.)));
    let options = frame::window_options(
        "Houki widgets",
        Bounds::centered(None, wanted, cx),
        frame::minimum_size(),
    );
    cx.on_window_closed(|cx, _| {
        if cx.windows().is_empty() {
            cx.quit();
        }
    })
    .detach();
    cx.open_window(options, move |window, cx| {
        let view = cx.new(|cx| Gallery::new(window, cx));
        cx.new(|cx| gpui_component::Root::new(view, window, cx))
    })
    .detach();
}

fn main() -> ExitCode {
    let start = Instant::now();
    if let Some(settings) = default_settings_path() {
        crash::install(settings.with_file_name("crash.log"));
    }
    let args = match parse(std::env::args().skip(1)) {
        Ok(args) => args,
        Err(problem) => {
            eprintln!("{problem}\n{USAGE}");
            return ExitCode::from(2);
        }
    };
    let status = shot::Status::default();
    let report = status.clone();
    let application = if cfg!(target_os = "linux") && args.mode == Mode::Bench {
        gpui_platform::headless()
    } else {
        gpui_platform::application()
    };
    application
        .with_assets(icons::Assets)
        .run(move |cx: &mut App| {
            let entered = start.elapsed();
            match args.mode {
                Mode::Live => open_main(args.looks, false, false, cx),
                Mode::Demo => open_main(args.looks, true, false, cx),
                Mode::SignIn => open_main(args.looks, false, true, cx),
                Mode::Gallery => open_gallery(args.looks, cx),
                Mode::Bench => bench::run(start, entered, args.looks, report, cx),
                Mode::Shot { view, out } => shot::run(view, out, args.looks, report, cx),
            }
        });
    status.code()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(line: &str) -> Result<Args, String> {
        parse(line.split_whitespace().map(str::to_string))
    }

    #[test]
    fn flags_parse_in_any_order() {
        assert_eq!(run("").unwrap().mode, Mode::Live);
        assert_eq!(run("--demo").unwrap().mode, Mode::Demo);
        assert_eq!(run("--signin").unwrap().mode, Mode::SignIn);
        let args = run("--light --shot shell out.png --palette catppuccin --size 800x600").unwrap();
        assert!(args.looks.light);
        assert_eq!(args.looks.palette, Some(Palette::Catppuccin));
        assert_eq!(args.looks.size, Some(size(px(800.), px(600.))));
        assert!(matches!(
            args.mode,
            Mode::Shot {
                view: shot::View::Shell,
                ..
            }
        ));
    }

    #[test]
    fn bad_flags_are_refused() {
        for line in [
            "--shot",
            "--shot nothing x.png",
            "--size 10x10",
            "--palette mud",
            "--x",
        ] {
            assert!(run(line).is_err(), "{line}");
        }
    }

    #[test]
    fn flags_override_only_what_they_name() {
        let mut settings = Settings {
            palette: Palette::Nord,
            light: true,
            ..Settings::default()
        };
        run("").unwrap().looks.apply(&mut settings);
        assert_eq!((settings.palette, settings.light), (Palette::Nord, true));
    }

    #[test]
    fn the_window_takes_the_remembered_size_within_the_display() {
        let mut settings = Settings {
            window_width: 1400,
            window_height: 900,
            ..Settings::default()
        };
        let looks = run("").unwrap().looks;
        let display = Some(size(px(1280.), px(1024.)));
        assert_eq!(
            initial_size(&looks, &settings, display),
            size(px(1280.), px(900.))
        );
        settings.remember_size = false;
        assert_eq!(
            initial_size(&looks, &settings, None),
            size(px(1024.), px(754.))
        );
        let asked = run("--size 700x500").unwrap().looks;
        assert_eq!(
            initial_size(&asked, &settings, display),
            size(px(700.), px(500.))
        );
    }

    #[test]
    fn an_unreadable_settings_file_is_never_written() {
        // A directory where the file should be reads as an error, not as missing.
        let folder = std::env::temp_dir().join(format!("houki-test-{}", std::process::id()));
        std::fs::create_dir_all(&folder).unwrap();
        let (_, path) = demo_settings(Some(folder.clone()));
        assert_eq!(path, None);
        let missing = folder.join("settings.json");
        let (_, path) = demo_settings(Some(missing.clone()));
        assert_eq!(path, Some(missing));
        let _ = std::fs::remove_dir(folder);
    }
}
