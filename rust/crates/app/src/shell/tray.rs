//! System tray icon, menu, and minimize/close-to-tray behavior.
//! Handles icon registration, context menu actions, and hide/restore transitions.

use aaacord_state::Settings;

/// Graceful notice returned when a tray backend cannot be created.
pub const TRAY_UNAVAILABLE_NOTICE: &str =
    "The system tray is unavailable. Houki will stay on the taskbar.";

/// Actions triggered by the tray icon or its context menu.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayCommand {
    ShowWindow,
    StopVoiceAndSharing,
    Exit,
    /// Something started or stopped drawing the icon. Only sent where that can change.
    Availability(bool),
}

/// Platform tray implementation; dropping it must hide and remove the icon.
pub trait TrayBackend {
    fn show_balloon(&mut self, title: &str, text: &str) -> bool;
    fn set_theme(&mut self, bg: u32, fg: u32, line: u32, hover: u32);
    fn poll_command(&mut self) -> Option<TrayCommand>;
    /// Whether the icon can be seen, so that a window hidden behind it can be had back.
    fn is_available(&self) -> bool {
        true
    }
}

/// Coordinates tray icon lifetime and window hide/close policy.
pub struct TrayController {
    interactive: bool,
    backend: Option<Box<dyn TrayBackend>>,
    unavailable: bool,
    previous_maximized: bool,
}

impl TrayController {
    pub fn new(interactive: bool) -> Self {
        Self {
            interactive,
            backend: None,
            unavailable: false,
            previous_maximized: false,
        }
    }

    pub fn interactive(&self) -> bool {
        self.interactive
    }

    pub fn is_unavailable(&self) -> bool {
        self.unavailable || (self.has_backend() && !self.is_active())
    }

    pub fn previous_maximized(&self) -> bool {
        self.previous_maximized
    }

    pub fn set_previous_maximized(&mut self, maximized: bool) {
        self.previous_maximized = maximized;
    }

    /// Creates or disposes the tray backend based on `minimize_to_tray` and `close_to_tray`.
    /// Never calls `backend_factory` when `!self.interactive`.
    pub fn configure(
        &mut self,
        settings: &Settings,
        backend_factory: impl FnOnce() -> Option<Box<dyn TrayBackend>>,
    ) -> Option<&'static str> {
        if !settings.minimize_to_tray && !settings.close_to_tray {
            self.backend = None;
            self.unavailable = false;
            return None;
        }
        if self.backend.is_none() && self.interactive {
            match backend_factory() {
                Some(backend) => {
                    self.backend = Some(backend);
                    self.unavailable = false;
                }
                None => {
                    self.unavailable = true;
                    return Some(TRAY_UNAVAILABLE_NOTICE);
                }
            }
        }
        None
    }

    pub fn should_hide_on_minimize(&self, settings: &Settings) -> bool {
        self.is_active() && settings.minimize_to_tray
    }

    pub fn should_hide_on_close(&self, settings: &Settings, exiting: bool) -> bool {
        !exiting && self.is_active() && settings.close_to_tray
    }

    pub fn is_active(&self) -> bool {
        self.backend
            .as_ref()
            .is_some_and(|backend| backend.is_available())
    }

    /// Whether an icon was asked for, seen or not.
    pub fn has_backend(&self) -> bool {
        self.backend.is_some()
    }

    /// Displays a tray balloon notification. Strictly `false` when `!self.interactive`.
    pub fn show_balloon(&mut self, title: &str, text: &str) -> bool {
        if !self.interactive {
            return false;
        }
        self.backend
            .as_mut()
            .is_some_and(|backend| backend.show_balloon(title, text))
    }

    pub fn apply_theme(&mut self, bg: u32, fg: u32, line: u32, hover: u32) {
        if let Some(backend) = self.backend.as_mut() {
            backend.set_theme(bg, fg, line, hover);
        }
    }

    pub fn poll_command(&mut self) -> Option<TrayCommand> {
        self.backend
            .as_mut()
            .and_then(|backend| backend.poll_command())
    }

    /// Removes and drops the active tray backend.
    pub fn release(&mut self) {
        self.backend = None;
    }
}

