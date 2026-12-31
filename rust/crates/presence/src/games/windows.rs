//! Windows Toolhelp32 process scanner with per-PID caching.

use super::Process;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use windows::Win32::Foundation::{CloseHandle, FILETIME, HANDLE};
use windows::Win32::System::Diagnostics::ToolHelp::{
    CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS,
};
use windows::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION,
    QueryFullProcessImageNameW,
};
use windows::core::PWSTR;

const WINDOWS_TO_UNIX_EPOCH_MS: i64 = 11_644_473_600_000;

struct CachedProc {
    start_ms: i64,
    process: Option<Process>,
}

thread_local! {
    static PID_CACHE: RefCell<HashMap<u32, CachedProc>> = RefCell::new(HashMap::new());
}

struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            // SAFETY: handle is owned by this guard and closed once on drop.
            let _ = unsafe { CloseHandle(self.0) };
        }
    }
}

fn filetime_to_unix_ms(ft: FILETIME) -> i64 {
    let ticks = ((ft.dwHighDateTime as u64) << 32) | (ft.dwLowDateTime as u64);
    (ticks / 10_000) as i64 - WINDOWS_TO_UNIX_EPOCH_MS
}

fn query_image_path(handle: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: `buf` is valid writable UTF-16 memory of length `len` for the call.
    unsafe {
        QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
        .ok()?;
    }
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

pub(super) fn scan_processes() -> Vec<Process> {
    // SAFETY: CreateToolhelp32Snapshot with TH32CS_SNAPPROCESS takes no pointers.
    let Ok(snap) = (unsafe { CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) }) else {
        return Vec::new();
    };
    let _snap_guard = OwnedHandle(snap);

    let mut entry = PROCESSENTRY32W {
        dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32,
        ..Default::default()
    };

    // SAFETY: `snap` is a valid snapshot handle and `entry.dwSize` is initialized.
    if unsafe { Process32FirstW(snap, &mut entry) }.is_err() {
        return Vec::new();
    }

    let mut seen = HashSet::new();
    let mut out = Vec::new();

    PID_CACHE.with(|cell| {
        let mut cache = cell.borrow_mut();

        loop {
            let pid = entry.th32ProcessID;
            if pid != 0 {
                // SAFETY: OpenProcess with a process id has no pointer preconditions.
                if let Ok(handle) =
                    unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
                {
                    let _proc_guard = OwnedHandle(handle);
                    let mut creation = FILETIME::default();
                    let mut exit = FILETIME::default();
                    let mut kernel = FILETIME::default();
                    let mut user = FILETIME::default();
                    // SAFETY: `handle` is valid and all four FILETIME out-pointers are valid.
                    let times_ok = unsafe {
                        GetProcessTimes(handle, &mut creation, &mut exit, &mut kernel, &mut user)
                    }
                    .is_ok();

                    if times_ok {
                        let start_ms = filetime_to_unix_ms(creation);
                        seen.insert(pid);

                        if let Some(cached) = cache.get(&pid)
                            && cached.start_ms == start_ms
                        {
                            if let Some(proc) = &cached.process {
                                out.push(proc.clone());
                            }
                        } else {
                            let process = query_image_path(handle).map(|path| Process {
                                pid,
                                path,
                                args: Vec::new(),
                                start_ms: Some(start_ms),
                            });
                            if let Some(proc) = &process {
                                out.push(proc.clone());
                            }
                            cache.insert(pid, CachedProc { start_ms, process });
                        }
                    }
                }
            }

            // SAFETY: `snap` is valid and `entry` has `dwSize` set.
            if unsafe { Process32NextW(snap, &mut entry) }.is_err() {
                break;
            }
        }

        cache.retain(|pid, _| seen.contains(pid));
    });

    out
}
