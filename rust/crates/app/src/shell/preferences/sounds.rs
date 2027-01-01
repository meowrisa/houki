//! The draft owns the selection. Scans update only the list of available packs.
use super::{Preferences, SOUNDS, SoundPicker};
use crate::ui::{Dropdown, DropdownEvent};
use aaacord_voice::cues::{self, SoundPack};
use gpui::{AppContext as _, Context, Entity, PathPromptOptions, Subscription, Task};
use std::path::Path;
#[cfg(not(windows))]
use std::{
    path::PathBuf,
    process::Command,
    time::{Duration, Instant},
};
#[cfg(not(windows))]
use tokio::sync::oneshot;

/// A file manager command still running after this has opened the folder.
#[cfg(not(windows))]
const OPEN_GRACE: Duration = Duration::from_secs(2);

#[derive(Default)]
pub(super) struct Controls {
    pub(super) pack: Option<Entity<Dropdown>>,
    pub(super) picker: Option<SoundPicker>,
    native: bool,
    /// The command a folder is handed to, if not `xdg-open`. Tests use harmless ones.
    #[cfg(not(windows))]
    opener: Option<fn() -> Command>,
    picking: Option<Task<()>>,
    opening: Option<Task<()>>,
    scanning: Option<Task<()>>,
    /// Unknown until the first scan finishes.
    folders: Option<Vec<SoundPack>>,
    /// What the rows of `pack` stand for.
    choices: Vec<SoundPack>,
    selection: Option<Subscription>,
}

/// Marks a folder that would otherwise read like one of the built-in entries.
fn pack_label(pack: &SoundPack) -> String {
    let label = pack.label();
    if let SoundPack::Folder(name) = pack
        && SoundPack::BUILTINS
            .iter()
            .chain([&SoundPack::Local])
            .any(|other| {
                let full = other.label();
                let short = full.split(" (").next().unwrap_or(full);
                [full, short]
                    .iter()
                    .any(|taken| taken.eq_ignore_ascii_case(name.trim()))
            })
    {
        format!("{label} (folder)")
    } else {
        label.to_owned()
    }
}

impl Preferences {
    pub(in crate::shell) fn enable_native_sounds(&mut self) {
        self.sound_controls.native = true;
    }

    pub(super) fn build_packs(&mut self, cx: &mut Context<Self>) {
        let current = &self.draft.sound_pack;
        let mut packs = SoundPack::BUILTINS.to_vec();
        packs.extend(self.sound_controls.folders.iter().flatten().cloned());
        let mut labels: Vec<_> = packs.iter().map(pack_label).collect();
        let selected = packs
            .iter()
            .position(|pack| pack == current)
            .unwrap_or_else(|| {
                let mut label = pack_label(current);
                if self.sound_controls.folders.is_some() {
                    label.push_str(" (missing)");
                }
                labels.push(label);
                packs.push(current.clone());
                packs.len() - 1
            });
        self.sound_controls.choices = packs;
        if let Some(dropdown) = &self.sound_controls.pack {
            dropdown.update(cx, |list, cx| list.set_items(labels, selected, cx));
            return;
        }
        let dropdown = cx.new(|cx| {
            Dropdown::new("Sound pack", labels, selected, cx)
                .width(gpui::px(245.))
                .fill()
                .compact()
        });
        self.sound_controls.selection = Some(cx.subscribe(
            &dropdown,
            |this, _, event: &DropdownEvent, cx| {
                if let Some(pack) = this.sound_controls.choices.get(event.0) {
                    this.draft.sound_pack = pack.clone();
                    cx.notify();
                }
            },
        ));
        self.sound_controls.pack = Some(dropdown);
    }

    pub(super) fn scan_packs(&mut self, cx: &mut Context<Self>) {
        let Some(dir) = self.draft.sounds_dir.clone() else {
            return;
        };
        let scan = cx.background_spawn(async move { cues::user_packs(&dir) });
        self.sound_controls.scanning = Some(cx.spawn(async move |this, cx| {
            let folders = Some(scan.await);
            let _ = this.update(cx, |this, cx| {
                if this.sound_controls.folders != folders {
                    this.sound_controls.folders = folders;
                    this.build_packs(cx);
                    cx.notify();
                }
            });
        }));
    }