/// Real Win32 system tray icon backed by `Shell_NotifyIconW` and a message-only window.
///
/// Must NEVER be invoked in tests, examples, or when `!interactive`.
#[cfg(windows)]
pub fn win32_tray_backend(
    on_command: impl Fn(TrayCommand) + Send + 'static,
) -> Option<Box<dyn TrayBackend>> {
    win32::Win32Tray::new(Box::new(on_command)).map(|tray| Box::new(tray) as Box<dyn TrayBackend>)
}

#[cfg(windows)]
mod win32 {
    use super::{TrayBackend, TrayCommand};
    use std::{
        collections::VecDeque,
        sync::{Arc, Mutex, Once},
    };
    use windows::{
        Win32::{
            Foundation::{COLORREF, HINSTANCE, HWND, LPARAM, LRESULT, POINT, WPARAM},
            Graphics::Gdi::{CreateSolidBrush, DeleteObject, HBRUSH, HGDIOBJ},
            System::LibraryLoader::GetModuleHandleW,
            UI::{
                Shell::{
                    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_INFO, NIM_ADD, NIM_DELETE,
                    NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
                },
                WindowsAndMessaging::{
                    AppendMenuW, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyMenu,
                    DestroyWindow, GWLP_USERDATA, GetCursorPos, GetSystemMetrics,
                    GetWindowLongPtrW, HICON, HMENU, HWND_MESSAGE, IDI_APPLICATION, IMAGE_ICON,
                    LR_DEFAULTCOLOR, LoadIconW, LoadImageW, MENUINFO, MF_STRING,
                    MIM_APPLYTOSUBMENUS, MIM_BACKGROUND, PostMessageW, RegisterClassW, SM_CXSMICON,
                    SM_CYSMICON, SetForegroundWindow, SetMenuInfo, SetWindowLongPtrW, TPM_NONOTIFY,
                    TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WINDOW_EX_STYLE, WINDOW_STYLE,
                    WM_APP, WM_CONTEXTMENU, WM_LBUTTONUP, WM_NCCREATE, WM_NULL, WM_RBUTTONUP,
                    WNDCLASSW,
                },
            },
        },
        core::{PCWSTR, w},
    };

    /// The embedded app icon at tray size, loaded once and kept until exit. Programs
    /// without the resource, such as tests, get the system one.
    fn app_icon() -> HICON {
        static ICON: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let raw = *ICON.get_or_init(|| {
            // SAFETY: icon 1 is a resource id of this module. The handle is never freed.
            unsafe {
                GetModuleHandleW(None)
                    .and_then(|module| {
                        LoadImageW(
                            Some(module.into()),
                            PCWSTR(1 as _),
                            IMAGE_ICON,
                            GetSystemMetrics(SM_CXSMICON),
                            GetSystemMetrics(SM_CYSMICON),
                            LR_DEFAULTCOLOR,
                        )
                    })
                    .map(|icon| HICON(icon.0))
                    .or_else(|_| LoadIconW(None, IDI_APPLICATION))
                    .map_or(0, |icon| icon.0 as usize)
            }
        });
        HICON(raw as _)
    }

    const WM_TRAY: u32 = WM_APP + 1;
    const TRAY_UID: u32 = 1;
    const CMD_SHOW: usize = 1001;
    const CMD_STOP: usize = 1002;
    const CMD_EXIT: usize = 1003;
    const CLASS_NAME: PCWSTR = w!("AaacordTrayMessageWindow");

    static REGISTER: Once = Once::new();

    struct TrayState {
        menu: HMENU,
        menu_brush: Option<HBRUSH>,
        commands: Arc<Mutex<VecDeque<TrayCommand>>>,
        on_command: Box<dyn Fn(TrayCommand) + Send + 'static>,
    }

    impl TrayState {
        fn emit(&self, cmd: TrayCommand) {
            if let Ok(mut queue) = self.commands.lock() {
                queue.push_back(cmd);
            }
            (self.on_command)(cmd);
        }

