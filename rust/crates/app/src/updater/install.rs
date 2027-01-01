use semver::Version;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    WindowsInstaller { install_dir: PathBuf },
    WindowsPortable { install_dir: PathBuf },
    LinuxAppImage { appimage_path: PathBuf },
    LinuxNix,
    LinuxManual,
    Other,
}

#[derive(Default)]
pub(super) struct Installation {
    pub os: &'static str,
    pub exe: PathBuf,
    pub resolved_exe: Option<PathBuf>,
    pub nix_package: bool,
    // Already checked for existence, file type and resolved location.
    pub appimage: Option<PathBuf>,
    pub registry: Option<PathBuf>,
    pub appdir: Option<PathBuf>,
}

fn windows_name(path: &Path) -> String {
    path.to_string_lossy()
        .replace('/', "\\")
        .trim_start_matches(r"\\?\")
        .trim_end_matches('\\')
        .to_lowercase()
}

fn nix_store(path: &Path) -> bool {
    path.starts_with("/nix/store")
}

pub(super) fn detect_install_kind(probe: Installation) -> InstallKind {
    use InstallKind::*;
    match probe.os {
        "windows" => {
            let Some(dir) = probe.exe.parent() else {
                return Other;
            };
            let install_dir = dir.to_owned();
            if probe
                .registry
                .as_deref()
                .is_some_and(|path| windows_name(path) == windows_name(dir))
            {
                WindowsInstaller { install_dir }
            } else {
                WindowsPortable { install_dir }
            }
        }
        "linux" => {
            if probe.nix_package
                || nix_store(&probe.exe)
                || probe.resolved_exe.as_deref().is_some_and(nix_store)
            {
                LinuxNix
            } else if let Some(appimage_path) = probe.appimage.filter(|path| {
                path.is_absolute()
                    && !nix_store(path)
                    && probe
                        .resolved_exe
                        .as_ref()
                        .zip(probe.appdir.as_ref())
                        .is_some_and(|(exe, dir)| exe.starts_with(dir))
            }) {
                LinuxAppImage { appimage_path }
            } else {
                LinuxManual
            }
        }
        _ => Other,
    }
}

pub(super) fn appdir() -> Option<PathBuf> {
    std::env::var_os("APPDIR")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute() && dir.is_dir())
        .and_then(|dir| dir.canonicalize().ok())
}

impl InstallKind {
    pub fn current() -> Self {
        let exe = std::env::current_exe().unwrap_or_default();
        detect_install_kind(Installation {
            os: std::env::consts::OS,
            resolved_exe: exe.canonicalize().ok(),
            nix_package: matches!(option_env!("HOUKI_NIX_PACKAGE"), Some("1")),
            appimage: std::env::var_os("APPIMAGE")
                .map(PathBuf::from)
                .filter(|p| p.is_absolute() && !nix_store(p) && p.is_file())
                .and_then(|p| p.canonicalize().ok()),
            #[cfg(windows)]
            registry: registry_location(),
            #[cfg(not(windows))]
            registry: None,
            appdir: appdir(),
            exe,
        })
    }

    pub fn can_self_update(&self) -> bool {
        matches!(
            self,
            Self::WindowsInstaller { .. }
                | Self::WindowsPortable { .. }
                | Self::LinuxAppImage { .. }
        )
    }

    pub fn supports_auto_check(&self) -> bool {
        !self.is_nix()
    }

    pub fn is_nix(&self) -> bool {
        matches!(self, Self::LinuxNix)
    }

    pub fn preferred_asset_names(&self, version: &Version) -> Vec<String> {
        match self {
            Self::WindowsInstaller { .. } => vec![
                format!("houki-{version}-win-x64-setup.exe"),
                format!("houki-{version}-win-x64.zip"),
            ],
            Self::WindowsPortable { .. } => vec![format!("houki-{version}-win-x64.zip")],
            Self::LinuxAppImage { .. } => vec![format!("houki-{version}-x86_64.AppImage")],
            _ => Vec::new(),
        }
    }

    pub fn summary(&self) -> &'static str {
        match self {
            Self::WindowsInstaller { .. } => "Windows installer",
            Self::WindowsPortable { .. } => "Windows portable",
            Self::LinuxAppImage { .. } => "Linux AppImage",
            Self::LinuxNix => "Managed by Nix",
            Self::LinuxManual => "Linux manual install",
            Self::Other => "Manual install",
        }
    }
}

#[cfg(windows)]
fn registry_location() -> Option<PathBuf> {
    use std::{ffi::OsString, os::windows::ffi::OsStringExt};
    use windows::{
        Win32::System::Registry::{HKEY_CURRENT_USER, RRF_RT_REG_SZ, RegGetValueW},
        core::w,
    };
    let mut buffer = vec![0u16; 32768];
    let mut bytes = (buffer.len() * 2) as u32;
    // SAFETY: both names are terminated and the writable buffer has 'bytes' capacity.
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\Houki"),
            w!("InstallLocation"),
            RRF_RT_REG_SZ,
            None,
            Some(buffer.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .ok()
        .ok()?;
    }
    let end = buffer.iter().position(|&ch| ch == 0)?;
    Some(OsString::from_wide(&buffer[..end]).into())
}
