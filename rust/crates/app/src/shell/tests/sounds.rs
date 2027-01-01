//! Sounds as the shell wires them up. The player is a recording one: nothing is heard.

use super::*;
use aaacord_session::calls::CuePlayer;
use aaacord_voice::cues::{Cue, Sound};
use std::path::Path;

#[derive(Clone, Default)]
struct Played(Arc<Mutex<Vec<(Cue, bool)>>>);

impl CuePlayer for Played {
    fn play(&mut self, sound: Sound, ring: bool) {
        self.0.lock().unwrap().push((sound.cue, ring));
    }

    fn stop_ring(&mut self) {}
}

/// Makes the shell act as the desktop window without a tray, popups or a speaker.
fn interactive(shell: &Entity<Shell>, cx: &mut VisualTestContext) -> Played {
    let played = Played::default();
    shell.update(cx, |shell, _| {
        shell.interactive = true;
        shell.cues = Box::new(played.clone());
    });
    played
}

#[gpui::test]
fn an_interactive_shell_plays_alerts_and_previews_and_offers_the_file_picker(
    cx: &mut TestAppContext,
) {
    let (shell, _, cx) = open(Settings::default(), cx);
    let played = interactive(&shell, cx);
    run(&shell, Cmd::VoiceSettings, cx);
    let prefs = shell
        .read_with(cx, |s, _| s.preferences.view())
        .expect("preferences window");

    prefs.update(cx, |p, cx| p.preview_sound(0, cx));
    cx.run_until_parked();
    // A preview is cut off by testing a silent choice next.
    assert_eq!(*played.0.lock().unwrap(), [(Cue::Ping, true)]);

    shell.update(cx, |shell, cx| {
        shell.alerts = crate::shell::alerts::AlertManager::new(true);
        let payload = crate::shell::alerts::format_alert(
            &Settings::default(),
            "Houki",
            None,
            "Houki",
            "Test notification",
            false,
        );
        shell.dispatch_alert(&Settings::default(), false, payload, cx);
    });
    assert_eq!(played.0.lock().unwrap().len(), 2);
    assert!(!played.0.lock().unwrap()[1].1);

    assert!(!cx.did_prompt_for_paths());
    prefs.update(cx, |p, cx| p.browse_sound(0, cx));
    assert!(cx.did_prompt_for_paths(), "no file picker");
    cx.simulate_path_prompt_response(|_| None);
}

fn sounds_of(store: &Entity<Store>, cx: &mut TestAppContext) -> Option<std::path::PathBuf> {
    store.read_with(cx, |s, _| s.settings().sounds_dir.clone())
}

#[gpui::test]
fn every_store_with_a_file_looks_for_packs_beside_it(cx: &mut TestAppContext) {
    init(cx);
    let dir = std::env::temp_dir().join(format!("houki-sounds-dir-{}", std::process::id()));
    let path = dir.join("workspace.json");
    let beside = Some(dir.join("sounds"));
    let guard = || Arc::new(TransportGuard::offline());
    let stores = [
        cx.new(|_| Store::demo(Settings::default(), Some(path.clone()))),
        cx.new(|_| Store::live_with_guard(Settings::default(), Some(path.clone()), guard(), None)),
        cx.new(|_| Store::live_interactive(Settings::default(), Some(path.clone()), guard(), None)),
    ];
    for store in &stores {
        assert_eq!(sounds_of(store, cx), beside);
        // An import or a Preferences window replaces the settings as a whole.
        store.update(cx, |s, cx| {
            s.configure(cx, |settings| {
                *settings = Settings {
                    sounds_dir: Some(Path::new("elsewhere").into()),
                    ..Default::default()
                };
            });
        });
        assert_eq!(sounds_of(store, cx), beside);
    }
    let unsaved = cx.new(|_| Store::demo(Settings::default(), None));
    assert_eq!(sounds_of(&unsaved, cx), None);
    cx.run_until_parked();
    drop(stores);
    let _ = std::fs::remove_dir_all(dir);
}
