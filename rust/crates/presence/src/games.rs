//! Running programs matched against Discord's list of games.

#[cfg(target_os = "linux")]
mod linux;
#[cfg(windows)]
mod windows;

use aaacord_types::{Id, Text};
use serde::Deserialize;
use std::collections::HashMap;
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

/// A game known to Discord.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Game {
    pub app_id: Id,
    pub name: Text,
}

/// A running process inspected for game detection.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Process {
    pub pid: u32,
    pub path: String,
    pub args: Vec<String>,
    pub start_ms: Option<i64>,
}

/// A detected game currently running on this computer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningGame {
    pub app_id: Id,
    pub name: Text,
    pub pid: u32,
    pub start_ms: i64,
}

/// Source of running processes for [`GameWatch`].
pub trait ProcessSource: Send + 'static {
    fn processes(&mut self) -> Vec<Process>;
}

/// Reads running processes from the operating system.
#[derive(Clone, Copy, Debug, Default)]
pub struct SystemProcesses;

impl ProcessSource for SystemProcesses {
    fn processes(&mut self) -> Vec<Process> {
        #[cfg(target_os = "linux")]
        {
            linux::scan_processes()
        }
        #[cfg(windows)]
        {
            windows::scan_processes()
        }
        #[cfg(not(any(target_os = "linux", windows)))]
        {
            Vec::new()
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ExeOs {
    Win32,
    Linux,
}

#[derive(Clone, Debug)]
struct ExeRule {
    game_idx: u32,
    /// Full normalized lowercase `/`-separated suffix when multi-component; empty for bare names.
    suffix: Box<str>,
    arguments: Option<Box<str>>,
    os: ExeOs,
    exact: bool,
}

/// Compact index of Discord's detectable games, keyed by lowercase executable file name.
#[derive(Debug, Default)]
pub struct GameList {
    games: Vec<Game>,
    by_name: HashMap<Box<str>, Vec<ExeRule>>,
    /// Steam app ids, for games Steam started.
    by_steam: HashMap<u32, u32>,
}

/// Bare file names (no directory prefix and no `arguments`) that are too generic to identify a
/// game on their own. Entries that include a directory component (e.g. `mygame/game.exe`) or
/// required `arguments` (e.g. `>javaw.exe` with `net.minecraft.client.main.Main`) are still kept.
const GENERIC_BARE_NAMES: &[&str] = &[
    "app",
    "app.exe",
    "bash",
    "bin.exe",
    "boot.exe",
    "client",
    "client.exe",
    "cmd.exe",
    "electron.exe",
    "engine.exe",
    "explorer.exe",
    "fish",
    "game",
    "game.exe",
    "godot.exe",
    "java",
    "java.exe",
    "javaw.exe",
    "launcher",
    "launcher.exe",
    "loader.exe",
    "love",
    "main",
    "main.exe",
    "node",
    "node.exe",
    "nw.exe",
    "patcher.exe",
    "play.exe",
    "powershell.exe",
    "pwsh.exe",
    "python",
    "python.exe",
    "python3",
    "python3.exe",
    "run.exe",
    "runner",
    "runner.exe",
    "services.exe",
    "setup.exe",
    "sh",
    "shipping.exe",
    "start",
    "start.exe",
    "steam.exe",
    "ue4game.exe",
    "unity.exe",
    "unrealengine.exe",
    "update.exe",
    "updater.exe",
    "wine.exe",
    "wineserver",
    "zsh",
];

/// Windows and Wine helper executables that must never be reported as a game.
const WIN_HELPERS: &[&str] = &[
    "cmd.exe",
    "conhost.exe",
    "explorer.exe",
    "msiexec.exe",
    "plugplay.exe",
    "rpcss.exe",
    "rundll32.exe",
    "services.exe",
    "start.exe",
    "steam.exe",
    "svchost.exe",
    "tabtip.exe",
    "wineboot.exe",
    "winecfg.exe",
    "winedevice.exe",
    "winemenubuilder.exe",
];

/// Wine loader binaries whose command line may name a Windows executable.
const WINE_LOADERS: &[&str] = &[
    "wine",
    "wine-preloader",
    "wine-staging",
    "wine64",
    "wine64-preloader",
    "wine64-staging",
];

/// Shells and container wrappers that often mention a `.exe` in their arguments without being the
/// game process itself.
const WRAPPER_BINARIES: &[&str] = &[
    "bash",
    "bwrap",
    "dash",
    "env",
    "fish",
    "perl",
    "pressure-vessel-adverb",
    "pressure-vessel-wrap",
    "proton",
    "python",
    "python3",
    "reaper",
    "sh",
    "srt-bwrap",
    "steam-launch-wrapper",
    "timeout",
    "wineserver",
    "zsh",
];

const BIT64_TAGS: &[&str] = &[
    "-win64", "_win64", ".win64", "win64", "-amd64", "_amd64", ".amd64", "amd64", "-x64", "_x64",
    ".x64", "x64", "-64", "_64", ".64", "64",
];

#[derive(Deserialize)]
struct RawGame {
    #[serde(default)]
    id: String,
    #[serde(default)]
    name: String,
    #[serde(default)]
    executables: Vec<RawExecutable>,
    #[serde(default)]
    third_party_skus: Vec<RawSku>,
}

#[derive(Deserialize)]
struct RawSku {
    #[serde(default)]
    distributor: String,
    /// Not always text.
    #[serde(default)]
    id: serde_json::Value,
}

#[derive(Deserialize)]
struct RawExecutable {
    #[serde(default)]
    name: String,
    #[serde(default)]
    os: String,
    #[serde(default)]
    is_launcher: bool,
    #[serde(default)]
    arguments: Option<String>,
}

impl GameList {
    /// Parses Discord's `/games/detectable` JSON array into a compact index.
    pub fn parse(json: &[u8]) -> Option<GameList> {
        let raw: Vec<RawGame> = serde_json::from_slice(json).ok()?;
        let mut games = Vec::new();
        let mut by_name: HashMap<Box<str>, Vec<ExeRule>> = HashMap::new();
        let mut by_steam = HashMap::new();

        for entry in raw {
            if entry.id.is_empty() || entry.name.is_empty() {
                continue;
            }
            let game_idx = u32::try_from(games.len()).ok()?;
            let mut added = false;
            for sku in &entry.third_party_skus {
                if sku.distributor == "steam"
                    && let Some(id) = sku.id.as_str().and_then(|id| id.parse::<u32>().ok())
                {
                    by_steam.entry(id).or_insert(game_idx);
                    added = true;
                }
            }

            for exe in entry.executables {
                if exe.is_launcher {
                    continue;
                }
                let os = match exe.os.as_str() {
                    "win32" => ExeOs::Win32,
                    "linux" => ExeOs::Linux,
                    _ => continue,
                };
                let (exact, raw_name) = match exe.name.strip_prefix('>') {
                    Some(rest) => (true, rest),
                    None => (false, exe.name.as_str()),
                };
                let normalized = normalize_path(raw_name);
                let normalized = normalized.trim_start_matches('/');
                if normalized.is_empty() {
                    continue;
                }
                let (has_dir, basename) = match normalized.rsplit_once('/') {
                    Some((_, base)) => (true, base),
                    None => (false, normalized),
                };
                if basename.is_empty() {
                    continue;
                }
                let arguments = exe
                    .arguments
                    .filter(|s| !s.is_empty())
                    .map(|s| s.to_ascii_lowercase().into_boxed_str());

                if !has_dir && arguments.is_none() && is_generic_bare_name(basename) {
                    continue;
                }

                let suffix: Box<str> = if has_dir && !exact {
                    normalized.into()
                } else {
                    Box::from("")
                };

                by_name.entry(basename.into()).or_default().push(ExeRule {
                    game_idx,
                    suffix,
                    arguments,
                    os,
                    exact,
                });
                added = true;
            }

            if added {
                games.push(Game {
                    app_id: entry.id.into(),
                    name: entry.name.into(),
                });
            }
        }

        games.shrink_to_fit();
        by_name.shrink_to_fit();
        for rules in by_name.values_mut() {
            rules.shrink_to_fit();
        }

        by_steam.shrink_to_fit();
        Some(GameList {
            games,
            by_name,
            by_steam,
        })
    }

    pub fn is_empty(&self) -> bool {
        self.games.is_empty()
    }

    pub fn len(&self) -> usize {
        self.games.len()
    }

    /// Finds the best-matching game for a running process.
    pub fn find(&self, process: &Process) -> Option<&Game> {
        self.find_ranked(process).map(|(game, _)| game)
    }

    /// Returns the matched game together with a priority: `2` for a game Steam names, `1` for
    /// a program's own path or `argv[0]`, `0` for a Wine argument.
    fn find_ranked(&self, process: &Process) -> Option<(&Game, u8)> {
        if let Some(id) = steam_launch(process) {
            let game = *self.by_steam.get(&id)?;
            return Some((&self.games[game as usize], 2));
        }
        let (candidate, os, priority) = extract_candidate(process)?;
        let norm = normalize_path(candidate);
        let norm = strip_drive_prefix(&norm).trim_start_matches('/');
        if norm.is_empty() {
            return None;
        }
        let basename = norm.rsplit('/').next().unwrap_or("");
        if basename.is_empty() {
            return None;
        }
        if os == ExeOs::Win32 && is_win_helper(basename) {
            return None;
        }

        let joined_args = if process.args.is_empty() {
            None
        } else {
            Some(process.args.join(" ").to_ascii_lowercase())
        };

        if let Some(game) = self.match_bucket(basename, norm, os, joined_args.as_deref(), true) {
            return Some((game, priority));
        }

        // Fall back to 64-bit name variants only when no exact match exists.
        let mut best: Option<(&Game, usize, bool)> = None;
        for variant in bit64_variants(basename) {
            let var_path = replace_basename(norm, &variant);
            if let Some((game, score_len, has_args)) =
                self.best_in_bucket(&variant, &var_path, os, joined_args.as_deref(), false)
            {
                let better = match best {
                    None => true,
                    Some((_, best_len, best_args)) => (score_len, has_args) > (best_len, best_args),
                };
                if better {
                    best = Some((game, score_len, has_args));
                }
            }
        }
        best.map(|(game, _, _)| (game, priority))
    }

    fn match_bucket(
        &self,
        basename: &str,
        full_norm: &str,
        os: ExeOs,
        joined_args: Option<&str>,
        allow_exact: bool,
    ) -> Option<&Game> {
        self.best_in_bucket(basename, full_norm, os, joined_args, allow_exact)
            .map(|(game, _, _)| game)
    }

    fn best_in_bucket(
        &self,
        basename: &str,
        full_norm: &str,
        os: ExeOs,
        joined_args: Option<&str>,
        allow_exact: bool,
    ) -> Option<(&Game, usize, bool)> {
        let rules = self.by_name.get(basename)?;
        let mut best: Option<(&Game, usize, bool)> = None;

        for rule in rules {
            if rule.os != os {
                continue;
            }
            if rule.exact && !allow_exact {
                continue;
            }
            if !rule.exact
                && !rule.suffix.is_empty()
                && !ends_with_components(full_norm, &rule.suffix)
            {
                continue;
            }
            if let Some(req) = rule.arguments.as_deref() {
                let Some(args) = joined_args else {
                    continue;
                };
                if !args.contains(req) {
                    continue;
                }
            }
            let score_len = if rule.suffix.is_empty() {
                basename.len()
            } else {
                rule.suffix.len()
            };
            let has_args = rule.arguments.is_some();
            let better = match best {
                None => true,
                Some((_, best_len, best_args)) => (score_len, has_args) > (best_len, best_args),
            };
            if better {
                best = Some((&self.games[rule.game_idx as usize], score_len, has_args));
            }
        }

        best
    }
}

/// Watches running processes on a background thread and reports game changes.
pub struct GameWatch {
    stop: Arc<(Mutex<bool>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl GameWatch {
    /// Calls `changed` with the current game whenever it changes, `None` when it ended.
    pub fn start(
        list: Arc<GameList>,
        mut source: impl ProcessSource,
        every: Duration,
        changed: impl Fn(Option<RunningGame>) + Send + 'static,
    ) -> GameWatch {
        let stop = Arc::new((Mutex::new(false), Condvar::new()));
        let stop_bg = Arc::clone(&stop);

        let handle = thread::Builder::new()
            .name("houki-game-watch".into())
            .spawn(move || {
                let mut current: Option<RunningGame> = None;
                loop {
                    let procs = source.processes();
                    let next = select_running_game(&list, &procs, current.as_ref());
                    if next != current {
                        current = next.clone();
                        changed(next);
                    }

                    let (lock, cvar) = &*stop_bg;
                    let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                    let (guard, _) = cvar
                        .wait_timeout(guard, every)
                        .unwrap_or_else(|e| e.into_inner());
                    if *guard {
                        break;
                    }
                }
            })
            .ok();

        GameWatch { stop, handle }
    }
}

impl Drop for GameWatch {
    fn drop(&mut self) {
        let (lock, cvar) = &*self.stop;
        if let Ok(mut stopped) = lock.lock() {
            *stopped = true;
        }
        cvar.notify_all();
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn select_running_game(
    list: &GameList,
    procs: &[Process],
    current: Option<&RunningGame>,
) -> Option<RunningGame> {
    let now_ms = unix_now_ms();
    let mut matches: Vec<(u8, RunningGame)> = Vec::new();

    for proc in procs {
        if let Some((game, priority)) = list.find_ranked(proc) {
            let running = RunningGame {
                app_id: Arc::clone(&game.app_id),
                name: Arc::clone(&game.name),
                pid: proc.pid,
                start_ms: proc.start_ms.unwrap_or(now_ms),
            };
            matches.push((priority, running));
        }
    }

    if let Some(cur) = current
        && let Some((_, kept)) = matches
            .iter()
            .find(|(_, g)| g.pid == cur.pid && g.app_id == cur.app_id)
    {
        return Some(RunningGame {
            app_id: Arc::clone(&kept.app_id),
            name: Arc::clone(&kept.name),
            pid: kept.pid,
            start_ms: cur.start_ms,
        });
    }

    matches
        .into_iter()
        .max_by_key(|(prio, g)| (*prio, g.start_ms, g.pid))
        .map(|(_, g)| g)
}

fn unix_now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn normalize_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    let mut prev_slash = false;
    for ch in path.chars() {
        let c = if ch == '\\' {
            '/'
        } else {
            ch.to_ascii_lowercase()
        };
        if c == '/' {
            if !prev_slash {
                out.push('/');
            }
            prev_slash = true;
        } else {
            out.push(c);
            prev_slash = false;
        }
    }
    out
}

fn strip_drive_prefix(norm: &str) -> &str {
    let bytes = norm.as_bytes();
    if bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && bytes[2] == b'/' {
        &norm[3..]
    } else {
        norm
    }
}

fn has_windows_drive(path: &str) -> bool {
    let bytes = path.as_bytes();
    (bytes.len() >= 3
        && bytes[0].is_ascii_alphabetic()
        && bytes[1] == b':'
        && (bytes[2] == b'\\' || bytes[2] == b'/'))
        || path.starts_with(r"\\?\")
}

fn ends_with_exe(path: &str) -> bool {
    path.len() > 4
        && path
            .get(path.len() - 4..)
            .is_some_and(|end| end.eq_ignore_ascii_case(".exe"))
}

fn raw_basename(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or("")
}

fn is_generic_bare_name(basename: &str) -> bool {
    GENERIC_BARE_NAMES.binary_search(&basename).is_ok()
}

fn is_win_helper(basename: &str) -> bool {
    WIN_HELPERS.binary_search(&basename).is_ok()
}

fn is_wine_loader(path: &str) -> bool {
    let base = raw_basename(path).to_ascii_lowercase();
    WINE_LOADERS.binary_search(&base.as_str()).is_ok()
}

fn is_wrapper_binary(path: &str) -> bool {
    let base = raw_basename(path).to_ascii_lowercase();
    WRAPPER_BINARIES.binary_search(&base.as_str()).is_ok()
}

/// The Steam app id if this is the process Steam keeps for as long as a game runs, native or
/// through Proton.
fn steam_launch(process: &Process) -> Option<u32> {
    let named = |path: &str| raw_basename(path) == "reaper";
    if !named(&process.path) && !process.args.first().is_some_and(|arg| named(arg)) {
        return None;
    }
    let options = process.args.iter().take_while(|arg| *arg != "--");
    let mut launched = false;
    for arg in options {
        launched |= arg == "SteamLaunch";
        if launched && let Some(id) = arg.strip_prefix("AppId=") {
            return id.parse().ok();
        }
    }
    None
}

/// Extracts `(executable_path, os, priority)` from a process.
/// Priority `1` means the process's own path or `argv[0]`; `0` means a Wine argument.
fn extract_candidate(process: &Process) -> Option<(&str, ExeOs, u8)> {
    // Direct Windows executable path (Windows host or Wine process with .exe path).
    if has_windows_drive(&process.path) || ends_with_exe(&process.path) {
        return Some((&process.path, ExeOs::Win32, 1));
    }

    // Wine loader process: prefer argv[0] if it is the Windows executable, otherwise scan args.
    if is_wine_loader(&process.path) {
        if let Some(arg0) = process.args.first()
            && (has_windows_drive(arg0) || ends_with_exe(arg0))
        {
            return Some((arg0, ExeOs::Win32, 1));
        }
        for arg in process.args.iter().skip(1) {
            if arg.starts_with('-') {
                continue;
            }
            if has_windows_drive(arg) || ends_with_exe(arg) {
                return Some((arg, ExeOs::Win32, 0));
            }
        }
        return None;
    }

    // Wine/Proton processes where /proc/<pid>/exe is unavailable or renamed, but argv[0] is a
    // Windows drive path (shell scripts and pressure-vessel wrappers do not have argv[0] = X:\...).
    if !is_wrapper_binary(&process.path)
        && let Some(arg0) = process.args.first()
        && has_windows_drive(arg0)
    {
        return Some((arg0, ExeOs::Win32, 1));
    }

    // Native process on Windows (e.g. non-.exe image name) or native Linux process.
    if process.path.is_empty() || is_wrapper_binary(&process.path) {
        return None;
    }

    #[cfg(windows)]
    {
        Some((&process.path, ExeOs::Win32, 1))
    }
    #[cfg(not(windows))]
    {
        Some((&process.path, ExeOs::Linux, 1))
    }
}

fn ends_with_components(full_norm: &str, suffix: &str) -> bool {
    if !full_norm.ends_with(suffix) {
        return false;
    }
    let prefix_len = full_norm.len() - suffix.len();
    prefix_len == 0 || full_norm.as_bytes()[prefix_len - 1] == b'/'
}

fn replace_basename(full_norm: &str, new_base: &str) -> String {
    match full_norm.rsplit_once('/') {
        Some((dir, _)) => format!("{dir}/{new_base}"),
        None => new_base.to_string(),
    }
}

fn bit64_variants(basename: &str) -> Vec<String> {
    let (stem, ext) = match basename.strip_suffix(".exe") {
        Some(s) => (s, ".exe"),
        None => (basename, ""),
    };
    let mut out = Vec::new();
    for tag in BIT64_TAGS {
        if let Some(stripped) = stem.strip_suffix(tag)
            && !stripped.is_empty()
        {
            let candidate = format!("{stripped}{ext}");
            if !out.contains(&candidate) {
                out.push(candidate);
            }
        }
        if let Some(pos) = stem.find(tag) {
            let mut candidate = String::with_capacity(stem.len() - tag.len() + ext.len());
            candidate.push_str(&stem[..pos]);
            candidate.push_str(&stem[pos + tag.len()..]);
            if !candidate.is_empty() {
                candidate.push_str(ext);
                if candidate != basename && !out.contains(&candidate) {
                    out.push(candidate);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Instant;

    const FIXTURE: &[u8] = br#"[
        {
            "id": "100",
            "name": "World of Warcraft",
            "executables": [
                {"name": "_retail_/wow.exe", "os": "win32", "is_launcher": false},
                {"name": "wow.exe", "os": "win32", "is_launcher": false},
                {"name": "battle.net.exe", "os": "win32", "is_launcher": true}
            ]
        },
        {
            "id": "101",
            "name": "World of Warcraft Classic",
            "executables": [
                {"name": "_classic_/wow.exe", "os": "win32", "is_launcher": false}
            ]
        },
        {
            "id": "200",
            "name": "Factorio",
            "executables": [
                {"name": "factorio.exe", "os": "win32", "is_launcher": false},
                {"name": "factorio", "os": "linux", "is_launcher": false}
            ]
        },
        {
            "id": "201",
            "name": "WinOnlyGame",
            "executables": [
                {"name": "winonly.exe", "os": "win32", "is_launcher": false}
            ]
        },
        {
            "id": "300",
            "name": "Team Fortress 2",
            "executables": [
                {"name": ">hl2.exe", "os": "win32", "is_launcher": false, "arguments": "-game tf"}
            ]
        },
        {
            "id": "301",
            "name": "Garry's Mod",
            "executables": [
                {"name": ">hl2.exe", "os": "win32", "is_launcher": false, "arguments": "-game garrysmod"}
            ]
        },
        {
            "id": "400",
            "name": "Minecraft",
            "executables": [
                {"name": ">javaw.exe", "os": "win32", "is_launcher": false, "arguments": "net.minecraft.client.main.Main"}
            ]
        },
        {
            "id": "500",
            "name": "Generic Bare Bad",
            "executables": [
                {"name": "game.exe", "os": "win32", "is_launcher": false},
                {"name": "launcher.exe", "os": "win32", "is_launcher": false},
                {"name": "javaw.exe", "os": "win32", "is_launcher": false}
            ]
        },
        {
            "id": "501",
            "name": "Generic Scoped Good",
            "executables": [
                {"name": "myindie/game.exe", "os": "win32", "is_launcher": false}
            ]
        },
        {
            "id": "600",
            "name": "ExactOnly",
            "executables": [
                {"name": ">foo.exe", "os": "win32", "is_launcher": false}
            ]
        },
        {
            "id": "700",
            "name": "Bit64Test",
            "executables": [
                {"name": "celeste.exe", "os": "win32", "is_launcher": false}
            ]
        },
        {
            "id": "701",
            "name": "Bit64Exact",
            "executables": [
                {"name": "hero.exe", "os": "win32", "is_launcher": false}
            ]
        },
        {
            "id": "702",
            "name": "Bit64Separate",
            "executables": [
                {"name": "hero64.exe", "os": "win32", "is_launcher": false}
            ]
        }
    ]"#;

    fn proc(pid: u32, path: &str, args: &[&str], start_ms: Option<i64>) -> Process {
        Process {
            pid,
            path: path.into(),
            args: args.iter().map(|s| (*s).into()).collect(),
            start_ms,
        }
    }

    #[test]
    fn parses_fixture_and_skips_launchers_and_generics() {
        let list = GameList::parse(FIXTURE).unwrap();
        assert!(!list.is_empty());
        assert!(GameList::parse(b"not json").is_none());
        assert!(GameList::parse(b"{}").is_none());
        assert!(GameList::parse(b"[]").unwrap().is_empty());

        // Launcher skipped.
        assert!(
            list.find(&proc(1, r"C:\Games\battle.net.exe", &[], None))
                .is_none()
        );
        // Generic bare names skipped.
        assert!(
            list.find(&proc(2, r"C:\Other\game.exe", &[], None))
                .is_none()
        );
        assert!(
            list.find(&proc(3, r"C:\Other\launcher.exe", &[], None))
                .is_none()
        );
        assert!(
            list.find(&proc(4, r"C:\Java\javaw.exe", &[], None))
                .is_none()
        );
        // Scoped generic kept.
        assert_eq!(
            list.find(&proc(5, r"C:\Games\MyIndie\game.exe", &[], None))
                .unwrap()
                .app_id
                .as_ref(),
            "501"
        );
    }

    #[test]
    fn longest_suffix_and_whole_component_matching() {
        let list = GameList::parse(FIXTURE).unwrap();

        assert_eq!(
            list.find(&proc(
                1,
                r"C:\Program Files\WoW\_classic_\WoW.exe",
                &[],
                None
            ))
            .unwrap()
            .app_id
            .as_ref(),
            "101"
        );
        assert_eq!(
            list.find(&proc(
                2,
                r"C:\Program Files\WoW\_retail_\WoW.exe",
                &[],
                None
            ))
            .unwrap()
            .app_id
            .as_ref(),
            "100"
        );
        // Partial component name must not match `_classic_/wow.exe` (falls back to `wow.exe`).
        assert_eq!(
            list.find(&proc(3, r"C:\Games\my_classic_\WoW.exe", &[], None))
                .unwrap()
                .app_id
                .as_ref(),
            "100"
        );
        // False friend: barfoo.exe must not match foo.exe.
        assert!(
            list.find(&proc(4, r"C:\Games\barfoo.exe", &[], None))
                .is_none()
        );
        // Exact match (`>foo.exe`) matches foo.exe but not foo64.exe.
        assert_eq!(
            list.find(&proc(5, r"C:\Games\foo.exe", &[], None))
                .unwrap()
                .app_id
                .as_ref(),
            "600"
        );
        assert!(
            list.find(&proc(6, r"C:\Games\foo64.exe", &[], None))
                .is_none()
        );
    }

    #[test]
    fn arguments_case_insensitive_and_required() {
        let list = GameList::parse(FIXTURE).unwrap();

        assert!(
            list.find(&proc(1, r"C:\Steam\hl2.exe", &[], None))
                .is_none()
        );
        assert_eq!(
            list.find(&proc(2, r"C:\Steam\hl2.exe", &["-GAME", "TF"], None))
                .unwrap()
                .app_id
                .as_ref(),
            "300"
        );
        assert_eq!(
            list.find(&proc(3, r"C:\Steam\hl2.exe", &["-game", "garrysmod"], None))
                .unwrap()
                .app_id
                .as_ref(),
            "301"
        );
        assert_eq!(
            list.find(&proc(
                4,
                r"C:\Java\bin\javaw.exe",
                &["-Xmx4G", "net.minecraft.client.main.Main"],
                None,
            ))
            .unwrap()
            .app_id
            .as_ref(),
            "400"
        );
    }

    #[test]
    fn bit64_fallback_only_when_no_exact_match() {
        let list = GameList::parse(FIXTURE).unwrap();

        assert_eq!(
            list.find(&proc(1, r"C:\Games\Celeste64.exe", &[], None))
                .unwrap()
                .app_id
                .as_ref(),
            "700"
        );
        assert_eq!(
            list.find(&proc(2, r"C:\Games\celeste-x64.exe", &[], None))
                .unwrap()
                .app_id
                .as_ref(),
            "700"
        );
        // Exact match hero64.exe (702) wins over fallback hero.exe (701).
        assert_eq!(
            list.find(&proc(3, r"C:\Games\hero64.exe", &[], None))
                .unwrap()
                .app_id
                .as_ref(),
            "702"
        );
    }

    // Windows takes every native program for a Windows one.
    #[cfg(not(windows))]
    #[test]
    fn linux_native_proton_and_helper_filtering() {
        let list = GameList::parse(FIXTURE).unwrap();

        // Native Linux game matches linux entry.
        assert_eq!(
            list.find(&proc(
                1,
                "/home/u/.steam/Factorio/bin/x64/factorio",
                &[],
                None
            ))
            .unwrap()
            .app_id
            .as_ref(),
            "200"
        );
        // Native Linux binary with same stem must NOT match win32-only entry.
        assert!(list.find(&proc(2, "/usr/bin/winonly", &[], None)).is_none());

        // Proton/Wine process with Windows path in argv[0].
        assert_eq!(
            list.find(&proc(
                3,
                "/home/u/.steam/proton/bin/wine64-preloader",
                &[r"Z:\home\u\.steam\steamapps\common\Celeste\Celeste.exe"],
                None,
            ))
            .unwrap()
            .app_id
            .as_ref(),
            "700"
        );

        // Wine process with unix .exe path in args.
        assert_eq!(
            list.find(&proc(
                4,
                "/usr/bin/wine64",
                &["wine64", "/home/u/games/Celeste.exe"],
                None,
            ))
            .unwrap()
            .app_id
            .as_ref(),
            "700"
        );

        // Helper processes and wrappers must NOT match.
        assert!(
            list.find(&proc(
                5,
                "/usr/bin/bash",
                &["bash", "-c", "wine /home/u/games/Celeste.exe"],
                None,
            ))
            .is_none()
        );
        assert!(
            list.find(&proc(
                6,
                "/home/u/.steam/pressure-vessel-adverb",
                &["pressure-vessel-adverb", "--", "/home/u/games/Celeste.exe"],
                None,
            ))
            .is_none()
        );
        assert!(
            list.find(&proc(
                7,
                "/usr/bin/wine64-preloader",
                &[r"C:\windows\system32\services.exe"],
                None,
            ))
            .is_none()
        );
        assert!(
            list.find(&proc(8, "/usr/bin/wineserver", &[], None))
                .is_none()
        );
    }

    #[test]
    fn steam_names_native_and_proton_games() {
        let list = GameList::parse(
            br#"[{"id":"900","name":"Factory","executables":[],
                 "third_party_skus":[{"distributor":"steam","id":"427520"},{"distributor":"x","id":7}]}]"#,
        )
        .unwrap();
        let steam = "/home/me/.local/share/Steam/ubuntu12_32/reaper";
        let launch = |id| {
            let id = format!("AppId={id}");
            proc(
                5,
                steam,
                &[steam, "SteamLaunch", &id, "--", "/games/factorio"],
                Some(1),
            )
        };
        assert_eq!(&*list.find(&launch("427520")).unwrap().app_id, "900");
        assert!(list.find(&launch("1")).is_none());
        let after = [steam, "SteamLaunch", "--", "AppId=427520"];
        assert!(list.find(&proc(5, steam, &after, None)).is_none());
        let other = ["/bin/cat", "SteamLaunch", "AppId=427520"];
        assert!(list.find(&proc(5, "/bin/cat", &other, None)).is_none());
    }

    #[test]
    fn names_in_other_scripts_are_harmless() {
        let list = GameList::parse(FIXTURE).unwrap();
        for path in ["/usr/bin/日本", "/usr/bin/{1F980}ab", "é"] {
            assert!(list.find(&proc(1, path, &[path], None)).is_none());
        }
    }

    /// Prints how long one look at this computer takes, and what it finds. Needs a copy of
    /// Discord's list.
    #[test]
    #[ignore]
    fn real_list() {
        let path = std::env::var("HOUKI_GAME_LIST").unwrap();
        let bytes = std::fs::read(path).unwrap();
        let started = Instant::now();
        let list = GameList::parse(&bytes).unwrap();
        println!(
            "{} games, {} Steam ids in {:?}",
            list.len(),
            list.by_steam.len(),
            started.elapsed()
        );
        for _ in 0..3 {
            let started = Instant::now();
            let all = SystemProcesses.processes();
            let found: Vec<_> = all
                .iter()
                .filter_map(|p| Some((&p.path, list.find(p)?)))
                .collect();
            println!(
                "{} programs in {:?}: {found:?}",
                all.len(),
                started.elapsed()
            );
        }
    }

    #[test]
    fn wine_argv0_beats_wine_launcher_arg() {
        let list = GameList::parse(FIXTURE).unwrap();
        let launcher = proc(
            10,
            "/usr/bin/wine64",
            &["wine64", "/home/u/games/Celeste.exe"],
            Some(2000),
        );
        let game_proc = proc(
            11,
            "/usr/bin/wine64-preloader",
            &[r"Z:\home\u\games\Celeste.exe"],
            Some(1000),
        );
        let picked = select_running_game(&list, &[launcher, game_proc], None).unwrap();
        assert_eq!(picked.pid, 11);
    }

    struct FakeSource {
        state: Arc<Mutex<Vec<Process>>>,
        scans: Arc<AtomicUsize>,
    }

    impl ProcessSource for FakeSource {
        fn processes(&mut self) -> Vec<Process> {
            self.scans.fetch_add(1, Ordering::SeqCst);
            self.state.lock().unwrap().clone()
        }
    }

    #[test]
    fn game_watch_start_keep_switch_end_and_prompt_drop() {
        let list = Arc::new(GameList::parse(FIXTURE).unwrap());
        let state = Arc::new(Mutex::new(Vec::<Process>::new()));
        let scans = Arc::new(AtomicUsize::new(0));
        let events = Arc::new(Mutex::new(Vec::<Option<RunningGame>>::new()));
        let ev_cb = Arc::clone(&events);

        let watch = GameWatch::start(
            list,
            FakeSource {
                state: Arc::clone(&state),
                scans: Arc::clone(&scans),
            },
            Duration::from_millis(20),
            move |g| {
                ev_cb.lock().unwrap().push(g);
            },
        );

        let wait_for = |pred: &dyn Fn(&[Option<RunningGame>]) -> bool| {
            let deadline = Instant::now() + Duration::from_secs(2);
            while Instant::now() < deadline {
                if pred(&events.lock().unwrap()) {
                    return;
                }
                thread::sleep(Duration::from_millis(10));
            }
            panic!("timed out waiting for events: {:?}", events.lock().unwrap());
        };

        // Start game A.
        *state.lock().unwrap() = vec![proc(10, r"C:\Games\celeste.exe", &[], Some(1000))];
        wait_for(&|ev| ev.len() == 1);
        assert_eq!(
            events.lock().unwrap()[0].as_ref().unwrap().app_id.as_ref(),
            "700"
        );

        // Start newer game B while A still runs -> keep A.
        *state.lock().unwrap() = vec![
            proc(10, r"C:\Games\celeste.exe", &[], Some(1000)),
            proc(20, r"C:\Games\hero64.exe", &[], Some(2000)),
        ];
        let before = scans.load(Ordering::SeqCst);
        while scans.load(Ordering::SeqCst) < before + 2 {
            thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(events.lock().unwrap().len(), 1);

        // End A while B still runs -> switch to B.
        *state.lock().unwrap() = vec![proc(20, r"C:\Games\hero64.exe", &[], Some(2000))];
        wait_for(&|ev| ev.len() == 2);
        assert_eq!(
            events.lock().unwrap()[1].as_ref().unwrap().app_id.as_ref(),
            "702"
        );

        // End B -> None.
        state.lock().unwrap().clear();
        wait_for(&|ev| ev.len() == 3);
        assert!(events.lock().unwrap()[2].is_none());

        // Drop stops promptly even with a long interval.
        drop(watch);

        let long_watch = GameWatch::start(
            Arc::new(GameList::parse(FIXTURE).unwrap()),
            FakeSource {
                state: Arc::clone(&state),
                scans: Arc::clone(&scans),
            },
            Duration::from_secs(60),
            |_| {},
        );
        let t0 = Instant::now();
        drop(long_watch);
        assert!(t0.elapsed() < Duration::from_millis(500));
    }
}