        fn apply_theme(&mut self, bg: u32, _fg: u32, _line: u32, _hover: u32) {
            // Convert 0xRRGGBB to Win32 COLORREF (0x00BBGGRR).
            let r = (bg >> 16) & 0xFF;
            let g = (bg >> 8) & 0xFF;
            let b = bg & 0xFF;
            let colorref = COLORREF((b << 16) | (g << 8) | r);
            // SAFETY: `CreateSolidBrush` creates a GDI brush owned by `self`; `menu` is valid.
            unsafe {
                let brush = CreateSolidBrush(colorref);
                if brush.is_invalid() {
                    return;
                }
                let info = MENUINFO {
                    cbSize: std::mem::size_of::<MENUINFO>() as u32,
                    fMask: MIM_BACKGROUND | MIM_APPLYTOSUBMENUS,
                    dwStyle: Default::default(),
                    cyMax: 0,
                    hbrBack: brush,
                    dwContextHelpID: 0,
                    dwMenuData: 0,
                };
                let _ = SetMenuInfo(self.menu, &info);
                if let Some(old) = self.menu_brush.replace(brush) {
                    let _ = DeleteObject(HGDIOBJ(old.0));
                }
            }
        }
    }

    impl Drop for TrayState {
        fn drop(&mut self) {
            // SAFETY: `self.menu` and `self.menu_brush` are owned by `self`.
            unsafe {
                if !self.menu.is_invalid() {
                    let _ = DestroyMenu(self.menu);
                }
                if let Some(brush) = self.menu_brush.take() {
                    let _ = DeleteObject(HGDIOBJ(brush.0));
                }
            }
        }
    }

    pub struct Win32Tray {
        hwnd: HWND,
        nid: NOTIFYICONDATAW,
        commands: Arc<Mutex<VecDeque<TrayCommand>>>,
        state: Box<TrayState>,
    }

    fn copy_wide(dst: &mut [u16], text: &str) {
        dst.fill(0);
        let max = dst.len().saturating_sub(1);
        for (slot, unit) in dst.iter_mut().take(max).zip(text.encode_utf16()) {
            *slot = unit;
        }
    }

    fn command_from_id(id: usize) -> Option<TrayCommand> {
        match id {
            CMD_SHOW => Some(TrayCommand::ShowWindow),
            CMD_STOP => Some(TrayCommand::StopVoiceAndSharing),
            CMD_EXIT => Some(TrayCommand::Exit),
            _ => None,
        }
    }

