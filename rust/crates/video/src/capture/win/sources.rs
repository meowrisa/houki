//! Displays and top-level windows as Windows reports them. Titles
//! are private: they are returned to the picker and never logged.

use super::super::{Monitor, Window, WindowState};
use crate::fail;
use aaacord_types::media::MediaError;
use windows::Win32::Foundation::{CloseHandle, HWND, LPARAM, RECT};
use windows::Win32::Graphics::Dwm::{
    DWMWA_CLOAKED, DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute,
};
use windows::Win32::Graphics::Gdi::{
    EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO, MONITORINFOEXW,
};
use windows::Win32::Storage::FileSystem::{
    GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW,
};
use windows::Win32::System::Threading::{
    OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW,
};
use windows::Win32::UI::HiDpi::{
    DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, GWL_EXSTYLE, GetClassNameW, GetWindowDisplayAffinity, GetWindowLongPtrW,
    GetWindowPlacement, GetWindowRect, GetWindowTextW, GetWindowThreadProcessId, IsIconic,
    IsWindow, IsWindowVisible, WINDOWPLACEMENT, WS_EX_TOOLWINDOW,
};
use windows::core::{BOOL, HSTRING, PCWSTR, PWSTR, w};

/// Makes this thread see physical pixels for as long as it lives.
pub(super) struct Dpi(DPI_AWARENESS_CONTEXT);

impl Dpi {
    pub fn physical() -> Self {
        // SAFETY: changes only the calling thread, and is restored on drop.
        Self(unsafe { SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) })
    }
}

impl Drop for Dpi {
    fn drop(&mut self) {
        if !self.0.0.is_null() {
            // SAFETY: restores the context returned for this thread.
            unsafe { SetThreadDpiAwarenessContext(self.0) };
        }
    }
}

pub(super) fn hwnd(handle: isize) -> HWND {
    HWND(handle as *mut core::ffi::c_void)
}

pub(super) fn hmonitor(handle: isize) -> HMONITOR {
    HMONITOR(handle as *mut core::ffi::c_void)
}

pub(super) fn monitor_rect(handle: isize) -> Option<(RECT, String, bool)> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = size_of::<MONITORINFOEXW>() as u32;
    // SAFETY: cbSize tells the call it may fill the extended structure.
    let ok = unsafe { GetMonitorInfoW(hmonitor(handle), (&raw mut info).cast::<MONITORINFO>()) };
    ok.as_bool().then(|| {
        let length = info.szDevice.iter().position(|&c| c == 0).unwrap_or(0);
        (
            info.monitorInfo.rcMonitor,
            String::from_utf16_lossy(&info.szDevice[..length]),
            // MONITORINFOF_PRIMARY
            info.monitorInfo.dwFlags & 1 != 0,
        )
    })
}

pub(super) fn monitor(handle: isize) -> Option<Monitor> {
    let _dpi = Dpi::physical();
    let (rect, device, primary) = monitor_rect(handle)?;
    Some(Monitor {
        handle,
        device,
        left: rect.left,
        top: rect.top,
        width: u32::try_from(rect.right.saturating_sub(rect.left)).ok()?,
        height: u32::try_from(rect.bottom.saturating_sub(rect.top)).ok()?,
        primary,
    })
}

unsafe extern "system" fn collect_monitor(
    handle: HMONITOR,
    _: HDC,
    _: *mut RECT,
    data: LPARAM,
) -> BOOL {
    // SAFETY: `data` is the vector passed by `monitors`, alive for the whole call.
    let found = unsafe { &mut *(data.0 as *mut Vec<isize>) };
    if found.len() < 64 {
        found.push(handle.0 as isize);
    }
    true.into()
}

pub(super) fn monitors() -> Result<Vec<Monitor>, MediaError> {
    let _dpi = Dpi::physical();
    let mut handles: Vec<isize> = Vec::new();
    // SAFETY: the callback only runs during this call.
    let ok = unsafe {
        EnumDisplayMonitors(
            None,
            None,
            Some(collect_monitor),
            LPARAM((&raw mut handles) as isize),
        )
    };
    if !ok.as_bool() {
        return Err(fail("The displays could not be listed."));
    }
    Ok(handles.into_iter().filter_map(monitor).collect())
}

