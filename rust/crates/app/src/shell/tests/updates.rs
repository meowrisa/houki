//! Update checks and the update bar, against the fake transport.

use super::*;
use crate::updater::InstallKind;
use serde_json::json;
use std::path::Path;
use std::time::Duration;

const IMAGE: &str = "houki-99.0.0-x86_64.AppImage";

fn release() -> FakeHttp {
    FakeHttp::new(|request| {
        // SHA-256 of `IMAGE_BODY`.
        let sums = format!("{}  {IMAGE}", sha256(IMAGE_BODY.as_bytes()));
        let asset = |name: &str| {
            let url = format!("https://github.com/meowrisa/houki/releases/download/v99.0.0/{name}");
            json!({"name": name, "browser_download_url": url})
        };
        if request.url.ends_with("/releases/latest") {
            let assets = [asset(IMAGE), asset("SHA256SUMS.txt")];
            (
                200,
                json!({"tag_name": "v99.0.0", "assets": assets}).to_string(),
            )
        } else if request.url.ends_with("SHA256SUMS.txt") {
            (200, sums)
        } else {
            (200, IMAGE_BODY.to_string())
        }
    })
}

/// Long enough, and with the right first bytes, to pass for an AppImage.
const IMAGE_BODY: &str =
    "\u{7f}ELF-------------------------------------------------------------------------";

fn sha256(data: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(data))
}

fn appimage(path: &Path) -> InstallKind {
    InstallKind::LinuxAppImage {
        appimage_path: path.to_owned(),
    }
}

/// A live shell on the fake transport, installed as `kind`, as the window opens it.
fn started(
    kind: InstallKind,
    settings: Settings,
    path: Option<std::path::PathBuf>,
    cx: &mut TestAppContext,
) -> (
    Entity<Shell>,
    Arc<FakeHttp>,
    Arc<TransportGuard>,
    &mut VisualTestContext,
) {
    init(cx);
    let http = Arc::new(release());
    let (sockets, _) = FakeSockets::pair();
    let guard = Arc::new(TransportGuard::injected(Transports {
        http: http.clone(),
        sockets,
    }));
    let g = guard.clone();
    let store = cx.new(|_| Store::live_with_guard(settings, path, g, None));
    let (shell, cx) = cx.add_window_view(|window, cx| Shell::new(store, window, cx));
    start(&shell, kind, cx);
    (shell, http, guard, cx)
}

fn start(shell: &Entity<Shell>, kind: InstallKind, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        shell.update(cx, |shell, cx| {
            shell.set_updater_for_test(kind);
            shell.start_updates(window, cx);
        });
    });
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_secs(4));
    cx.run_until_parked();
}

fn shown(id: &'static str, cx: &mut VisualTestContext) -> bool {
    cx.run_until_parked();
    cx.update(|window, cx| window.draw(cx).clear(cx));
    cx.debug_bounds(id).is_some()
}

fn click(id: &'static str, cx: &mut VisualTestContext) {
    assert!(shown(id, cx), "{id}");
    let at = cx.debug_bounds(id).expect(id).center();
    cx.simulate_click(at, gpui::Modifiers::none());
    cx.run_until_parked();
}

