//! Linux `/proc` process scanner with per-PID caching.

use super::Process;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::os::unix::fs::MetadataExt;
use std::sync::OnceLock;

const PF_KTHREAD: u64 = 0x0020_0000;

/// How long a program may still turn into another one, or rename itself as Wine does.
const SETTLE_MS: i64 = 60_000;

struct CachedProc {
    start_ms: i64,
    /// The program, which `exec` replaces without a new process.
    exe: String,
    settled: bool,
    process: Option<Process>,
}

thread_local! {
    static PID_CACHE: RefCell<HashMap<u32, CachedProc>> = RefCell::new(HashMap::new());
}

fn boot_time_and_ticks() -> (i64, i64) {
    static INFO: OnceLock<(i64, i64)> = OnceLock::new();
    *INFO.get_or_init(|| {
        let btime = fs::read_to_string("/proc/stat")
            .ok()
            .and_then(|s| {
                s.lines().find_map(|line| {
                    line.strip_prefix("btime ")
                        .and_then(|rest| rest.trim().parse::<i64>().ok())
                })
            })
            .unwrap_or(0);
        // SAFETY: sysconf(_SC_CLK_TCK) is a read-only POSIX query with no preconditions.
        let ticks = unsafe { libc::sysconf(libc::_SC_CLK_TCK) };
        let ticks = if ticks > 0 { ticks as i64 } else { 100 };
        (btime, ticks)
    })
}

fn current_uid() -> u32 {
    // SAFETY: geteuid has no preconditions and always succeeds.
    unsafe { libc::geteuid() }
}

/// Parses `(flags, starttime_ticks)` from `/proc/<pid>/stat`.
fn parse_stat(stat: &str) -> Option<(u64, u64)> {
    let close = stat.rfind(')')?;
    let rest = stat.get(close + 1..)?;
    let mut fields = rest.split_ascii_whitespace();
    let flags = fields.nth(6)?.parse::<u64>().ok()?;
    let starttime = fields.nth(12)?.parse::<u64>().ok()?;
    Some((flags, starttime))
}

fn read_cmdline(path: &str) -> Vec<String> {
    let Ok(bytes) = fs::read(path) else {
        return Vec::new();
    };
    if bytes.is_empty() {
        return Vec::new();
    }
    bytes
        .split(|&b| b == 0)
        .filter(|part| !part.is_empty())
        .map(|part| String::from_utf8_lossy(part).into_owned())
        .collect()
}

pub(super) fn scan_processes() -> Vec<Process> {
    let my_uid = current_uid();
    let (btime, clk_tck) = boot_time_and_ticks();
    let now_ms = super::unix_now_ms();
    let Ok(entries) = fs::read_dir("/proc") else {
        return Vec::new();
    };

    let mut seen = HashSet::new();
    let mut out = Vec::new();

    PID_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();

        for entry in entries.flatten() {
            let name = entry.file_name();
            let Some(pid) = name.to_str().and_then(|s| s.parse::<u32>().ok()) else {
                continue;
            };
            let proc_dir = entry.path();
            let Ok(meta) = fs::metadata(&proc_dir) else {
                continue;
            };
            if meta.uid() != my_uid {
                continue;
            }

            let stat_path = format!("/proc/{pid}/stat");
            let Ok(stat) = fs::read_to_string(&stat_path) else {
                continue;
            };
            let Some((flags, start_ticks)) = parse_stat(&stat) else {
                continue;
            };
            if flags & PF_KTHREAD != 0 {
                continue;
            }

            let start_ms = btime
                .saturating_mul(1000)
                .saturating_add(((start_ticks as i128 * 1000) / clk_tck as i128) as i64);

            seen.insert(pid);
            let exe_path = fs::read_link(format!("/proc/{pid}/exe"))
                .ok()
                .map(|p| p.to_string_lossy().into_owned())
                .unwrap_or_default();

            if let Some(cached) = cache.get(&pid)
                && cached.settled
                && cached.start_ms == start_ms
                && cached.exe == exe_path
            {
                if let Some(proc) = &cached.process {
                    out.push(proc.clone());
                }
                continue;
            }

            let args = read_cmdline(&format!("/proc/{pid}/cmdline"));

            let process = if exe_path.is_empty() && args.is_empty() {
                None
            } else {
                Some(Process {
                    pid,
                    path: exe_path.clone(),
                    args,
                    start_ms: Some(start_ms),
                })
            };

            if let Some(proc) = &process {
                out.push(proc.clone());
            }
            let settled = now_ms.saturating_sub(start_ms) > SETTLE_MS;
            cache.insert(
                pid,
                CachedProc {
                    start_ms,
                    exe: exe_path,
                    settled,
                    process,
                },
            );
        }

        cache.retain(|pid, _| seen.contains(pid));
    });

    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_proc_stat_with_parens_in_comm() {
        let sample =
            "1234 (my (weird) proc) S 1 2 3 0 -1 4194304 0 0 0 0 10 20 0 0 20 0 1 0 987654 0 0";
        let (flags, start) = parse_stat(sample).unwrap();
        assert_eq!(flags, 4_194_304);
        assert_eq!(start, 987_654);
    }

    #[test]
    fn system_scan_finds_self_and_caches() {
        let t0 = std::time::Instant::now();
        let first = scan_processes();
        let cold = t0.elapsed();

        let t1 = std::time::Instant::now();
        let second = scan_processes();
        let warm = t1.elapsed();

        let me = std::process::id();
        assert!(first.iter().any(|p| p.pid == me));
        assert!(second.iter().any(|p| p.pid == me));
        eprintln!(
            "SystemProcesses scan: {} procs, cold={:?}, warm={:?}",
            second.len(),
            cold,
            warm
        );
    }
}