fn attribute<T: Default>(
    window: HWND,
    which: windows::Win32::Graphics::Dwm::DWMWINDOWATTRIBUTE,
) -> Option<T> {
    let mut value = T::default();
    // SAFETY: the size passed is exactly that of the value written.
    unsafe {
        DwmGetWindowAttribute(
            window,
            which,
            (&raw mut value).cast(),
            size_of::<T>() as u32,
        )
    }
    .ok()
    .map(|()| value)
}

fn process_of(window: HWND) -> u32 {
    let mut process = 0;
    // SAFETY: writes one DWORD; an invalid handle yields zero.
    unsafe { GetWindowThreadProcessId(window, Some(&mut process)) };
    process
}

/// The frame the user sees: where a minimised window would return to, else the DWM bounds.
fn size_of_window(window: HWND) -> (u32, u32) {
    let extent = |r: RECT| {
        (
            u32::try_from(r.right.saturating_sub(r.left)).unwrap_or(0),
            u32::try_from(r.bottom.saturating_sub(r.top)).unwrap_or(0),
        )
    };
    // SAFETY: plain queries writing into correctly sized locals.
    unsafe {
        if IsIconic(window).as_bool() {
            let mut placement = WINDOWPLACEMENT {
                length: size_of::<WINDOWPLACEMENT>() as u32,
                ..Default::default()
            };
            if GetWindowPlacement(window, &mut placement).is_ok() {
                let size = extent(placement.rcNormalPosition);
                if size.0 > 0 && size.1 > 0 {
                    return size;
                }
            }
        }
        if let Some(frame) = attribute::<RECT>(window, DWMWA_EXTENDED_FRAME_BOUNDS) {
            let size = extent(frame);
            if size.0 > 0 && size.1 > 0 {
                return size;
            }
        }
        let mut rect = RECT::default();
        if GetWindowRect(window, &mut rect).is_ok() {
            return extent(rect);
        }
    }
    (0, 0)
}

fn describe(window: HWND) -> Window {
    // SAFETY: queries with correctly sized buffers; a window that vanished yields zeros.
    unsafe {
        let visible = IsWindowVisible(window).as_bool();
        let tool = GetWindowLongPtrW(window, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0;
        let cloaked = attribute::<u32>(window, DWMWA_CLOAKED).is_some_and(|v| v != 0);
        let mut class = [0u16; 128];
        let length = GetClassNameW(window, &mut class).max(0) as usize;
        let class = String::from_utf16_lossy(&class[..length.min(class.len())]);
        // Titles of windows that will be dropped anyway are not even read.
        let title = if visible && !tool && !cloaked {
            let mut title = [0u16; 512];
            let length = GetWindowTextW(window, &mut title).max(0) as usize;
            String::from_utf16_lossy(&title[..length.min(title.len())])
        } else {
            String::new()
        };
        let (width, height) = size_of_window(window);
        Window {
            handle: window.0 as isize,
            process: process_of(window),
            title,
            class,
            visible,
            cloaked,
            tool,
            width,
            height,
        }
    }
}

unsafe extern "system" fn collect_window(window: HWND, data: LPARAM) -> BOOL {
    // SAFETY: `data` is the vector passed by `windows`, alive for the whole call.
    let found = unsafe { &mut *(data.0 as *mut Vec<isize>) };
    if found.len() < 4096 {
        found.push(window.0 as isize);
    }
    true.into()
}

pub(super) fn windows() -> Result<Vec<Window>, MediaError> {
    let _dpi = Dpi::physical();
    let mut handles: Vec<isize> = Vec::new();
    // SAFETY: the callback only runs during this call.
    unsafe { EnumWindows(Some(collect_window), LPARAM((&raw mut handles) as isize)) }
        .map_err(|_| fail("The windows could not be listed."))?;
    Ok(handles.into_iter().map(|h| describe(hwnd(h))).collect())
}

pub(super) fn window(handle: isize) -> Option<WindowState> {
    let window = hwnd(handle);
    // SAFETY: queries that fail cleanly for a handle that is gone.
    unsafe {
        if !IsWindow(Some(window)).as_bool() {
            return None;
        }
        let process = process_of(window);
        if process == 0 {
            return None;
        }
        let mut affinity = 0;
        // Both WDA_MONITOR and WDA_EXCLUDEFROMCAPTURE leave nothing to show.
        let hidden = GetWindowDisplayAffinity(window, &mut affinity).is_ok() && affinity != 0;
        Some(WindowState {
            process,
            hidden_from_capture: hidden,
        })
    }
}

fn image_path(process: u32) -> Option<String> {
    // SAFETY: a limited-information handle, closed before returning.
    unsafe {
        let handle = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, process).ok()?;
        let mut buffer = [0u16; 1024];
        let mut length = buffer.len() as u32;
        let ok = QueryFullProcessImageNameW(
            handle,
            PROCESS_NAME_WIN32,
            PWSTR(buffer.as_mut_ptr()),
            &mut length,
        );
        let _ = CloseHandle(handle);
        ok.ok()?;
        Some(String::from_utf16_lossy(
            &buffer[..(length as usize).min(buffer.len())],
        ))
    }
}