    pub(super) fn open_sounds(&mut self, cx: &mut Context<Self>) {
        if !self.sound_controls.native || self.sound_controls.opening.is_some() {
            return;
        }
        let Some(dir) = self.draft.sounds_dir.clone() else {
            self.set_feedback("No settings folder.", cx);
            return;
        };
        #[cfg(windows)]
        let open = cx.background_spawn(async move { open_folder(&dir) });
        #[cfg(not(windows))]
        let open = {
            let opener = self
                .sound_controls
                .opener
                .map_or_else(|| Command::new("xdg-open"), |make| make());
            let opened = open_folder(dir, opener);
            async move { opened.await.unwrap_or(false) }
        };
        self.sound_controls.opening = Some(cx.spawn(async move |this, cx| {
            let ok = open.await;
            let _ = this.update(cx, |this, cx| {
                this.sound_controls.opening = None;
                this.set_feedback(
                    if ok {
                        ""
                    } else {
                        "Couldn’t open sounds folder."
                    },
                    cx,
                );
            });
        }));
    }

    pub fn browse_sound(&mut self, index: usize, cx: &mut Context<Self>) {
        let Some((_, label, _)) = SOUNDS.get(index).copied() else {
            return;
        };
        if self.sound_controls.picking.is_some() {
            return;
        }
        if let Some(picker) = &self.sound_controls.picker {
            self.picked_sound(index, picker(label), cx);
            return;
        }
        if !self.sound_controls.native {
            return;
        }
        let paths = cx.prompt_for_paths(PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Choose sound".into()),
        });
        self.sound_controls.picking = Some(cx.spawn(async move |this, cx| {
            let picked = match paths.await {
                Ok(Ok(Some(paths))) => paths
                    .first()
                    .and_then(|p| p.to_str())
                    .map(|p| Some(p.to_owned()))
                    .ok_or(()),
                Ok(Ok(None)) => Ok(None),
                _ => Err(()),
            };
            let _ = this.update(cx, |this, cx| {
                this.sound_controls.picking = None;
                this.picked_sound(index, picked, cx);
            });
        }));
    }

    fn picked_sound(
        &mut self,
        index: usize,
        picked: Result<Option<String>, ()>,
        cx: &mut Context<Self>,
    ) {
        let path = match picked {
            Ok(Some(path)) => path,
            Ok(None) => return,
            Err(()) => return self.set_feedback("File picker unavailable.", cx),
        };
        if !Path::new(&path)
            .extension()
            .is_some_and(|ext| ext.eq_ignore_ascii_case("wav"))
        {
            return self.set_feedback("Choose a .wav file.", cx);
        }
        let choice = cues::normalize_choice(&path);
        if choice.is_empty() || choice != path {
            return self.set_feedback("Choose a local .wav file with a valid path.", cx);
        }
        SOUNDS[index].0.set(&mut self.draft, choice);
        self.build_sound_dropdown(index, cx);
        self.set_feedback("", cx);
    }
}

// GPUI's reveal selects the directory in its parent. Its open action discards
// errors, so both of these invoke the same system action and check the result.
#[cfg(windows)]
fn open_folder(dir: &Path) -> bool {
    use windows::{
        Win32::{
            System::Com::{
                COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
            },
            UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWDEFAULT},
        },
        core::{HSTRING, w},
    };
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    let target = HSTRING::from(dir.as_os_str());
    // The shell may hand this to a COM extension, and the thread has no apartment.
    let com = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
    let result = unsafe { ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWDEFAULT) };
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    result.0 as isize > 32
}

