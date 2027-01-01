//! Stage and verify off the UI thread. Only launch after the window has saved.
use super::{
    InstallKind, Result, UpdateError,
    github::{self, Download},
    verify,
};
use aaacord_session::TransportGuard;
use std::{
    ffi::OsString,
    fs, io,
    path::{Path, PathBuf},
    process::{self, Command},
    sync::Mutex,
    thread,
    time::Duration,
};
use uuid::Uuid;

const INVALID_ARGS: UpdateError = UpdateError::Invalid("Invalid update helper arguments.");
const WAIT_FAILED: UpdateError = UpdateError::Invalid("Couldn’t wait for Houki to exit.");
pub(super) const PREFIX: &str = ".houki-update-";
pub(super) const BACKUP_PREFIX: &str = ".houki-backup-";
/// Marks a backup that no longer holds anything Houki needs.
pub(super) const DONE: &str = "done";

const FAILED: &str = "Houki couldn’t install the update. The previous version was kept.";
const RESTORE_FAILED: &str =
    "Houki couldn’t fully restore the original files. Please download Houki again.";
static FAILURE: Mutex<Option<&str>> = Mutex::new(None);

pub(crate) fn take_failure() -> Option<&'static str> {
    FAILURE.lock().unwrap().take()
}

/// Own the new directory (or partial AppImage) until the hand-off succeeds.
struct Staging(PathBuf);

impl Drop for Staging {
    fn drop(&mut self) {
        if self.0.as_os_str().is_empty() {
            return;
        }
        if self.0.is_dir() {
            let _ = fs::remove_dir_all(&self.0);
        } else {
            let _ = fs::remove_file(&self.0);
        }
    }
}

pub(crate) struct Prepared {
    command: Command,
    staging: Staging,
    replace: Option<PathBuf>,
}

pub(crate) enum ApplyOutcome {
    RestartPending,
}

impl Prepared {
    pub(super) fn replace_image(&self) -> Result<()> {
        if let Some(target) = &self.replace {
            fs::rename(&self.staging.0, target)?;
        }
        Ok(())
    }

    pub fn launch(mut self) -> Result<ApplyOutcome> {
        self.replace_image()?;
        spawn(&mut self.command)?;
        // The helper owns cleanup after launch. The AppImage has already moved.
        self.staging.0.clear();
        Ok(ApplyOutcome::RestartPending)
    }
}

fn spawn(command: &mut Command) -> Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        use windows::Win32::System::Threading::{CREATE_NEW_PROCESS_GROUP, DETACHED_PROCESS};
        command.creation_flags((DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP).0);
    }
    command.spawn()?;
    Ok(())
}

fn probe(dir: &Path) -> Result<()> {
    let path = dir.join(format!("{PREFIX}{}.probe", Uuid::new_v4()));
    fs::File::create_new(&path)
        .and_then(|file| {
            drop(file);
            fs::remove_file(path)
        })
        .map_err(|_| {
            UpdateError::Invalid("Houki’s installation folder is not writable. Update it manually.")
        })
}

fn installer_command(setup: &Path, install_dir: &Path) -> Result<Command> {
    if !install_dir.is_absolute()
        || install_dir
            .to_string_lossy()
            .contains(['"', '\r', '\n', '\0'])
    {
        return Err(UpdateError::Invalid("Invalid installation folder."));
    }
    let mut command = Command::new(setup);
    command
        .arg("/S")
        .arg(format!("/WAITPID={}", process::id()))
        .arg("/RELAUNCH");
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // NSIS consumes the rest of the command line verbatim, even with spaces.
        command.raw_arg(format!("/D={}", install_dir.display()));
    }
    Ok(command)
}

pub(super) fn appimage_command(appimage_path: &Path, appdir: Option<&Path>) -> Command {
    let mut command = Command::new(appimage_path);
    // It starts at once, so it must let us finish writing before it reads.
    command.arg("--after-update").arg(process::id().to_string());
    if appdir
        .and_then(Path::file_name)
        .is_some_and(|name| name.as_encoded_bytes().starts_with(b"appimage_extracted_"))
    {
        command.env("APPIMAGE_EXTRACT_AND_RUN", "1");
    }
    for name in ["APPIMAGE", "APPDIR", "ARGV0", "OWD"] {
        command.env_remove(name);
    }
    command
}