/// How many buttons the open dialog has.
fn buttons(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> usize {
    shell.read_with(cx, |s, cx| {
        let Some(prompt) = &s.prompt else { return 0 };
        let dialog = prompt.dialog.read(cx);
        (0..)
            .take_while(|i| dialog.button_handle(*i).is_some())
            .count()
    })
}

#[gpui::test]
fn an_automatic_check_shows_the_bar_until_later(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let kind = appimage(&dir.path().join("Houki.AppImage"));
    let (shell, http, guard, cx) = started(kind, Settings::default(), None, cx);
    assert!(shown("update-restart", cx));
    assert_eq!(buttons(&shell, cx), 0, "no dialog unasked");
    click("update-later", cx);
    assert!(!shown("update-later", cx));
    assert_eq!(http.requests().len(), 2);
    assert!(!guard.real_attempted());
}

#[gpui::test]
fn the_setting_off_means_no_check_but_asking_still_offers(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut settings = Settings::default();
    settings.check_for_updates.0 = false;
    let kind = appimage(&dir.path().join("Houki.AppImage"));
    let (shell, http, guard, cx) = started(kind, settings, None, cx);
    assert!(http.requests().is_empty());
    assert!(!shown("update-later", cx));
    run(&shell, Cmd::CheckForUpdates, cx);
    // Later, release notes, update.
    assert_eq!(buttons(&shell, cx), 3);
    assert!(!guard.real_attempted());
}

#[gpui::test]
fn the_offline_demo_never_checks(cx: &mut TestAppContext) {
    let (shell, store, cx) = open(Settings::default(), cx);
    let dir = tempfile::tempdir().unwrap();
    start(&shell, appimage(&dir.path().join("Houki.AppImage")), cx);
    let guard = store.read_with(cx, |s, _| s.guard().clone());
    assert_eq!(guard.refused_attempts(), 0);
    assert!(!guard.real_attempted());
    assert!(!shown("update-later", cx));
    run(&shell, Cmd::CheckForUpdates, cx);
    assert_eq!(buttons(&shell, cx), 1);
    assert_eq!(guard.refused_attempts(), 0);
}

#[gpui::test]
fn nix_has_no_automatic_check_and_no_update_button(cx: &mut TestAppContext) {
    let (shell, http, _, cx) = started(InstallKind::LinuxNix, Settings::default(), None, cx);
    assert!(http.requests().is_empty());
    run(&shell, Cmd::CheckForUpdates, cx);
    // Later and the releases page only.
    assert_eq!(buttons(&shell, cx), 2);
    assert!(!shown("update-restart", cx));
}

#[gpui::test]
fn nix_preferences_have_no_automatic_check_toggle(cx: &mut TestAppContext) {
    init(cx);
    let store = cx.new(|_| Store::demo(Settings::default(), None));
    let (prefs, cx) = cx.add_window_view(|window, cx| Preferences::new(store, window, cx));
    for (kind, toggle) in [
        (InstallKind::LinuxNix, false),
        (InstallKind::LinuxManual, true),
    ] {
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| {
                p.install_kind = kind;
                p.show_page(PreferencesPage::General, window, cx);
                cx.notify();
            });
        });
        assert!(shown("gen-check-updates", cx));
        assert_eq!(shown("gen-auto-updates", cx), toggle);
    }
}

#[gpui::test]
fn an_update_is_not_applied_when_settings_cannot_be_saved(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    let image = dir.path().join("Houki.AppImage");
    std::fs::write(&image, "old").unwrap();
    // A file where the settings folder should be.
    let blocked = dir.path().join("blocked");
    std::fs::write(&blocked, "").unwrap();
    let path = Some(blocked.join("settings.json"));
    let (shell, _, _, cx) = started(appimage(&image), Settings::default(), path, cx);
    click("update-restart", cx);
    assert_eq!(std::fs::read(&image).unwrap(), b"old");
    assert_eq!(buttons(&shell, cx), 1);
    assert!(!shell.read_with(cx, |s, _| s.exiting));
    assert_eq!(
        dir.path().read_dir().unwrap().count(),
        2,
        "the download is removed"
    );
}

#[gpui::test]
fn a_failed_replacement_leaves_the_app_usable(cx: &mut TestAppContext) {
    let dir = tempfile::tempdir().unwrap();
    // Nothing can be renamed over a folder.
    let image = dir.path().join("Houki.AppImage");
    std::fs::create_dir(&image).unwrap();
    let (shell, _, _, cx) = started(appimage(&image), Settings::default(), None, cx);
    click("update-restart", cx);
    assert_eq!(buttons(&shell, cx), 1);
    assert!(!shell.read_with(cx, |s, _| s.exiting));
    assert_eq!(dir.path().read_dir().unwrap().count(), 1);
}