    unsafe extern "system" fn wnd_proc(
        hwnd: HWND,
        msg: u32,
        wparam: WPARAM,
        lparam: LPARAM,
    ) -> LRESULT {
        if msg == WM_NCCREATE {
            // SAFETY: `lparam` points to `CREATESTRUCTW` during `WM_NCCREATE`.
            unsafe {
                let cs = lparam.0 as *const windows::Win32::UI::WindowsAndMessaging::CREATESTRUCTW;
                if !cs.is_null() {
                    SetWindowLongPtrW(hwnd, GWLP_USERDATA, (*cs).lpCreateParams as isize);
                }
            }
            return unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) };
        }

        if msg == WM_TRAY {
            let ptr = unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) } as *mut TrayState;
            if !ptr.is_null() {
                let event = (lparam.0 & 0xFFFF) as u32;
                let state = unsafe { &*ptr };
                if event == WM_LBUTTONUP {
                    state.emit(TrayCommand::ShowWindow);
                    return LRESULT(0);
                }
                if event == WM_RBUTTONUP || event == WM_CONTEXTMENU {
                    let mut pt = POINT::default();
                    unsafe {
                        let _ = GetCursorPos(&mut pt);
                        let _ = SetForegroundWindow(hwnd);
                        let chosen = TrackPopupMenu(
                            state.menu,
                            TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                            pt.x,
                            pt.y,
                            Some(0),
                            hwnd,
                            None,
                        );
                        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
                        if let Some(cmd) = command_from_id(chosen.0 as usize) {
                            state.emit(cmd);
                        }
                    }
                    return LRESULT(0);
                }
            }
            return LRESULT(0);
        }

        unsafe { DefWindowProcW(hwnd, msg, wparam, lparam) }
    }

    impl Win32Tray {
        pub fn new(on_command: Box<dyn Fn(TrayCommand) + Send + 'static>) -> Option<Self> {
            // SAFETY: Win32 module handle, window class registration, menu and message-only window creation.
            unsafe {
                let hinstance: HINSTANCE = GetModuleHandleW(None).ok()?.into();
                REGISTER.call_once(|| {
                    let wc = WNDCLASSW {
                        lpfnWndProc: Some(wnd_proc),
                        hInstance: hinstance,
                        lpszClassName: CLASS_NAME,
                        ..Default::default()
                    };
                    let _ = RegisterClassW(&wc);
                });

                let menu = CreatePopupMenu().ok()?;
                let _ = AppendMenuW(menu, MF_STRING, CMD_SHOW, w!("Show Houki"));
                let _ = AppendMenuW(menu, MF_STRING, CMD_STOP, w!("Stop voice and sharing"));
                let _ = AppendMenuW(menu, MF_STRING, CMD_EXIT, w!("Exit Houki"));

                let commands = Arc::new(Mutex::new(VecDeque::new()));
                let mut state = Box::new(TrayState {
                    menu,
                    menu_brush: None,
                    commands: commands.clone(),
                    on_command,
                });
                let state_ptr = (&mut *state as *mut TrayState).cast::<std::ffi::c_void>();

                let hwnd = CreateWindowExW(
                    WINDOW_EX_STYLE::default(),
                    CLASS_NAME,
                    w!("Houki"),
                    WINDOW_STYLE::default(),
                    0,
                    0,
                    0,
                    0,
                    Some(HWND_MESSAGE),
                    None,
                    Some(hinstance),
                    Some(state_ptr),
                )
                .ok()?;

                let icon = app_icon();
                let mut nid = NOTIFYICONDATAW {
                    cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
                    hWnd: hwnd,
                    uID: TRAY_UID,
                    uFlags: NIF_MESSAGE | NIF_ICON | NIF_TIP,
                    uCallbackMessage: WM_TRAY,
                    hIcon: icon,
                    ..Default::default()
                };
                copy_wide(&mut nid.szTip, "Houki");

                if !Shell_NotifyIconW(NIM_ADD, &nid).as_bool() {
                    let _ = DestroyWindow(hwnd);
                    return None;
                }

                Some(Self {
                    hwnd,
                    nid,
                    commands,
                    state,
                })
            }
        }
    }

    impl TrayBackend for Win32Tray {
        fn show_balloon(&mut self, title: &str, text: &str) -> bool {
            let mut nid = self.nid;
            nid.uFlags = NIF_INFO;
            nid.dwInfoFlags = NIIF_INFO;
            copy_wide(&mut nid.szInfoTitle, title);
            copy_wide(&mut nid.szInfo, text);
            // SAFETY: `nid` is initialized and `self.hwnd` is live.
            unsafe { Shell_NotifyIconW(NIM_MODIFY, &nid).as_bool() }
        }

        fn set_theme(&mut self, bg: u32, fg: u32, line: u32, hover: u32) {
            self.state.apply_theme(bg, fg, line, hover);
        }

        fn poll_command(&mut self) -> Option<TrayCommand> {
            self.commands.lock().ok()?.pop_front()
        }
    }

    impl Drop for Win32Tray {
        fn drop(&mut self) {
            // SAFETY: clears user data before destroying window so `wnd_proc` cannot dereference
            // `state` during teardown, then deletes the notification icon and window.
            unsafe {
                let _ = Shell_NotifyIconW(NIM_DELETE, &self.nid);
                SetWindowLongPtrW(self.hwnd, GWLP_USERDATA, 0);
                let _ = DestroyWindow(self.hwnd);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        cell::Cell,
        collections::VecDeque,
        rc::Rc,
        sync::{Arc, Mutex},
    };

    type ThemeLog = Arc<Mutex<Vec<(u32, u32, u32, u32)>>>;

    struct FakeTray {
        balloons: Arc<Mutex<Vec<(String, String)>>>,
        themes: ThemeLog,
        queue: VecDeque<TrayCommand>,
        dropped: Rc<Cell<bool>>,
        balloon_ok: bool,
    }

    impl TrayBackend for FakeTray {
        fn show_balloon(&mut self, title: &str, text: &str) -> bool {
            if let Ok(mut list) = self.balloons.lock() {
                list.push((title.to_owned(), text.to_owned()));
            }
            self.balloon_ok
        }

        fn set_theme(&mut self, bg: u32, fg: u32, line: u32, hover: u32) {
            if let Ok(mut list) = self.themes.lock() {
                list.push((bg, fg, line, hover));
            }
        }

        fn poll_command(&mut self) -> Option<TrayCommand> {
            self.queue.pop_front()
        }
    }

    impl Drop for FakeTray {
        fn drop(&mut self) {
            self.dropped.set(true);
        }
    }

    #[test]
    fn non_interactive_never_calls_factory_or_shows_balloon() {
        let mut controller = TrayController::new(false);
        let settings = Settings {
            minimize_to_tray: true,
            close_to_tray: true,
            ..Default::default()
        };
        let called = Cell::new(false);
        let notice = controller.configure(&settings, || {
            called.set(true);
            None
        });
        assert!(!called.get());
        assert_eq!(notice, None);
        assert!(!controller.is_active());
        assert!(!controller.should_hide_on_minimize(&settings));
        assert!(!controller.should_hide_on_close(&settings, false));
        assert!(!controller.show_balloon("title", "body"));
    }

    #[test]
    fn configure_policy_theme_balloon_and_drop() {
        let mut controller = TrayController::new(true);
        let balloons = Arc::new(Mutex::new(Vec::new()));
        let themes = Arc::new(Mutex::new(Vec::new()));
        let dropped = Rc::new(Cell::new(false));

        let mut settings = Settings::default();
        assert_eq!(controller.configure(&settings, || None), None);
        assert!(!controller.is_active());

        // Enable minimize_to_tray -> creates backend.
        settings.minimize_to_tray = true;
        let notice = controller.configure(&settings, || {
            Some(Box::new(FakeTray {
                balloons: balloons.clone(),
                themes: themes.clone(),
                queue: VecDeque::from([TrayCommand::ShowWindow]),
                dropped: dropped.clone(),
                balloon_ok: true,
            }))
        });
        assert_eq!(notice, None);
        assert!(controller.is_active());
        assert!(controller.should_hide_on_minimize(&settings));
        assert!(!controller.should_hide_on_close(&settings, false));

        // Enable close_to_tray -> bypasses when exiting.
        settings.close_to_tray = true;
        assert!(controller.should_hide_on_close(&settings, false));
        assert!(!controller.should_hide_on_close(&settings, true));

        controller.apply_theme(0x111111, 0xEEEEEE, 0x333333, 0x222222);
        assert!(controller.show_balloon("Houki", "hello"));
        assert_eq!(controller.poll_command(), Some(TrayCommand::ShowWindow));
        assert_eq!(
            balloons.lock().unwrap().as_slice(),
            &[("Houki".to_owned(), "hello".to_owned())]
        );
        assert_eq!(
            themes.lock().unwrap().as_slice(),
            &[(0x111111, 0xEEEEEE, 0x333333, 0x222222)]
        );

        // Disable both flags -> drops backend cleanly.
        settings.minimize_to_tray = false;
        settings.close_to_tray = false;
        assert_eq!(controller.configure(&settings, || None), None);
        assert!(!controller.is_active());
        assert!(dropped.get());
    }

    #[test]
    fn an_icon_nobody_draws_hides_nothing() {
        struct Unseen;
        impl TrayBackend for Unseen {
            fn show_balloon(&mut self, _: &str, _: &str) -> bool {
                false
            }
            fn set_theme(&mut self, _: u32, _: u32, _: u32, _: u32) {}
            fn poll_command(&mut self) -> Option<TrayCommand> {
                None
            }
            fn is_available(&self) -> bool {
                false
            }
        }
        let mut controller = TrayController::new(true);
        let settings = Settings {
            minimize_to_tray: true,
            close_to_tray: true,
            ..Default::default()
        };
        controller.configure(&settings, || Some(Box::new(Unseen)));
        assert!(controller.has_backend() && controller.is_unavailable());
        assert!(!controller.should_hide_on_minimize(&settings));
        assert!(!controller.should_hide_on_close(&settings, false));
    }

    #[test]
    fn unavailable_factory_returns_graceful_notice() {
        let mut controller = TrayController::new(true);
        let settings = Settings {
            close_to_tray: true,
            ..Default::default()
        };
        let notice = controller.configure(&settings, || None);
        assert_eq!(notice, Some(TRAY_UNAVAILABLE_NOTICE));
        assert!(controller.is_unavailable());
        assert!(!controller.is_active());
        assert!(!controller.should_hide_on_close(&settings, false));
    }
}