pub(crate) async fn prepare(
    kind: &InstallKind,
    guard: &TransportGuard,
    asset: &Download,
    progress: impl FnMut(u64, Option<u64>),
) -> Result<Prepared> {
    let id = Uuid::new_v4();
    match kind {
        InstallKind::LinuxNix => Err(UpdateError::ManagedByNix),
        InstallKind::LinuxManual | InstallKind::Other => Err(UpdateError::SelfUpdateUnsupported),
        InstallKind::LinuxAppImage { appimage_path } => {
            let parent = appimage_path.parent().ok_or(INVALID_ARGS)?;
            probe(parent)?;
            let part = parent.join(format!("{PREFIX}{id}.AppImage.part"));
            github::download(guard, asset, &part, progress).await?;
            let staging = Staging(part);
            verify::verify_elf_header(&staging.0)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let mode = fs::metadata(appimage_path)?.permissions().mode() | 0o500;
                fs::set_permissions(&staging.0, fs::Permissions::from_mode(mode))?;
            }
            let command = appimage_command(appimage_path, super::install::appdir().as_deref());
            Ok(Prepared {
                command,
                staging,
                replace: Some(appimage_path.clone()),
            })
        }
        InstallKind::WindowsInstaller { install_dir }
        | InstallKind::WindowsPortable { install_dir } => {
            probe(install_dir)?;
            let installer = matches!(kind, InstallKind::WindowsInstaller { .. })
                && asset.name.ends_with("-setup.exe");
            let dir = if installer {
                std::env::temp_dir().join(format!("houki-update-{id}"))
            } else {
                install_dir.join(format!("{PREFIX}{id}"))
            };
            fs::create_dir(&dir)?;
            let staging = Staging(dir);
            let archive = staging.0.join(if installer {
                &asset.name
            } else {
                "archive.zip"
            });
            github::download(guard, asset, &archive, progress).await?;
            let command = if installer {
                verify::verify_pe_header(&archive)?;
                installer_command(&archive, install_dir)?
            } else {
                let payload = staging.0.join("payload");
                verify::extract_windows_zip_verified(&archive, &payload)?;
                let mut command = Command::new(payload.join("houki.exe"));
                command
                    .arg("--apply-update")
                    .arg("--wait-pid")
                    .arg(process::id().to_string())
                    .arg("--source")
                    .arg(payload)
                    .arg("--target")
                    .arg(install_dir)
                    .arg("--cleanup-dir")
                    .arg(&staging.0)
                    .arg("--relaunch");
                command
            };
            Ok(Prepared {
                command,
                staging,
                replace: None,
            })
        }
    }
}

fn retry<T>(mut operation: impl FnMut() -> io::Result<T>) -> io::Result<T> {
    for _ in 0..10 {
        match operation() {
            Err(e)
                if e.kind() == io::ErrorKind::PermissionDenied
                    || matches!(e.raw_os_error(), Some(32 | 33)) =>
            {
                thread::sleep(Duration::from_millis(100))
            }
            result => return result,
        }
    }
    operation()
}

fn collect_files(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(root.join(dir))? {
        let entry = entry?;
        let relative = dir.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            collect_files(root, &relative, files)?;
        } else if entry.file_type()?.is_file() {
            files.push(relative);
        } else {
            return Err(INVALID_ARGS);
        }
    }
    Ok(())
}