/// `xdg-open` can stay in the foreground until the file manager closes, so a thread of
/// its own waits for it. Only a failure within [`OPEN_GRACE`] is reported, and the
/// thread stays to reap the process.
#[cfg(not(windows))]
fn open_folder(dir: PathBuf, mut opener: Command) -> oneshot::Receiver<bool> {
    let (done, opened) = oneshot::channel();
    // A thread that cannot start drops `done`, which reads as a failure.
    let _ = std::thread::Builder::new()
        .name("aaacord-open".into())
        .spawn(move || {
            let child = std::fs::create_dir_all(&dir).and_then(|()| opener.arg(&dir).spawn());
            let Ok(mut child) = child else {
                let _ = done.send(false);
                return;
            };
            let until = Instant::now() + OPEN_GRACE;
            let ok = loop {
                match child.try_wait() {
                    Ok(Some(status)) => break status.success(),
                    Ok(None) if Instant::now() < until => {
                        std::thread::sleep(Duration::from_millis(20));
                    }
                    Ok(None) => break true,
                    Err(_) => break false,
                }
            };
            let _ = done.send(ok);
            let _ = child.wait();
        });
    opened
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::shell::preferences::Page;
    use crate::store::Store;
    use aaacord_state::Settings;
    use gpui::{TestAppContext, VisualTestContext};
    use std::path::PathBuf;

    struct Temp(PathBuf);

    impl Temp {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("houki-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            std::fs::create_dir_all(&dir).unwrap();
            Self(dir)
        }
    }

    impl Drop for Temp {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn open<'a>(
        temp: &Temp,
        pack: SoundPack,
        cx: &'a mut TestAppContext,
    ) -> (Entity<Preferences>, &'a mut VisualTestContext) {
        cx.update(|cx| crate::init(cx, Default::default(), false));
        let settings = Settings {
            sound_pack: pack,
            ..Default::default()
        };
        let path = temp.0.join("workspace.json");
        let store = cx.new(|_| Store::demo(settings, Some(path)));
        cx.add_window_view(|window, cx| Preferences::new(store, window, cx))
    }

    /// The pack list: whether it is open, its chosen entry and all of them.
    fn listed(prefs: &Entity<Preferences>, cx: &mut VisualTestContext) -> (bool, String, String) {
        prefs.read_with(cx, |p, cx| {
            let list = p.sound_controls.pack.as_ref().unwrap().read(cx);
            let all: Vec<_> = (0..)
                .map_while(|i| list.item(i))
                .map(ToString::to_string)
                .collect();
            (list.is_open(), all[list.selected()].clone(), all.join("|"))
        })
    }

    const BUILT_IN: &str = "Houki|Radio (TeamSpeak style)|Blip (Discord style)\
        |Messenger (MSN style)|Wood and chimes";

    #[gpui::test]
    fn a_scan_updates_the_open_list_and_only_then_calls_a_pack_missing(cx: &mut TestAppContext) {
        let temp = Temp::new("scan-open");
        let (prefs, cx) = open(&temp, SoundPack::Folder("Keys".into()), cx);
        cx.update(|window, cx| {
            prefs.update(cx, |p, cx| p.show_page(Page::Notifications, window, cx))
        });
        // The scan has not run yet.
        let list = prefs.read_with(cx, |p, _| p.sound_controls.pack.clone().unwrap());
        list.update(cx, |list, cx| list.set_open(true, cx));
        let (open, chosen, _) = listed(&prefs, cx);
        assert!(open);
        assert_eq!(chosen, "Keys");
        cx.run_until_parked();
        let (open, chosen, _) = listed(&prefs, cx);
        assert!(open, "the scan closed the list");
        assert_eq!(chosen, "Keys (missing)");

        std::fs::create_dir_all(temp.0.join("sounds").join("Bells")).unwrap();
        prefs.update(cx, |p, cx| p.scan_packs(cx));
        cx.run_until_parked();
        let (open, chosen, all) = listed(&prefs, cx);
        assert!(open, "the rescan closed the list");
        assert_eq!(chosen, "Keys (missing)");
        assert_eq!(all, format!("{BUILT_IN}|Bells|Keys (missing)"));
        // The rows of the updated list choose what they say.
        list.update(cx, |_, cx| cx.emit(DropdownEvent(5)));
        cx.run_until_parked();
        prefs.read_with(cx, |p, _| {
            assert_eq!(p.draft.sound_pack, SoundPack::Folder("Bells".into()));
        });
    }

    #[gpui::test]
    fn a_folder_named_like_a_built_in_entry_says_it_is_a_folder(cx: &mut TestAppContext) {
        let temp = Temp::new("pack-names");
        let sounds = temp.0.join("sounds");
        for name in ["houki", "My sounds", "Radio", "Rain", "Wood and chimes"] {
            std::fs::create_dir_all(sounds.join(name)).unwrap();
        }
        std::fs::write(sounds.join("ping.wav"), b"").unwrap();
        let (prefs, cx) = open(&temp, SoundPack::Folder("Radio".into()), cx);
        prefs.update(cx, |p, cx| p.scan_packs(cx));
        cx.run_until_parked();
        let (_, chosen, all) = listed(&prefs, cx);
        assert_eq!(chosen, "Radio (folder)");
        assert_eq!(
            all,
            format!(
                "{BUILT_IN}|My sounds|houki (folder)|My sounds (folder)|Radio (folder)\
                 |Rain|Wood and chimes (folder)"
            )
        );
    }

    #[test]
    fn a_folder_that_cannot_be_made_is_not_opened() {
        let temp = Temp::new("open-blocked");
        std::fs::write(temp.0.join("file"), b"").unwrap();
        let blocked = temp.0.join("file").join("sounds");
        #[cfg(windows)]
        assert!(!open_folder(&blocked));
        #[cfg(not(windows))]
        assert!(
            !open_folder(blocked, Command::new("true"))
                .blocking_recv()
                .unwrap()
        );
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn a_file_manager_that_stays_open_counts_as_opened_and_is_reaped() {
        let temp = Temp::new("open-stays");
        let mut opener = Command::new("sh");
        opener.args(["-c", r#"echo $$ > "$1/pid"; exec sleep 60"#, "sh"]);
        let started = Instant::now();
        assert!(open_folder(temp.0.clone(), opener).blocking_recv().unwrap());
        assert!(started.elapsed() >= OPEN_GRACE);
        assert!(started.elapsed() < Duration::from_secs(30));
        let pid = std::fs::read_to_string(temp.0.join("pid")).unwrap();
        let process = Path::new("/proc").join(pid.trim());
        assert!(process.exists(), "left running");
        assert!(
            Command::new("kill")
                .arg(pid.trim())
                .status()
                .unwrap()
                .success()
        );
        // A process nobody waited for would stay behind as a zombie.
        for _ in 0..1000 {
            if !process.exists() {
                return;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        panic!("not reaped");
    }

    #[cfg(target_os = "linux")]
    #[gpui::test]
    fn open_folder_reports_only_failures_and_stays_usable(cx: &mut TestAppContext) {
        let temp = Temp::new("open-button");
        let (prefs, cx) = open(&temp, SoundPack::Houki, cx);
        cx.executor().allow_parking();
        prefs.update(cx, |p, _| p.enable_native_sounds());
        type Opener = fn() -> Command;
        let openers: [(Opener, &str); 4] = [
            (|| Command::new("false"), "Couldn’t open sounds folder."),
            (|| Command::new("true"), ""),
            (
                || Command::new("houki-no-such-file-manager"),
                "Couldn’t open sounds folder.",
            ),
            (|| Command::new("true"), ""),
        ];
        for (opener, message) in openers {
            prefs.update(cx, |p, cx| {
                p.sound_controls.opener = Some(opener);
                p.open_sounds(cx);
                assert!(p.sound_controls.opening.is_some());
            });
            for _ in 0..1000 {
                cx.run_until_parked();
                if prefs.read_with(cx, |p, _| p.sound_controls.opening.is_none()) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
            prefs.read_with(cx, |p, _| {
                assert!(p.sound_controls.opening.is_none());
                assert_eq!(p.feedback().as_ref(), message);
            });
            assert!(temp.0.join("sounds").is_dir());
        }
    }
}