/// The `FileDescription` of an executable, which is how programs name themselves.
pub(super) fn description(path: &str) -> Option<String> {
    let path = HSTRING::from(path);
    // SAFETY: the version block is sized by the system, and every pointer VerQueryValueW
    // returns is checked to lie inside it before being read.
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if size == 0 || size > 4 * 1024 * 1024 {
            return None;
        }
        let mut block = vec![0u8; size as usize];
        GetFileVersionInfoW(&path, None, size, block.as_mut_ptr().cast()).ok()?;
        let range = block.as_ptr_range();
        let query = |name: PCWSTR, unit: usize| -> Option<(*const u8, usize)> {
            let mut value = std::ptr::null_mut();
            let mut length = 0u32;
            VerQueryValueW(block.as_ptr().cast(), name, &mut value, &mut length)
                .as_bool()
                .then_some(())?;
            let start = value.cast::<u8>().cast_const();
            let bytes = (length as usize).checked_mul(unit)?;
            (!start.is_null()
                && start >= range.start
                && (start as usize).checked_add(bytes)? <= range.end as usize)
                .then_some((start, length as usize))
        };
        let (table, length) = query(w!("\\VarFileInfo\\Translation"), 1)?;
        if length < 4 {
            return None;
        }
        let language = table.cast::<u16>().read_unaligned();
        let page = table.cast::<u16>().add(1).read_unaligned();
        let name = HSTRING::from(format!(
            "\\StringFileInfo\\{language:04x}{page:04x}\\FileDescription"
        ));
        // String lengths are in characters.
        let (text, length) = query(PCWSTR(name.as_ptr()), 2)?;
        let characters: Vec<u16> = (0..length.min(256))
            .map(|i| text.cast::<u16>().add(i).read_unaligned())
            .take_while(|&c| c != 0)
            .collect();
        let text = String::from_utf16_lossy(&characters).trim().to_owned();
        (!text.is_empty()).then_some(text)
    }
}

pub(super) fn app_name(process: u32) -> String {
    let Some(path) = image_path(process) else {
        return "Window".into();
    };
    description(&path)
        .or_else(|| {
            std::path::Path::new(&path)
                .file_stem()
                .map(|s| s.to_string_lossy().into_owned())
        })
        .unwrap_or_else(|| "Window".into())
}

#[cfg(test)]
mod tests {
    /// Reads a version resource from a file; it looks at no window or process.
    #[test]
    fn a_program_is_named_by_its_version_resource() {
        let system = std::env::var("SystemRoot").unwrap();
        let name = super::description(&format!("{system}\\System32\\kernel32.dll")).unwrap();
        assert!(name.contains("BASE"), "{name}");
        assert_eq!(super::description(&format!("{system}\\missing.exe")), None);
    }
}