fn ensure_parent(root: &Path, relative: &Path, created: &mut Vec<PathBuf>) -> Result<()> {
    let mut dir = root.to_owned();
    for component in relative.parent().ok_or(INVALID_ARGS)?.components() {
        dir.push(component);
        match fs::create_dir(&dir) {
            Ok(()) => created.push(dir.clone()),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                if !dir.symlink_metadata()?.is_dir() || !dir.canonicalize()?.starts_with(root) {
                    return Err(INVALID_ARGS);
                }
            }
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// Keep the running helper in place. Copy to a sibling first, then commit each
/// file by rename. The undo log includes files that had no previous version.
pub(super) fn swap_directory_payload(source: &Path, target: &Path) -> Result<()> {
    let mut files = Vec::new();
    collect_files(source, Path::new(""), &mut files)?;
    files.sort_by_key(|path| path == Path::new("houki.exe"));
    let target = target.canonicalize()?;
    let backup = target.join(format!("{BACKUP_PREFIX}{}", Uuid::new_v4()));
    fs::create_dir(&backup)?;
    let mut undo = Vec::new();
    let mut created = Vec::new();
    let result = (|| -> Result<()> {
        for (i, relative) in files.iter().enumerate() {
            ensure_parent(&target, relative, &mut created)?;
            let to = target.join(relative);
            let from = source.join(relative);
            let next = backup.join("next");
            retry(|| fs::copy(&from, &next))?;
            fs::OpenOptions::new().write(true).open(&next)?.sync_all()?;
            verify::verify_checksum(&verify::sha256_file(&next)?, &verify::sha256_file(&from)?)?;
            let old = if to.try_exists()? {
                if !to.symlink_metadata()?.is_file() {
                    return Err(INVALID_ARGS);
                }
                let old = backup.join(i.to_string());
                retry(|| fs::rename(&to, &old))?;
                Some(old)
            } else {
                None
            };
            undo.push((to.clone(), old));
            retry(|| fs::rename(&next, &to))?;
        }
        Ok(())
    })();
    if result.is_err() {
        let mut restored = true;
        for (to, old) in undo.into_iter().rev() {
            let recovery = match old {
                Some(old) => retry(|| fs::rename(&old, &to)),
                None => retry(|| fs::remove_file(&to)).or_else(|e| {
                    if e.kind() == io::ErrorKind::NotFound {
                        Ok(())
                    } else {
                        Err(e)
                    }
                }),
            };
            restored &= recovery.is_ok();
        }
        for dir in created.into_iter().rev() {
            let _ = fs::remove_dir(dir);
        }
        if !restored {
            return Err(UpdateError::RestoreFailed);
        }
    }
    discard_backup(&backup);
    result
}

/// Best effort: another running Houki may still hold the old executable. The marker goes
/// last, so a later sweep can finish the job.
pub(super) fn discard_backup(backup: &Path) {
    let done = backup.join(DONE);
    let _ = fs::File::create(&done);
    let Ok(entries) = fs::read_dir(backup) else {
        return;
    };
    let mut empty = true;
    for entry in entries {
        let Ok(entry) = entry else {
            empty = false;
            continue;
        };
        if entry.file_name() != DONE {
            empty &= retry(|| fs::remove_file(entry.path())).is_ok();
        }
    }
    if empty {
        let _ = fs::remove_file(done);
        let _ = fs::remove_dir(backup);
    }
}

/// Swaps the payload in once the old process is gone, then starts whichever version is now
/// in place. Nothing is replaced when `waited` is an error.
pub(super) fn apply_and_relaunch(
    waited: Result<()>,
    source: &Path,
    target: &Path,
    cleanup: &Path,
    relaunch: bool,
    launch: impl FnOnce(&mut Command) -> Result<()>,
) -> Result<()> {
    let result = waited
        .and_then(|()| verify::verify_payload(source))
        .and_then(|()| swap_directory_payload(source, target));
    let restore_failed = matches!(result, Err(UpdateError::RestoreFailed));
    if !relaunch || (restore_failed && !target.join("houki.exe").is_file()) {
        return result;
    }
    let mut command = Command::new(target.join("houki.exe"));
    command
        .arg("--cleanup-update")
        .arg(cleanup)
        .arg("--wait-pid")
        .arg(process::id().to_string());
    if restore_failed {
        command.arg("--restore-failed");
    } else if result.is_err() {
        command.arg("--update-failed");
    }
    let launched = launch(&mut command);
    result.and(launched)
}

#[cfg(windows)]
fn wait(pid: u32) -> Result<()> {
    use windows::Win32::{
        Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0},
        System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
    };
    // SAFETY: only synchronize on a handle returned by OpenProcess and close it once.
    unsafe {
        let handle = match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(handle) => handle,
            Err(e) if e.code() == ERROR_INVALID_PARAMETER.to_hresult() => return Ok(()),
            Err(_) => return Err(WAIT_FAILED),
        };
        let status = WaitForSingleObject(handle, 120_000);
        let _ = CloseHandle(handle);
        if status != WAIT_OBJECT_0 {
            return Err(WAIT_FAILED);
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn wait(pid: u32) -> Result<()> {
    let pid = i32::try_from(pid).map_err(|_| INVALID_ARGS)?;
    let start = std::time::Instant::now();
    while start.elapsed() < Duration::from_secs(120) {
        // SAFETY: signal zero checks for process existence without sending a signal.
        if unsafe { libc::kill(pid, 0) } != 0 {
            return if io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH) {
                Ok(())
            } else {
                Err(WAIT_FAILED)
            };
        }
        thread::sleep(Duration::from_millis(100));
    }
    Err(WAIT_FAILED)
}

#[cfg(not(any(windows, target_os = "linux")))]
fn wait(_: u32) -> Result<()> {
    Err(WAIT_FAILED)
}

#[derive(Debug)]
pub(super) enum Helper {
    Apply {
        pid: u32,
        source: PathBuf,
        target: PathBuf,
        cleanup: PathBuf,
        relaunch: bool,
    },
    /// Setup couldn’t install the update and started us again.
    Failed(&'static str),
    Cleanup {
        dir: PathBuf,
        pid: Option<u32>,
        failure: Option<&'static str>,
    },
    /// The new AppImage, started by the old one.
    After { pid: u32 },
}

fn cleanup_dir(path: PathBuf) -> Result<PathBuf> {
    if !path
        .file_name()
        .and_then(|s| s.to_str())
        .is_some_and(|name| name.starts_with(PREFIX) && name.len() > PREFIX.len())
    {
        return Err(INVALID_ARGS);
    }
    Ok(path)
}

fn process_id(arg: &OsString) -> Option<u32> {
    arg.to_str()?.parse().ok().filter(|pid| *pid != 0)
}

pub(super) fn parse_helper(mut args: impl Iterator<Item = OsString>) -> Result<Option<Helper>> {
    let apply = match args.next().as_deref().and_then(|s| s.to_str()) {
        Some(flag @ ("--update-failed" | "--restore-failed")) => {
            let failure = if flag == "--update-failed" {
                FAILED
            } else {
                RESTORE_FAILED
            };
            return if args.next().is_none() {
                Ok(Some(Helper::Failed(failure)))
            } else {
                Err(INVALID_ARGS)
            };
        }
        Some("--apply-update") => true,
        Some("--cleanup-update") => false,
        Some("--after-update") => {
            return match (args.next().and_then(|p| process_id(&p)), args.next()) {
                (Some(pid), None) => Ok(Some(Helper::After { pid })),
                _ => Err(INVALID_ARGS),
            };
        }
        _ => return Ok(None),
    };
    let (mut pid, mut source, mut target, mut cleanup) = (None, None, None, None);
    let (mut relaunch, mut failure) = (false, None);
    if !apply {
        cleanup = Some(cleanup_dir(args.next().ok_or(INVALID_ARGS)?.into())?);
    }
    while let Some(arg) = args.next() {
        let mut next = || args.next().ok_or(INVALID_ARGS);
        match arg.to_str() {
            Some("--wait-pid") if pid.is_none() => {
                pid = Some(process_id(&next()?).ok_or(INVALID_ARGS)?);
            }
            Some("--source") if apply && source.is_none() => source = Some(PathBuf::from(next()?)),
            Some("--target") if apply && target.is_none() => target = Some(PathBuf::from(next()?)),
            Some("--cleanup-dir") if apply && cleanup.is_none() => {
                cleanup = Some(cleanup_dir(next()?.into())?)
            }
            Some("--relaunch") if apply && !relaunch => relaunch = true,
            Some("--update-failed") if !apply && failure.is_none() => failure = Some(FAILED),
            Some("--restore-failed") if !apply && failure.is_none() => {
                failure = Some(RESTORE_FAILED)
            }
            _ => return Err(INVALID_ARGS),
        }
    }
    let cleanup = cleanup.ok_or(INVALID_ARGS)?;
    Ok(Some(if apply {
        Helper::Apply {
            pid: pid.ok_or(INVALID_ARGS)?,
            source: source.ok_or(INVALID_ARGS)?,
            target: target.ok_or(INVALID_ARGS)?,
            cleanup,
            relaunch,
        }
    } else {
        Helper::Cleanup {
            dir: cleanup,
            pid,
            failure,
        }
    }))
}

fn beside_this_exe(dir: &Path) -> bool {
    let folder = |path: &Path| path.parent()?.canonicalize().ok();
    std::env::current_exe()
        .ok()
        .and_then(|exe| folder(&exe))
        .is_some_and(|installed| folder(dir) == Some(installed))
}

/// Returns true only when this process was the non-graphical apply helper.
pub fn handle_helper(args: impl Iterator<Item = OsString>) -> Result<bool> {
    match parse_helper(args)? {
        None => Ok(false),
        Some(Helper::After { pid }) => {
            // Start regardless: a slow exit is better than no Houki.
            let _ = wait(pid);
            Ok(false)
        }
        Some(Helper::Failed(failure)) => {
            *FAILURE.lock().unwrap() = Some(failure);
            Ok(false)
        }
        Some(Helper::Cleanup { dir, pid, failure }) => {
            *FAILURE.lock().unwrap() = failure;
            thread::spawn(move || {
                // Houki starts even when there is nothing it may clean up.
                if beside_this_exe(&dir) && pid.is_none_or(|p| wait(p).is_ok()) {
                    let _ = retry(|| fs::remove_dir_all(&dir));
                }
            });
            Ok(false)
        }
        Some(Helper::Apply {
            pid,
            source,
            target,
            cleanup,
            relaunch,
        }) => {
            if cleanup.parent() != Some(target.as_path())
                || source != cleanup.join("payload")
                || source.join("houki.exe").canonicalize()?
                    != std::env::current_exe()?.canonicalize()?
            {
                return Err(INVALID_ARGS);
            }
            apply_and_relaunch(wait(pid), &source, &target, &cleanup, relaunch, spawn)?;
            Ok(true)
        }
    }
}
