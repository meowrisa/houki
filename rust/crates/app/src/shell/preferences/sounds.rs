//! The draft owns the selection. Scans update only the list of available packs.
use super::{Preferences, SOUNDS, SoundPicker};
use crate::ui::{Dropdown, DropdownEvent};
use aaacord_voice::cues::{self, SoundPack};
use gpui::{AppContext as _, Context, Entity, PathPromptOptions, Subscription, Task};
use std::path::Path;

#[derive(Default)]
pub(super) struct Controls {
    pub(super) pack: Option<Entity<Dropdown>>,
    pub(super) picker: Option<SoundPicker>,
    native: bool,
    picking: Option<Task<()>>,
    opening: Option<Task<()>>,
    scanning: Option<Task<()>>,
    folders: Vec<SoundPack>,
    selection: Option<Subscription>,
}

impl Preferences {
    pub(in crate::shell) fn enable_native_sounds(&mut self) {
        self.sound_controls.native = true;
    }

    pub(super) fn build_packs(&mut self, cx: &mut Context<Self>) {
        let current = &self.draft.sound_pack;
        let mut packs = SoundPack::BUILTINS.to_vec();
        packs.extend_from_slice(&self.sound_controls.folders);
        let mut labels: Vec<_> = packs.iter().map(|pack| pack.label().to_owned()).collect();
        let selected = packs
            .iter()
            .position(|pack| pack == current)
            .unwrap_or_else(|| {
                labels.push(format!("{} (missing)", current.label()));
                packs.push(current.clone());
                packs.len() - 1
            });
        let dropdown = cx.new(|cx| {
            Dropdown::new("Sound pack", labels, selected, cx)
                .width(gpui::px(245.))
                .fill()
                .compact()
        });
        self.sound_controls.selection = Some(cx.subscribe(
            &dropdown,
            move |this, _, event: &DropdownEvent, cx| {
                if let Some(pack) = packs.get(event.0) {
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
            let folders = scan.await;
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
        let open = cx.background_spawn(async move { open_folder(&dir) });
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

fn open_folder(dir: &Path) -> bool {
    if std::fs::create_dir_all(dir).is_err() {
        return false;
    }
    // GPUI's reveal selects the directory in its parent. Its open action
    // discards errors, so invoke the same system action and check the result.
    #[cfg(windows)]
    {
        use windows::{
            Win32::UI::{Shell::ShellExecuteW, WindowsAndMessaging::SW_SHOWDEFAULT},
            core::{HSTRING, w},
        };
        let target = HSTRING::from(dir.as_os_str());
        let result =
            unsafe { ShellExecuteW(None, w!("open"), &target, None, None, SW_SHOWDEFAULT) };
        result.0 as isize > 32
    }
    #[cfg(not(windows))]
    {
        std::process::Command::new("xdg-open")
            .arg(dir)
            .status()
            .is_ok_and(|status| status.success())
    }
}
