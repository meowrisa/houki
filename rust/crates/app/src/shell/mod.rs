//! The main window: menu bar, sidebar, tabs, header, conversation, members and status bar.
//!
//! Each pane is its own view that redraws only for store events that concern it. The shell
//! itself redraws when the room in front or the layout changes, never for a new message.

mod actions;
mod addons;
pub mod alerts;
mod background;
mod commands;
mod header;
pub(crate) mod hotkeys;
pub mod idle;
mod keys;
#[cfg(target_os = "linux")]
mod linux;
pub mod message_log;
mod overlays;
mod pinned;
mod preferences;
mod rooms;
mod sidebar;
mod status;
mod tabs;
pub mod tiling;
mod toast;
pub mod tray;
mod voice;
mod windows;

#[cfg(test)]
mod tests;

pub use addons::{AddonFilter, Addons, AddonsEvent, ImagePicker};
pub use commands::Cmd;
pub use message_log::MessageLogWindow;
pub use pinned::PinnedWindow;
pub use preferences::{Page as PreferencesPage, Preferences, PreferencesEvent};

use crate::{
    art,
    calls::actions as call_actions,
    composer::{Composer, ComposerEvent},
    frame::{self, Frame},
    live::LiveSink,
    members::{Members, MembersEvent},
    messages::{Conversation, ConversationEvent, MediaServices},
    rich_text::Link,
    signin::{AccountButton, AccountEvent, AccountMenuPopover, SignInMode, StatusTone},
    social::{FriendsView, NotificationsView, ProfileView, SelfProfileView, self_profile_popover},
    store::{Store, StoreEvent},
    theme::{self, theme},
    tools::{ForumView, ThreadBar},
    ui::{
        MenuBar, MenuEvent, MenuProvider, MenuView, Splitter, context_menu_layer, open_context_menu,
    },
};
use aaacord_state::{
    Settings,
    shortcuts::{Action, Command},
};
use aaacord_types::{FRIENDS_ID, Id, NOTIFICATIONS_ID, RoomKind};
use commands::Table;
use gpui::{
    AnyElement, AnyView, App, AppContext as _, Axis, Bounds, Context, Entity, FocusHandle,
    InteractiveElement as _, IntoElement, KeyDownEvent, KeyUpEvent, ParentElement as _, Pixels,
    Render, SharedString, StyleRefinement, Styled as _, StyledImage as _, Subscription, Task,
    WeakEntity, Window, WindowBounds, div, prelude::FluentBuilder as _, px,
};
use header::{Header, HeaderEvent};
use rooms::Recent;
use sidebar::{Sidebar, SidebarEvent};
use status::Status;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};
use tabs::{DragTab, Tabs, TabsEvent};
use voice::{Pane, Voice};

const TAB_BAR: f32 = 33.;
const MENU_ROW: f32 = 27.;
const UPDATE_ROW: f32 = 30.;
const SPLITTER: f32 = 4.;

/// The views of one room.
struct RoomViews {
    conversation: Entity<Conversation>,
    composer: Entity<Composer>,
    _notices: Subscription,
}

/// Independent view entity mounted inside a split tile (no shared element IDs with primary).
#[allow(dead_code)] // Subscriptions are held until the split closes.
enum SplitView {
    Chat(RoomViews),
    Friends(Entity<FriendsView>, Subscription),
    Notifications(Entity<NotificationsView>, Subscription),
    Forum(Entity<ForumView>, Subscription),
}

/// What the shell itself draws from the store; a change to any of it redraws the window.
#[derive(Clone, Debug, Default, PartialEq)]
struct Chrome {
    title: SharedString,
    room: Option<Id>,
    page: bool,
    members: bool,
    sidebar: bool,
    tabs: bool,
    status: bool,
    member_list: bool,
    minimal_members: bool,
    sidebar_width: f64,
}

impl Chrome {
    fn of(store: &Store) -> Self {
        let settings = store.settings();
        let room = store.workspace().current();
        Self {
            title: window_title(settings, room.map(|room| room.label()).as_deref()),
            room: room.map(|room| room.channel.id.clone()),
            page: room.is_some_and(|room| room.is_page()),
            members: room.is_some_and(header::has_members),
            sidebar: settings.show_sidebar,
            tabs: settings.show_tabs,
            status: settings.show_status,
            member_list: settings.show_member_list,
            minimal_members: settings.minimal_members,
            sidebar_width: settings.sidebar,
        }
    }
}

fn window_title(settings: &Settings, room: Option<&str>) -> SharedString {
    match room {
        Some(room) if !settings.hide_title => format!("{room} - Houki").into(),
        _ => "Houki".into(),
    }
}

/// The member list's width and the sidebar's widest, for a window `width` pixels wide
/// (`FitSidebar` in C#).
pub fn pane_widths(width: f32, sidebar: bool, members: bool, minimal: bool) -> (f32, f32) {
    let widest = if minimal { 190. } else { 220. };
    let member = if members {
        (width - if sidebar { 165. } else { 0. } - 310.).clamp(154., widest)
    } else {
        0.
    };
    let side = (width - 348. - member).clamp(165., 380.);
    (member, side)
}

pub struct Shell {
    store: Entity<Store>,
    wallpaper: Option<Box<background::Wallpaper>>,
    focus: FocusHandle,
    menu: Entity<MenuBar>,
    table: Rc<RefCell<Table>>,
    sidebar: Entity<Sidebar>,
    tabs: Entity<Tabs>,
    header: Entity<Header>,
    status: Entity<Status>,
    rooms: Recent<RoomViews>,
    members: Option<Entity<Members>>,
    chrome: Chrome,
    account_button: Entity<AccountButton>,
    account_menu: Option<(Entity<AccountMenuPopover>, Subscription)>,
    account_menu_dismissed_at: Option<std::time::Instant>,
    friends_view: Option<(Entity<FriendsView>, Subscription)>,
    notifications_view: Option<(Entity<NotificationsView>, Subscription)>,
    forums: std::collections::HashMap<Id, (Entity<ForumView>, Subscription)>,
    thread_bar: Option<(Entity<ThreadBar>, Subscription)>,
    self_profile: Option<(Entity<SelfProfileView>, Subscription)>,
    profile_popout: Option<(Entity<ProfileView>, Subscription)>,
    modal: Option<overlays::ModalOverlay>,
    /// Startup is waiting for the saved accounts.
    awaiting_accounts: bool,
    qr_runner: Option<std::sync::Arc<dyn aaacord_session::QrRunner>>,
    context: Option<(Entity<MenuView>, Table, Subscription)>,
    prompt: Option<actions::Prompt>,
    preferences: Pane<Preferences>,
    addons: Pane<Addons>,
    pinned: Pane<PinnedWindow>,
    message_log: Pane<MessageLogWindow>,
    tiling: tiling::TilingState,
    split_rooms: [Option<(Id, SplitView)>; 2],
    tools_dock: Option<(Entity<tiling::ToolsDock>, Subscription)>,
    split_open_flag: Rc<Cell<bool>>,
    updates: actions::Updates,
    interactive: bool,
    cues: Box<dyn aaacord_session::calls::CuePlayer>,
    tray: tray::TrayController,
    tray_task: Option<Task<()>>,
    hotkeys: hotkeys::HotkeyController,
    hotkey_task: Option<Task<()>>,
    /// Presses of the shortcuts the desktop holds for us on Wayland.
    #[cfg(target_os = "linux")]
    portal_hotkey_task: Option<Task<()>>,
    #[cfg(target_os = "linux")]
    desktop: linux::Desktop,
    alerts: alerts::AlertManager,
    toast: toast::Toast,
    toast_dismiss: Option<Task<()>>,
    idle: idle::IdleWatcher,
    #[cfg(test)]
    force_idle_for_test: bool,
    exiting: bool,
    voice: Voice,
    /// The sidebar width while its splitter is being dragged.
    dragged: Option<f32>,
    held: keys::Held,
    voice_held: keys::Held,
    /// Draws the caption as focused or not regardless of the real window.
    active: Option<bool>,
    /// The last size the window had when neither maximised nor full screen.
    restore: Bounds<Pixels>,
    _subscriptions: Vec<Subscription>,
}

impl Shell {
    /// The frame paints the main window. An opaque component root underneath
    /// would hide the desktop when transparency is enabled at runtime.
    pub fn root(
        shell: Entity<Self>,
        window: &mut Window,
        cx: &mut Context<gpui_component::Root>,
    ) -> gpui_component::Root {
        gpui_component::Root::new(shell, window, cx).bg(gpui::transparent_black())
    }

    pub fn new(store: Entity<Store>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let (palette, light) = {
            let settings = store.read(cx).settings();
            (settings.palette, settings.light)
        };
        theme::set(cx, palette, light);
        let settings = store.read(cx).settings().clone();
        theme::apply_picture(cx, &settings, None);
        // Subscribed before any pane, so the theme is current when they hear of a change.
        let changed = cx.subscribe_in(&store, window, Self::store_changed);

        let focus = cx.focus_handle();
        window.focus(&focus, cx);
        let (is_offline, guard, output) = {
            let s = store.read(cx);
            (
                s.is_offline(),
                s.guard().clone(),
                s.settings().audio.output.clone(),
            )
        };
        let media = if !is_offline && matches!(guard.mode(), aaacord_session::TransportMode::Live) {
            MediaServices::new(
                guard,
                std::sync::Arc::new(aaacord_voice::devices::SystemAudio),
                output,
            )
        } else {
            MediaServices::default()
        };
        media.install(cx);
        crate::media::allow_icons(!is_offline, !settings.low_data, cx);
        let (voice, voice_events) = Voice::new(&store, window, cx);
        let table = Rc::new(RefCell::new(Table::default()));
        let split_open_flag = Rc::new(Cell::new(false));
        let providers = commands::MENUS
            .iter()
            .enumerate()
            .map(|(index, title)| {
                let (store, table, split_flag) =
                    (store.clone(), table.clone(), split_open_flag.clone());
                let (center, sharing) = (voice.center.clone(), voice.sharing_view.clone());
                let provider: MenuProvider = Rc::new(move |cx: &App| {
                    let store = store.read(cx);
                    let sharing = sharing.borrow().as_ref().and_then(WeakEntity::upgrade);
                    let state = voice::menu_state(store, center.read(cx), sharing.is_some());
                    table.borrow_mut().wayland = frame::is_wayland(cx);
                    commands::menu(
                        index,
                        store.settings(),
                        store.workspace(),
                        &state,
                        split_flag.get(),
                        &mut table.borrow_mut(),
                    )
                });
                (*title, provider)
            })
            .collect();
        let menu = cx.new(|cx| MenuBar::new(providers, window, cx));
        let chosen = cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            if let MenuEvent::Activate(id) = event {
                let command = this.table.borrow().get(id);
                if let Some(command) = command {
                    this.run(command, window, cx);
                }
            }
        });
        let sidebar = cx.new(|cx| Sidebar::new(store.clone(), window, cx));
        let from_sidebar = cx.subscribe_in(&sidebar, window, Self::sidebar_event);
        let tabs = cx.new(|cx| Tabs::new(store.clone(), cx));
        let from_tabs = cx.subscribe_in(&tabs, window, |this, _, event, window, cx| match event {
            TabsEvent::Do(command) => this.run(command.clone(), window, cx),
            TabsEvent::Menu { id, position } => {
                let mut table = Table::default();
                let store = this.store.read(cx);
                let entries = commands::tab_menu(id, store.workspace(), store.layout(), &mut table);
                this.open_menu(entries, table, *position, window, cx);
            }
        });
        let header = cx.new(|cx| Header::new(store.clone(), cx));
        sidebar.update(cx, |sidebar, cx| {
            sidebar.set_voice(voice.center.clone(), voice.strip.clone(), cx);
        });
        header.update(cx, |header, cx| header.set_center(voice.center.clone(), cx));
        let from_header =
            cx.subscribe_in(&header, window, |this, _, event, window, cx| match event {
                HeaderEvent::Do(command) => this.run(command.clone(), window, cx),
            });
        let status = cx.new(|cx| Status::new(store.clone(), cx));
        // Attach the event-driven async wakeup task (no-op in offline/demo mode).
        store.update(cx, |s, cx| s.start_wakeup(cx));
        let account_model = overlays::accounts_model(store.read(cx));
        let account_button = cx.new(|_| AccountButton::new(account_model));
        let from_account = cx.subscribe_in(
            &account_button,
            window,
            |this, _, event: &AccountEvent, window, cx| {
                if matches!(event, AccountEvent::ToggleMenu) {
                    this.toggle_account_menu(window, cx);
                }
            },
        );
        let lost = cx.on_focus_lost(window, |this, window, cx| {
            window.focus(&this.focus, cx);
        });
        let activation = cx.observe_window_activation(window, |this, window, cx| {
            let id = window.window_handle().window_id();
            this.window_focus(id, window.is_window_active(), cx);
            if !window.is_window_active() {
                this.held.clear();
                this.voice_held.clear();
                window.focus(&this.focus, cx);
            } else {
                if this.modal.is_none() && this.prompt.is_none() {
                    this.focus_room(window, cx);
                }
                this.note_seen(window, cx);
            }
        });
        let resized = cx.observe_window_bounds(window, |this, window, cx| {
            if frame::is_minimized(window) {
                this.hide_minimized(window, cx);
            } else {
                this.tray.set_previous_maximized(window.is_maximized());
                this.resize_wallpaper(window, cx);
                if let WindowBounds::Windowed(bounds) = window.window_bounds() {
                    this.restore = bounds;
                }
            }
        });
        let restore = window.window_bounds().get_bounds();

        let mut shell = Self {
            store,
            wallpaper: None,
            focus,
            menu,
            table,
            sidebar,
            tabs,
            header,
            status,
            rooms: Recent::default(),
            members: None,
            chrome: Chrome::default(),
            account_button,
            account_menu: None,
            account_menu_dismissed_at: None,
            friends_view: None,
            notifications_view: None,
            forums: std::collections::HashMap::new(),
            thread_bar: None,
            self_profile: None,
            profile_popout: None,
            modal: None,
            awaiting_accounts: false,
            qr_runner: None,
            context: None,
            prompt: None,
            preferences: Pane::Closed,
            addons: Pane::Closed,
            pinned: Pane::Closed,
            message_log: Pane::Closed,
            tiling: tiling::TilingState::new(),
            split_rooms: [None, None],
            tools_dock: None,
            split_open_flag,
            updates: actions::Updates::new(),
            interactive: false,
            cues: Box::new(
                aaacord_session::calls::DeviceCues::new(std::sync::Arc::new(
                    aaacord_voice::devices::SystemAudio,
                ))
                .limited(aaacord_session::calls::ALERT_LIMIT),
            ),
            tray: tray::TrayController::new(false),
            tray_task: None,
            hotkeys: hotkeys::HotkeyController::new(false),
            hotkey_task: None,
            #[cfg(target_os = "linux")]
            portal_hotkey_task: None,
            #[cfg(target_os = "linux")]
            desktop: Default::default(),
            alerts: alerts::AlertManager::new(false),
            toast: Default::default(),
            toast_dismiss: None,
            idle: idle::IdleWatcher::new(idle::system_probe()),
            #[cfg(test)]
            force_idle_for_test: false,
            exiting: false,
            voice,
            dragged: None,
            held: keys::Held::default(),
            voice_held: keys::Held::default(),
            active: None,
            restore,
            _subscriptions: vec![
                changed,
                chosen,
                from_sidebar,
                from_tabs,
                from_header,
                from_account,
                lost,
                activation,
                resized,
            ],
        };
        shell._subscriptions.extend(voice_events);
        shell.sync_wallpaper(window, cx);
        if window.is_window_active() {
            shell.window_focus(window.window_handle().window_id(), true, cx);
        }
        shell.sync(window, cx);
        let (restore_splits, layout_copy) = {
            let s = shell.store.read(cx);
            (s.settings().restore, s.layout().clone())
        };
        if restore_splits {
            let store = shell.store.clone();
            let current_primary = shell.chrome.room.clone();
            shell.tiling.restore_from_layout(&layout_copy, |id| {
                current_primary.as_deref() != Some(id) && store.read(cx).room(id).is_some()
            });
            shell.tiling.apply_fractions(&layout_copy);
            shell.sync_splits(window, cx);
        }
        if shell.store.read(cx).settings().topmost {
            frame::set_topmost(window, true);
        }
        shell
    }

    /// Marks this shell as an interactive desktop window (never called in tests, `--bench`,
    /// or `--shot`). Enables system tray, desktop alerts, sounds, background voice shortcuts
    /// and `AwayAfter` polling.
    pub fn set_interactive(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive {
            self.start_updates(window, cx);
        }
        self.interactive = true;
        self.tray = tray::TrayController::new(true);
        self.alerts = alerts::AlertManager::new(true);
        self.hotkeys = hotkeys::HotkeyController::new(true);
        self.sync_global_hotkeys(cx);
        self.sync_tray(window, cx);
        self.sync_idle_watcher(cx);
        #[cfg(target_os = "linux")]
        self.sync_background_talk(cx);
        #[cfg(target_os = "linux")]
        self.watch_window_state(window, cx);
    }

    /// Takes a window that was just minimized to the tray, if the settings ask for that.
    fn hide_minimized(&mut self, window: &Window, cx: &App) {
        if self.interactive
            && self
                .tray
                .should_hide_on_minimize(self.store.read(cx).settings())
        {
            frame::hide_window(window);
        }
    }

    pub fn should_hide_on_close(&self, cx: &App) -> bool {
        self.tray
            .should_hide_on_close(self.store.read(cx).settings(), self.exiting)
    }

    pub fn release_tray(&mut self) {
        self.tray_task = None;
        self.tray.release();
        self.toast_dismiss = None;
    }

    /// Stops listening for the voice shortcuts, on the way out.
    pub fn release_hotkeys(&mut self) {
        self.hotkey_task = None;
        #[cfg(target_os = "linux")]
        {
            self.portal_hotkey_task = None;
        }
        self.hotkeys.release();
    }

    /// Listens for Mute and Deafen while other applications have the keyboard.
    fn sync_global_hotkeys(&mut self, cx: &mut Context<Self>) {
        if !self.hotkeys.is_active() {
            return;
        }
        #[cfg(target_os = "linux")]
        if self.portal_hotkey_task.is_none() && aaacord_session::calls::keyboard::is_wayland() {
            let mut actions = aaacord_session::calls::keyboard::subscribe_voice_actions();
            self.portal_hotkey_task = Some(cx.spawn(async move |this, cx| {
                while let Some(action) = actions.recv().await {
                    let event = hotkeys::HotkeyEvent {
                        action,
                        source: hotkeys::HotkeySource::Intercepted,
                    };
                    let alive = this
                        .update(cx, |shell, cx| shell.handle_global_hotkey(event, cx))
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            }));
        }
        // Set only when a listener is made, which keeps its sender for later bindings.
        let mut events = None;
        self.hotkeys
            .configure(self.store.read(cx).settings(), |bindings| {
                let (tx, rx) = tokio::sync::mpsc::unbounded_channel::<hotkeys::HotkeyEvent>();
                #[cfg(windows)]
                let backend = hotkeys::win32_backend(bindings, tx);
                #[cfg(target_os = "linux")]
                let backend = crate::platform::linux::hotkeys::backend(bindings, tx);
                #[cfg(not(any(windows, target_os = "linux")))]
                let backend: Option<Box<dyn hotkeys::HotkeyBackend>> = {
                    let _ = (bindings, tx);
                    None
                };
                events = backend.is_some().then_some(rx);
                backend
            });
        if let Some(mut events) = events {
            self.hotkey_task = Some(cx.spawn(async move |this, cx| {
                while let Some(event) = events.recv().await {
                    let alive = this
                        .update(cx, |shell, cx| shell.handle_global_hotkey(event, cx))
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            }));
        }
    }

    pub(super) fn handle_global_hotkey(
        &mut self,
        event: hotkeys::HotkeyEvent,
        cx: &mut Context<Self>,
    ) {
        let chord = event.action.chord(self.store.read(cx).settings());
        let typing_blocks = self.has_focus()
            && keys::is_plain_text_chord(&chord)
            && cx.active_window().is_some_and(|window| {
                window
                    .update(cx, |_, window, _| {
                        window
                            .context_stack()
                            .iter()
                            .any(|context| context.contains("Input"))
                    })
                    .unwrap_or(false)
            });
        if hotkeys::HotkeyController::should_dispatch_for(
            event,
            self.has_focus(),
            self.capturing_key(cx),
            typing_blocks,
        ) {
            self.voice_action(event.action, cx);
        }
    }

    pub(super) fn update_split_flag(&self) {
        self.split_open_flag.set(self.tiling.is_split());
    }

    pub(super) fn sync_tray(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.interactive {
            return;
        }
        let settings = self.store.read(cx).settings().clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let notice = self.tray.configure(&settings, || {
            #[cfg(windows)]
            {
                tray::win32_tray_backend(move |cmd| {
                    let _ = tx.send(cmd);
                })
            }
            #[cfg(target_os = "linux")]
            {
                crate::platform::linux::tray::backend(tx)
            }
            #[cfg(not(any(windows, target_os = "linux")))]
            {
                let _ = tx;
                None
            }
        });
        if self.tray.has_backend() && self.tray_task.is_none() {
            self.tray_task = Some(cx.spawn(async move |this, cx| {
                while let Some(cmd) = rx.recv().await {
                    let alive = this
                        .update(cx, |shell, cx| {
                            shell.handle_tray_command(cmd, cx);
                        })
                        .is_ok();
                    if !alive {
                        break;
                    }
                }
            }));
        } else if !self.tray.has_backend() {
            self.tray_task = None;
        }
        // Turning the tray off must not strand a window that only the tray could bring back.
        if !self.tray.has_backend() && frame::is_hidden(window) {
            frame::show_and_activate(window, self.tray.previous_maximized());
        }
        if let Some(msg) = notice {
            self.tell(msg, cx);
        }
        let c = theme(cx).colors;
        let packed = |h: gpui::Hsla| {
            let rgb: gpui::Rgba = h.into();
            let ch = |v: f32| (v * 255.).round().clamp(0., 255.) as u32;
            (ch(rgb.r) << 16) | (ch(rgb.g) << 8) | ch(rgb.b)
        };
        self.tray.apply_theme(
            packed(c.bar),
            packed(c.ink),
            packed(c.line),
            packed(c.hover),
        );
    }

    fn handle_tray_command(&mut self, cmd: tray::TrayCommand, cx: &mut Context<Self>) {
        match cmd {
            tray::TrayCommand::ShowWindow => self.show_main(cx),
            tray::TrayCommand::Availability(true) => {
                self.status.update(cx, |status, cx| {
                    if status.notice() == Some(tray::TRAY_UNAVAILABLE_NOTICE) {
                        status.clear_notice(cx);
                    }
                });
            }
            tray::TrayCommand::Availability(false) => {
                self.tell(tray::TRAY_UNAVAILABLE_NOTICE, cx);
                let was_max = self.tray.previous_maximized();
                let main = self.voice.main;
                cx.defer(move |cx| {
                    let _ = main.update(cx, |_, window, _| {
                        if frame::is_hidden(window) {
                            frame::show_and_activate(window, was_max);
                        }
                    });
                });
            }
            tray::TrayCommand::StopVoiceAndSharing => {
                crate::calls::actions::leave(&self.voice.center, cx);
                self.close_golive(cx);
                self.close_viewer(false, cx);
            }
            tray::TrayCommand::Exit => {
                self.exiting = true;
                self.release_tray();
                self.release_hotkeys();
                let main = self.voice.main;
                cx.defer(move |cx| {
                    let _ = main.update(cx, |_, window, _| window.remove_window());
                    cx.quit();
                });
            }
        }
    }

    /// Brings the main window back from the tray, a minimize or behind other windows.
    fn show_main(&mut self, cx: &mut Context<Self>) {
        let was_max = self.tray.previous_maximized();
        let main = self.voice.main;
        cx.defer(move |cx| {
            let _ = main.update(cx, |_, window, _| {
                frame::show_and_activate(window, was_max);
            });
        });
    }

    pub(super) fn sync_idle_watcher(&mut self, cx: &mut Context<Self>) {
        let (live, settings) = {
            let s = self.store.read(cx);
            let live =
                !s.is_offline() && s.controller_state() == aaacord_session::ControllerState::Live;
            (live, s.settings().clone())
        };
        #[cfg(test)]
        let enabled = self.interactive || self.force_idle_for_test;
        #[cfg(not(test))]
        let enabled = self.interactive;
        self.idle
            .reconfigure(live, enabled, &settings, cx, |shell, status, cx| {
                shell.store.update(cx, |s, cx| {
                    s.live_set_effective_presence(status, cx);
                });
            });
    }

    #[cfg(test)]
    pub fn has_active_idle_timer(&self) -> bool {
        self.idle.has_active_timer()
    }

    #[cfg(test)]
    pub fn set_idle_watcher_for_test(
        &mut self,
        watcher: idle::IdleWatcher,
        enable: bool,
        cx: &mut Context<Self>,
    ) {
        self.idle = watcher;
        self.force_idle_for_test = enable;
        self.sync_idle_watcher(cx);
    }

    fn play_sound(&mut self, sound: Option<aaacord_voice::cues::Sound>, preview: bool, cx: &App) {
        if !self.interactive {
            return;
        }
        if let Some(sound) = sound {
            self.cues
                .set_output(&self.store.read(cx).settings().audio.output);
            // Treat previews as interruptible, even when testing a silent choice next.
            self.cues.play(sound, preview);
        } else if preview {
            self.cues.stop_ring();
        }
    }

    /// The alert for a message that just arrived, unless the settings or what the reader is
    /// looking at speak against one.
    fn alert_for(
        &self,
        room_id: &Id,
        post: &aaacord_types::Post,
        ping: Option<aaacord_state::alerts::Ping>,
        app_focused: bool,
        cx: &App,
    ) -> Option<alerts::AlertPayload> {
        let store = self.store.read(cx);
        let room = store.room(room_id)?;
        let settings = store.settings();
        let context = aaacord_state::alerts::AlertContext {
            self_id: store.workspace().id(),
            app_focused,
            room_active: self.chrome.room.as_ref() == Some(room_id),
            ping,
        };
        if !alerts::AlertManager::should_alert(settings, store.layout(), room, post, context) {
            return None;
        }
        let mut payload = alerts::format_alert(
            settings,
            &room.group_name,
            Some(&room.label()),
            post.nickname.as_ref().unwrap_or(&post.author),
            &post.text,
            ping.is_some(),
        );
        payload.room_id = Some(room_id.clone());
        if settings.show_preview {
            let seed: &str =
                if !store.workspace().is_demo() || &*post.user_id == aaacord_types::DEMO_ID {
                    &post.user_id
                } else {
                    &post.author
                };
            payload.author_color = Some(crate::art::index(seed));
            if !store.workspace().is_demo() && settings.avatars {
                let guild = room.channel.guild_id.as_deref();
                let own = guild.and_then(|guild| {
                    let member = store.workspace().group(guild)?.member(&post.user_id)?;
                    crate::face::in_server(guild, &member.id, &member.guild_avatar)
                });
                let face = own.or_else(|| {
                    post.avatar
                        .as_deref()
                        .and_then(|avatar| crate::face::account(&post.user_id, avatar))
                });
                payload.face = face;
            }
        }
        Some(payload)
    }

    pub(super) fn dispatch_alert(
        &mut self,
        settings: &Settings,
        room_is_some: bool,
        payload: alerts::AlertPayload,
        cx: &mut Context<Self>,
    ) {
        let planned =
            self.alerts
                .plan_alert(settings, room_is_some, &payload, std::time::Instant::now());
        if planned.flash {
            let main = self.voice.main;
            cx.defer(move |cx| {
                let _ = main.update(cx, |_, window, _| frame::flash_taskbar(window, 3));
            });
        }
        if let Some(cue) = planned.play_cue {
            let cue_settings = aaacord_voice::cues::CueSettings::from(settings);
            let dnd = settings.presence == aaacord_types::UserStatus::DoNotDisturb;
            let deafened = self
                .voice
                .center
                .read(cx)
                .snapshot()
                .call
                .as_ref()
                .is_some_and(|c| c.deafened);
            if let Some(sound) =
                aaacord_voice::cues::resolve(cue, false, dnd, deafened, &cue_settings)
            {
                self.play_sound(Some(sound), false, cx);
            }
        }
        if let Some((title, text)) = planned.balloon {
            self.notify_system(title, text, payload.room_id.clone(), cx);
        }
        if planned.toast {
            let note = toast::Note {
                payload,
                corner: settings.popup_corner,
            };
            self.show_toast(note, cx);
        }
    }

    /// A notification of the system's own: a tray balloon, or on Linux the desktop's.
    fn notify_system(
        &mut self,
        title: String,
        text: String,
        room: Option<Id>,
        cx: &mut Context<Self>,
    ) {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (room, cx);
            self.tray.show_balloon(&title, &text);
        }
        #[cfg(target_os = "linux")]
        self.notify_desktop(title, text, room, cx);
    }

    /// Draws the caption as focused or not, for screenshots that never have focus.
    pub fn assume_active(&mut self, active: bool) {
        self.active = Some(active);
    }

    pub fn store(&self) -> &Entity<Store> {
        &self.store
    }

    /// The conversation in front, for benchmarks and tests.
    pub fn conversation(&self) -> Option<&Entity<Conversation>> {
        self.chrome
            .room
            .as_deref()
            .and_then(|room| self.rooms.get(room))
            .map(|views| &views.conversation)
    }

    /// How many rooms have views.
    pub fn cached_rooms(&self) -> usize {
        self.rooms.len()
    }

    /// Types into the sidebar's filter box.
    pub fn filter(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.focus_filter(window, cx);
            sidebar.set_filter(text, window, cx);
        });
    }

    /// Supplies a pluggable QR sign-in runner (e.g., for offline tests or `NetQrRunner`).
    /// Never starts QR sign-in automatically; only runs on explicit button click.
    pub fn set_qr_runner(&mut self, runner: std::sync::Arc<dyn aaacord_session::QrRunner>) {
        self.qr_runner = Some(runner);
    }

    /// Shows the line in the status bar.
    pub fn tell(&mut self, text: impl Into<SharedString>, cx: &mut Context<Self>) {
        let text = text.into();
        self.status.update(cx, |status, cx| status.tell(text, cx));
    }

    /// Linux reads the saved accounts off the UI thread, as the keyring may first ask to be
    /// unlocked. The window is up meanwhile.
    pub fn await_saved_accounts(&mut self, cx: &mut Context<Self>) {
        self.awaiting_accounts = true;
        self.tell("Unlocking saved accounts…", cx);
    }

    /// What startup does with saved accounts, once they are here.
    fn saved_accounts_read(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if !std::mem::take(&mut self.awaiting_accounts) {
            return;
        }
        self.drop_notice(cx);
        let store = self.store.read(cx);
        // Signing in meanwhile wins.
        if store.controller_state() != aaacord_session::ControllerState::Offline
            || self.signin_view().is_some()
        {
            return;
        }
        let live = store.live();
        let error = live.accounts_notice.clone();
        let auto = crate::live::startup_account(&live.accounts, store.settings()).cloned();
        let saved = live.accounts.iter().any(|slot| slot.session_key.is_some());
        if let Some(slot) = auto
            && let Some(token) = slot.session_key
        {
            let _ = self.store.update(cx, |s, cx| {
                s.live_connect(token, slot.name, Some(slot.id.to_string()), cx)
            });
        } else if saved {
            self.tell("Offline · Open Accounts to connect a saved account.", cx);
        } else {
            self.open_signin(SignInMode::Startup, window, cx);
            if let Some(error) = error
                && let Some(view) = self.signin_view()
            {
                view.update(cx, |view, cx| {
                    view.set_email_status(error, StatusTone::Error, cx);
                });
            }
        }
    }

    /// Records the window's size and maximised state, when the settings ask for that.
    pub fn remember_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        let settings = self.store.read(cx).settings();
        if !settings.remember_size {
            return;
        }
        let size = self.restore.size;
        let width = f32::from(size.width).round() as i32;
        let height = f32::from(size.height).round() as i32;
        let maximized = window.is_maximized();
        if (
            settings.window_width,
            settings.window_height,
            settings.maximized,
        ) != (width, height, maximized)
        {
            self.store.update(cx, |store, cx| {
                store.configure(cx, |settings| {
                    settings.window_width = width;
                    settings.window_height = height;
                    settings.maximized = maximized;
                });
            });
        }
    }

    /// Remembers the window and writes settings; call before the window goes away.
    pub fn close(&mut self, window: &Window, cx: &mut Context<Self>) {
        self.remember_window(window, cx);
        // A failed write at exit has nowhere to be reported; the previous file stays.
        let _ = self.store.update(cx, |store, _| store.save_now());
    }

    fn store_changed(
        &mut self,
        store: &Entity<Store>,
        event: &StoreEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            StoreEvent::Settings => {
                let settings = store.read(cx).settings().clone();
                if theme(cx).window_transparent() != settings.is_window_transparent() {
                    window.set_background_appearance(if settings.is_window_transparent() {
                        gpui::WindowBackgroundAppearance::Transparent
                    } else {
                        gpui::WindowBackgroundAppearance::Opaque
                    });
                }
                theme::apply(cx, &settings);
                crate::media::allow_icons(!store.read(cx).is_offline(), !settings.low_data, cx);
                self.sync_wallpaper(window, cx);
                frame::set_topmost(window, settings.topmost);
                self.sync_tray(window, cx);
                self.sync_idle_watcher(cx);
                #[cfg(target_os = "linux")]
                self.sync_background_talk(cx);
                self.sync_global_hotkeys(cx);
                self.sync(window, cx);
                self.sync_notifications(cx);
                cx.notify();
            }
            StoreEvent::Tabs | StoreEvent::Sidebar => {
                self.sync(window, cx);
                self.sync_notifications(cx);
            }
            StoreEvent::Reveal { room, .. } => {
                if self.chrome.room.as_ref() != Some(room) {
                    self.open(room.clone(), cx);
                }
            }
            StoreEvent::Accounts => {
                self.sync_account_button(cx);
                self.sync_idle_watcher(cx);
                cx.notify();
            }
            StoreEvent::AccountsLoaded => {
                self.sync_account_button(cx);
                self.saved_accounts_read(window, cx);
                cx.notify();
            }
            StoreEvent::Social => {
                self.sync_social_views(cx);
                self.sync_self_profile(window, cx);
                self.sync_profile_popout(window, cx);
                cx.notify();
            }
            StoreEvent::FirstSendRequired => {
                self.show_first_send_dialog(window, cx);
            }
            StoreEvent::OpenUrl(url) => {
                self.confirm_open_url(url, window, cx);
            }
            StoreEvent::AuthUpdated => {
                self.sync_auth_overlay(window, cx);
            }
            StoreEvent::ServerAnswer => {
                self.take_server_answers(window, cx);
            }
            StoreEvent::SearchReady => {
                if let Some(overlays::ModalOverlay::Search(view, _)) = &self.modal {
                    let model = overlays::search_model(
                        self.store.read(cx),
                        crate::tools::SearchArea::Server,
                    );
                    view.update(cx, |v, cx| v.replace_model(model, cx));
                }
            }
            StoreEvent::ProfileReady(user_id) => {
                self.sync_self_profile(window, cx);
                if let Some((view, _)) = &self.profile_popout
                    && view.read(cx).model().user.id == *user_id
                {
                    let guild_id = self
                        .store
                        .read(cx)
                        .workspace()
                        .current()
                        .and_then(|r| r.channel.guild_id.clone());
                    let model =
                        overlays::profile_model(self.store.read(cx), user_id, guild_id.as_deref());
                    view.update(cx, |v, cx| v.set_model(model, window, cx));
                }
            }
            StoreEvent::ThreadsReady(_) => {
                self.sync_thread_bar(window, cx);
                if let Some(room) = self.chrome.room.clone() {
                    self.forums.remove(&room);
                    self.sync_forum_view(&room, window, cx);
                }
                cx.notify();
            }
            StoreEvent::Alert { room, post, ping } => {
                let focused = window.is_window_active();
                if self.interactive
                    && let Some(payload) = self.alert_for(room, post, *ping, focused, cx)
                {
                    let settings = store.read(cx).settings().clone();
                    self.dispatch_alert(&settings, true, payload, cx);
                }
            }
            StoreEvent::LiveStatus => {
                self.sync_idle_watcher(cx);
                // News from the session replaces what we said ourselves, such as "Signing in…".
                self.drop_notice(cx);
                self.show_visible_rooms(cx);
            }
            // Its messages, or a new one, have arrived in front of the reader.
            StoreEvent::Messages { room, change } if self.chrome.room.as_ref() == Some(room) => {
                let new = match change {
                    crate::store::MessageChange::Reset => true,
                    // Following by hand leaves a new message below the others.
                    crate::store::MessageChange::Added(_) => {
                        store.read(cx).settings().follow
                            != aaacord_state::settings::FollowNew::Manual
                    }
                    _ => false,
                };
                if new {
                    self.note_seen(window, cx);
                }
            }
            // Panes and embedded views handle these themselves.
            StoreEvent::Messages { .. }
            | StoreEvent::Composer(_)
            | StoreEvent::Members(_)
            | StoreEvent::Typing(_)
            | StoreEvent::GifsReady
            | StoreEvent::CommandsReady
            | StoreEvent::CommandChoices
            | StoreEvent::CommandModal(_)
            | StoreEvent::ModalSent { .. }
            | StoreEvent::Pins(_)
            | StoreEvent::MessageLog => {}
        }
    }

    /// Marks the room in front read if the reader can see its newest message.
    fn note_seen(&mut self, window: &Window, cx: &mut Context<Self>) {
        if !self.interactive || !window.is_window_active() || self.chrome.page {
            return;
        }
        let Some(room) = self.chrome.room.clone() else {
            return;
        };
        let store = self.store.read(cx);
        let loaded = store.room(&room).is_some_and(|r| r.loaded && r.at_latest);
        let at_end = self.rooms.get(&room).is_some_and(|views| {
            let list = views.conversation.read(cx).list();
            list.read(cx).at_end()
        });
        if !loaded || !at_end || store.workspace().is_demo() {
            return;
        }
        self.store.update(cx, |store, cx| {
            if store.seen(&room, cx) {
                cx.emit(StoreEvent::Sidebar);
            }
        });
    }

    /// Brings the shell up to date with the store: the room in front, its views and title.
    fn sync(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let chrome = Chrome::of(self.store.read(cx));
        let switched = chrome.room != self.chrome.room;
        let prev_room = self.chrome.room.clone();
        if let Some(room) = chrome.room.clone().filter(|_| !chrome.page) {
            let is_forum =
                self.store.read(cx).room(&room).is_some_and(|r| {
                    matches!(r.channel.kind, RoomKind::Forum | RoomKind::MediaForum)
                });
            if is_forum {
                self.sync_forum_view(&room, window, cx);
            } else {
                self.show_room(&room, window, cx);
            }
        }
        if chrome.members && chrome.member_list && self.members.is_none() {
            let store = self.store.clone();
            let list = cx.new(|cx| Members::new(store, window, cx));
            let sub = cx.subscribe_in(
                &list,
                window,
                |this, _, event: &MembersEvent, window, cx| match event {
                    MembersEvent::Notice(text) => this.tell(text.clone(), cx),
                    MembersEvent::Profile(user_id) => {
                        this.open_profile(user_id.clone(), window, cx);
                    }
                },
            );
            self._subscriptions.push(sub);
            self.members = Some(list);
        }
        if switched {
            let store = self.store.read(cx);
            self.rooms.retain(|id| store.room(id).is_some());
            self.voice.tab = None;
        }
        if chrome != self.chrome {
            if chrome.title != self.chrome.title {
                window.set_window_title(&chrome.title);
            }
            self.chrome = chrome;
            self.ensure_page_views(window, cx);
            self.sync_thread_bar(window, cx);
            self.sync_account_button(cx);
            self.sync_pinned_indicator(cx);
            cx.notify();
        } else {
            self.ensure_page_views(window, cx);
            self.sync_thread_bar(window, cx);
        }
        if switched {
            if let Some(new_primary) = self.chrome.room.clone()
                && self.tiling.contains_room(&new_primary)
            {
                let replacement = prev_room.filter(|p| self.store.read(cx).room(p).is_some());
                let mut deduped = false;
                self.store.update(cx, |store, cx| {
                    store.edit([], cx, |_, layout| {
                        deduped = self.tiling.dedupe_against_primary(
                            &new_primary,
                            replacement.as_ref(),
                            layout,
                        );
                    });
                });
                if deduped {
                    self.sync_splits(window, cx);
                }
            }
            self.focus_room(window, cx);
            self.drop_notice(cx);
            self.store.update(cx, |store, _| store.clear_live_notice());
        }
        self.show_visible_rooms(cx);
    }

    /// Clears our own status text, except a wallpaper problem that still needs attention.
    fn drop_notice(&mut self, cx: &mut Context<Self>) {
        if self
            .status
            .read(cx)
            .notice()
            .is_some_and(|text| text != background::LOAD_FAILED)
        {
            self.status.update(cx, |status, cx| status.clear_notice(cx));
        }
    }

    /// Has the conversations on screen load their messages.
    fn show_visible_rooms(&mut self, cx: &mut Context<Self>) {
        let mut rooms: Vec<Id> = self.chrome.room.iter().cloned().collect();
        for slot in [&self.tiling.secondary, &self.tiling.tertiary]
            .into_iter()
            .flatten()
        {
            if let tiling::TileContent::Room(id) = &slot.content
                && !rooms.contains(id)
            {
                rooms.push(id.clone());
            }
        }
        self.store
            .update(cx, |store, cx| store.show_rooms(rooms, cx));
    }

    fn build_room_views(
        &mut self,
        room: &Id,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> RoomViews {
        let store = self.store.clone();
        let status = self.status.clone();
        let is_demo = store.read(cx).workspace().is_demo();
        let voice_center = self.voice.center.clone();
        let conversation = cx.new(|cx| Conversation::new(store.clone(), room.clone(), window, cx));
        let conv_sub = cx.subscribe_in(
            &conversation,
            window,
            move |this, _, event: &ConversationEvent, window, cx| match event {
                ConversationEvent::Profile(user_id) => {
                    this.open_profile(user_id.clone(), window, cx);
                }
                ConversationEvent::OpenLightbox {
                    items,
                    index,
                    revealed,
                } => {
                    this.open_lightbox(items.clone(), *index, revealed.clone(), window, cx);
                }
                ConversationEvent::FavoriteGif(gif) => {
                    this.favorite_gif(gif, cx);
                }
                ConversationEvent::OpenMediaLibrary => {
                    this.open_media_library(window, cx);
                }
                ConversationEvent::Notice(text) => this.tell(text.clone(), cx),
                ConversationEvent::ReachedEnd => this.note_seen(window, cx),
                ConversationEvent::Link(Link::Channel(id)) => {
                    let id = Id::from(id.as_ref());
                    if this.store.read(cx).room(&id).is_some() {
                        this.open(id, cx);
                    } else {
                        this.tell("This account can’t access that channel.", cx);
                    }
                }
                _ => {}
            },
        );
        let composer = cx.new(|cx| {
            let mut comp = Composer::new(store.clone(), room.clone(), window, cx);
            if !is_demo {
                comp.set_sink(std::rc::Rc::new(LiveSink));
            }
            comp.set_calls(voice_center.clone(), cx);
            comp
        });
        let comp_sub = cx.subscribe(&composer, move |_, _, event: &ComposerEvent, cx| {
            let ComposerEvent::Notice(text) = event;
            status.update(cx, |status, cx| status.tell(text.clone(), cx));
        });
        let notices = conv_sub;
        self._subscriptions.push(comp_sub);
        RoomViews {
            conversation,
            composer,
            _notices: notices,
        }
    }

    pub(super) fn sync_splits(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.update_split_flag();
        let slots = [
            self.tiling.secondary.as_ref().map(|s| s.content.clone()),
            self.tiling.tertiary.as_ref().map(|s| s.content.clone()),
        ];
        for (idx, content) in slots.iter().enumerate() {
            match content {
                Some(tiling::TileContent::Room(id)) => {
                    let matches = self.split_rooms[idx]
                        .as_ref()
                        .is_some_and(|(existing, _)| existing == id);
                    if !matches {
                        let view = if id.as_ref() == FRIENDS_ID {
                            let (v, sub) = self.build_friends_view(window, cx);
                            SplitView::Friends(v, sub)
                        } else if id.as_ref() == NOTIFICATIONS_ID {
                            let (v, sub) = self.build_notifications_view(window, cx);
                            SplitView::Notifications(v, sub)
                        } else if let Some((v, sub)) = self.build_forum_view(id, window, cx) {
                            SplitView::Forum(v, sub)
                        } else {
                            SplitView::Chat(self.build_room_views(id, window, cx))
                        };
                        self.split_rooms[idx] = Some((id.clone(), view));
                    }
                }
                _ => {
                    self.split_rooms[idx] = None;
                }
            }
        }
        if self.tiling.contains_tools() {
            if self.tools_dock.is_none() {
                let dock = cx.new(|_| tiling::ToolsDock::new());
                let sub = cx.subscribe_in(&dock, window, |this, _, cmd: &Cmd, window, cx| {
                    this.run(cmd.clone(), window, cx)
                });
                self.tools_dock = Some((dock, sub));
            }
            if let Some((dock, _)) = &self.tools_dock {
                let store = self.store.read(cx);
                let has_room = store.workspace().current().is_some_and(|r| !r.is_page());
                let has_threads = store.workspace().current().is_some_and(header::has_threads);
                let sharing = self
                    .voice
                    .sharing_view
                    .borrow()
                    .as_ref()
                    .and_then(WeakEntity::upgrade);
                let state = voice::menu_state(store, self.voice.center.read(cx), sharing.is_some());
                dock.update(cx, |dock, cx| {
                    dock.set_context(has_room, has_threads, state, cx)
                });
            }
        } else {
            self.tools_dock = None;
        }
        self.show_visible_rooms(cx);
    }

    fn show_room(&mut self, room: &Id, window: &mut Window, cx: &mut Context<Self>) {
        if self.rooms.get(room).is_some() {
            self.rooms.show(room, || unreachable!());
            return;
        }
        let views = self.build_room_views(room, window, cx);
        self.rooms.show(room, || views);
    }

    /// Puts the caret in the message box, unless the filter box is being typed in or the
    /// window is inactive.
    fn focus_room(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.sidebar.read(cx).filter_focused(window, cx) {
            return;
        }
        if !window.is_window_active() {
            window.focus(&self.focus, cx);
            return;
        }
        let composer = self
            .chrome
            .room
            .as_deref()
            .and_then(|room| self.rooms.get(room))
            .map(|views| views.composer.clone());
        match composer {
            Some(composer) if !self.chrome.page => {
                composer.update(cx, |composer, cx| composer.focus(window, cx));
            }
            _ => window.focus(&self.focus, cx),
        }
    }

    fn sidebar_event(
        &mut self,
        _: &Entity<Sidebar>,
        event: &SidebarEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            SidebarEvent::Do(command) => self.run(command.clone(), window, cx),
            SidebarEvent::Menu {
                row,
                rows,
                position,
            } => {
                let mut table = Table::default();
                let store = self.store.read(cx);
                let center = self.voice.center.read(cx);
                let joinable = store
                    .room(&row.id)
                    .is_some_and(|room| call_actions::can_switch(center, room));
                let entries = commands::row_menu(
                    row,
                    rows,
                    store.settings(),
                    store.workspace(),
                    store.layout(),
                    joinable,
                    &mut table,
                );
                self.open_menu(entries, table, *position, window, cx);
            }
            SidebarEvent::Drop {
                source,
                target,
                after,
            } => self.drop_row(source, target, *after, cx),
            SidebarEvent::Leave => {
                window.focus(&self.focus, cx);
                self.focus_room(window, cx);
            }
            SidebarEvent::OpenSelfProfile => self.open_self_profile(window, cx),
        }
    }

    fn open_menu(
        &mut self,
        entries: Vec<crate::ui::MenuEntry>,
        table: Table,
        position: gpui::Point<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if entries.is_empty() {
            return;
        }
        let menu = open_context_menu(entries, position, window, cx);
        let events = cx.subscribe_in(&menu, window, |this, _, event, window, cx| {
            let command = match event {
                MenuEvent::Activate(id) => this
                    .context
                    .as_ref()
                    .and_then(|(_, table, _)| table.get(id)),
                MenuEvent::Dismiss => None,
                MenuEvent::Sideways(_) => return,
            };
            this.context = None;
            if let Some(command) = command {
                this.run(command, window, cx);
            }
            cx.notify();
        });
        self.context = Some((menu, table, events));
        cx.notify();
    }

    fn key_down(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        // A dialog closes itself on Escape. This is for when the control that had the
        // keyboard is gone and the window has it.
        if self.modal.is_some()
            && self.prompt.is_none()
            && self.context.is_none()
            && event.keystroke.key == "escape"
            && !event.keystroke.modifiers.modified()
        {
            cx.stop_propagation();
            self.dismiss_modal(window, cx);
            return;
        }
        // Menus and dialogs own the keyboard while they are up.
        if self.context.is_some()
            || self.prompt.is_some()
            || self.modal.is_some()
            || self.account_menu.is_some()
            || self.self_profile.is_some()
            || self.profile_popout.is_some()
            || self.menu.read(cx).open_index().is_some()
        {
            return;
        }
        let typing = window
            .context_stack()
            .iter()
            .any(|context| context.contains("Input"));
        let command = self
            .held
            .press(self.store.read(cx).settings(), &event.keystroke, typing);
        if let Some(command) = command {
            cx.stop_propagation();
            window.prevent_default();
            // A held shortcut toggles a call control once.
            if event.is_held
                && matches!(
                    command,
                    Command::Run(
                        Action::MuteVoice
                            | Action::DeafenVoice
                            | Action::ShareScreen
                            | Action::CallDetails
                    )
                )
            {
                return;
            }
            let command = match command {
                Command::SelectTab(at) => Cmd::SelectTab(at),
                Command::Run(action) => Cmd::Run(action),
            };
            self.run(command, window, cx);
        }
    }

    fn key_up(&mut self, event: &KeyUpEvent, _: &mut Window, _: &mut Context<Self>) {
        self.held.release(&event.keystroke);
    }

    fn menu_row(&self, cx: &App) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(MENU_ROW))
            .bg(if theme(cx).window_transparent() {
                theme(cx).surface(c.bar)
            } else {
                c.bar
            })
            .border_b_1()
            .border_color(c.line)
            .pl(px(1.))
            .child(self.menu.clone())
            .child(div().flex_1())
            .when(
                !self.chrome.status
                    && self.wallpaper.is_some()
                    && self.status.read(cx).notice() == Some(background::LOAD_FAILED),
                |this| {
                    this.child(
                        div()
                            .pr(px(10.))
                            .text_color(c.faint)
                            .child(background::LOAD_FAILED),
                    )
                },
            )
            .child(div().pr(px(4.)).child(self.account_button.clone()))
    }

    /// The middle of the window when no channel is in front.
    fn placeholder(&self, cx: &App) -> impl IntoElement + use<> {
        let c = theme(cx).colors;
        let store = self.store.read(cx);
        let text: SharedString = match store.workspace().current() {
            Some(page) => format!("{} isn’t available yet.", page.label()).into(),
            None => {
                let chord = aaacord_state::shortcuts::Action::Switch.chord(store.settings());
                format!("Open a channel or direct message with {chord}").into()
            }
        };
        div()
            .flex()
            .flex_1()
            .items_center()
            .justify_center()
            .px(px(16.))
            .when(theme(cx).translucent(), |this| {
                this.bg(theme(cx).surface(c.base))
            })
            .text_color(c.faint)
            .child(text)
    }
}

/// A sibling pane that keeps its last frame until it is notified.
fn cached(
    view: impl Into<AnyView>,
    size: impl FnOnce(StyleRefinement) -> StyleRefinement,
) -> impl IntoElement {
    view.into().cached(size(StyleRefinement::default()))
}

impl Render for Shell {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let c = theme(cx).colors;
        let chrome = self.chrome.clone();
        let members = chrome.members && chrome.member_list;
        let width = f32::from(window.viewport_size().width);
        let (member_width, widest) =
            pane_widths(width, chrome.sidebar, members, chrome.minimal_members);
        let side = self
            .dragged
            .unwrap_or(chrome.sidebar_width as f32)
            .min(widest);
        let views = chrome
            .room
            .as_deref()
            .filter(|_| !chrome.page)
            .and_then(|room| self.rooms.get(room));
        let forum_view = chrome
            .room
            .as_deref()
            .filter(|_| !chrome.page)
            .and_then(|room| self.forums.get(room))
            .map(|(v, _)| v.clone());
        let page_view = match chrome.room.as_deref() {
            Some(FRIENDS_ID) => self
                .friends_view
                .as_ref()
                .map(|(v, _)| v.clone().into_any_element()),
            Some(NOTIFICATIONS_ID) => self
                .notifications_view
                .as_ref()
                .map(|(v, _)| v.clone().into_any_element()),
            _ => None,
        };
        let thread_bar = self.thread_bar.as_ref().map(|(b, _)| b.clone());

        // A pane docked as a tab stands in for the conversation.
        let tab_pane = self.tab_pane(cx);
        let dock_tabs = self.dock_tabs(cx);
        let room_shown = tab_pane.is_none();

        let column = div()
            .flex()
            .flex_col()
            .flex_1()
            .size_full()
            .min_w_0()
            .min_h_0()
            .when(chrome.tabs || !dock_tabs.is_empty(), |this| {
                this.child(
                    div()
                        .flex()
                        .flex_none()
                        .items_center()
                        .h(px(TAB_BAR))
                        .child(
                            div().flex_1().min_w_0().h_full().children(
                                chrome
                                    .tabs
                                    .then(|| cached(self.tabs.clone(), |style| style.size_full())),
                            ),
                        )
                        .children(dock_tabs),
                )
            })
            // Zero height until someone calls.
            .child(self.voice.ring.clone())
            .when(
                room_shown && (views.is_some() || forum_view.is_some()),
                |this| {
                    this.child(
                        div()
                            .flex()
                            .flex_none()
                            .w_full()
                            .h(px(header::HEIGHT))
                            .child(cached(self.header.clone(), |style| style.size_full())),
                    )
                },
            )
            .when_some(
                thread_bar.filter(|_| room_shown && views.is_some()),
                |this, bar| this.child(div().flex_none().child(bar)),
            )
            .when(room_shown && views.is_some(), |this| {
                this.child(self.voice.stage.clone())
            })
            // With the sidebar hidden its call widget is gone, so the bar stands in.
            .when(!chrome.sidebar, |this| this.child(self.voice.bar.clone()))
            .map(|this| {
                if let Some(pane) = tab_pane {
                    this.child(div().flex().flex_col().flex_1().min_h_0().child(pane))
                } else if let Some(page) = page_view {
                    this.child(div().flex().flex_col().flex_1().min_h_0().child(page))
                } else if let Some(forum) = forum_view {
                    this.child(div().flex().flex_col().flex_1().min_h_0().child(forum))
                } else if let Some(views) = views {
                    this.child(
                        div()
                            .flex()
                            .flex_col()
                            .flex_1()
                            .min_h_0()
                            .child(cached(views.conversation.clone(), |style| {
                                style.size_full()
                            })),
                    )
                    // Its height follows the draft, so it is laid out every frame.
                    .child(views.composer.clone())
                } else {
                    this.child(self.placeholder(cx))
                }
            });

        let viewport_h = f32::from(window.viewport_size().height);
        let ws_w = (width
            - if chrome.sidebar { side + SPLITTER } else { 0. }
            - if members { member_width } else { 0. })
        .max(tiling::MIN_PANE_WIDTH);
        let update_bar = self.update_bar(cx);
        let update_height = if update_bar.is_some() { UPDATE_ROW } else { 0. };
        let ws_h = (viewport_h
            - MENU_ROW
            - update_height
            - if chrome.status { status::HEIGHT } else { 0. })
        .max(tiling::MIN_PANE_HEIGHT);

        let toast = self
            .toast
            .view()
            .zip(self.toast.corner())
            .map(|(view, corner)| {
                let caption_h = if window.is_fullscreen() {
                    0.
                } else {
                    frame::CAPTION
                };
                let top_inset = MENU_ROW + update_height;
                let bottom_inset = if chrome.status { status::HEIGHT } else { 0. };
                let viewport = window.viewport_size();
                let area = gpui::Bounds::new(
                    gpui::point(px(0.), px(caption_h + top_inset)),
                    gpui::size(
                        viewport.width,
                        (viewport.height - px(caption_h + top_inset + bottom_inset)).max(px(1.)),
                    ),
                );
                let bounds = toast::card_bounds(area, alerts::ToastView::size(theme(cx)), corner);
                (view, bounds)
            });

        let build_tile = |slot_idx: usize,
                          slot: Option<&tiling::TileSlot>,
                          this: &Shell,
                          cx: &mut Context<Self>|
         -> Option<AnyElement> {
            let slot = slot?;
            let tertiary = slot_idx == 1;
            let weak_swap = cx.entity().downgrade();
            let weak_axis = cx.entity().downgrade();
            let weak_close = cx.entity().downgrade();
            let close_content = slot.content.clone();
            let (title, swap_cb, body): (SharedString, Option<crate::ui::Activate>, AnyElement) =
                match &slot.content {
                    tiling::TileContent::Room(room_id) => {
                        let (_, view) = this.split_rooms[slot_idx].as_ref()?;
                        let label = this
                            .store
                            .read(cx)
                            .room(room_id)
                            .map(|r| r.label().to_string())
                            .unwrap_or_else(|| room_id.to_string());
                        let body =
                            match view {
                                SplitView::Chat(views) => div()
                                    .flex()
                                    .flex_col()
                                    .size_full()
                                    .min_w_0()
                                    .min_h_0()
                                    .child(div().flex().flex_col().flex_1().min_h_0().child(
                                        cached(views.conversation.clone(), |s| s.size_full()),
                                    ))
                                    .child(views.composer.clone())
                                    .into_any_element(),
                                SplitView::Friends(v, _) => v.clone().into_any_element(),
                                SplitView::Notifications(v, _) => v.clone().into_any_element(),
                                SplitView::Forum(v, _) => v.clone().into_any_element(),
                            };
                        let swap: crate::ui::Activate = Rc::new(move |window, cx| {
                            let _ = weak_swap.update(cx, |shell, cx| {
                                shell.swap_split_pane(tertiary, window, cx);
                            });
                        });
                        (label.into(), Some(swap), body)
                    }
                    tiling::TileContent::Tools => {
                        let (dock, _) = this.tools_dock.as_ref()?;
                        ("Tools".into(), None, dock.clone().into_any_element())
                    }
                    tiling::TileContent::Mixer => {
                        let view = this.docked_tool_view(&slot.content)?;
                        ("Voice mixer".into(), None, view.into_any_element())
                    }
                    tiling::TileContent::Viewer => {
                        let view = this.docked_tool_view(&slot.content)?;
                        ("Streams".into(), None, view.into_any_element())
                    }
                };
            let tile_id = if tertiary {
                "split-tile-2"
            } else {
                "split-tile-1"
            };
            let close_label = match &slot.content {
                tiling::TileContent::Mixer => "Close mixer",
                tiling::TileContent::Viewer => "Stop watching",
                tiling::TileContent::Tools => "Close tools",
                tiling::TileContent::Room(_) => "Close split",
            };
            let (axis_label, axis_glyph) = if slot.below {
                ("Move split right", crate::icons::glyph::CHEVRON_RIGHT)
            } else {
                ("Move split below", crate::icons::glyph::DOWN)
            };
            let toggle_axis: crate::ui::Activate = Rc::new(move |window, cx| {
                let _ = weak_axis.update(cx, |shell, cx| {
                    shell.toggle_split_axis(tertiary, window, cx);
                });
            });
            Some(tiling::render_tile_frame(
                tile_id,
                tiling::TileChrome {
                    title,
                    swap_label: Some("Swap with primary pane"),
                    toggle_axis: Some((axis_label, axis_glyph, toggle_axis)),
                    close_label,
                    body,
                },
                swap_cb,
                move |window, cx| {
                    let _ = weak_close.update(cx, |shell, cx| match close_content {
                        tiling::TileContent::Mixer => shell.close_mixer(cx),
                        tiling::TileContent::Viewer => shell.close_viewer(false, cx),
                        _ => shell.close_split_slot(tertiary, window, cx),
                    });
                },
                cx,
            ))
        };
        let secondary_el = build_tile(0, self.tiling.secondary.as_ref(), self, cx);
        let tertiary_el = build_tile(1, self.tiling.tertiary.as_ref(), self, cx);

        let drag1 = cx.entity().downgrade();
        let drag2 = cx.entity().downgrade();
        let drag_rel = cx.entity().downgrade();
        let drop_tab = cx.entity().downgrade();
        let drag_left = if chrome.sidebar { side + SPLITTER } else { 0. };
        let drag_top = MENU_ROW;
        let below1 = self.tiling.secondary.as_ref().is_some_and(|s| s.below);
        let below2 = self.tiling.tertiary.as_ref().is_some_and(|s| s.below);
        let axis1 = if below1 { ws_h } else { ws_w };
        let axis2 = if below2 { ws_h } else { ws_w };

        let tiled = tiling::render_tiled_workspace(
            column.into_any_element(),
            secondary_el,
            tertiary_el,
            &self.tiling,
            move |delta, _, cx| {
                let _ = drag1.update(cx, |this, cx| {
                    let mut layout = this.store.read(cx).layout().clone();
                    this.tiling
                        .drag_by_pixels(1, f32::from(delta), axis1, &mut layout);
                    cx.notify();
                });
            },
            move |delta, _, cx| {
                let _ = drag2.update(cx, |this, cx| {
                    let mut layout = this.store.read(cx).layout().clone();
                    this.tiling
                        .drag_by_pixels(2, f32::from(delta), axis2, &mut layout);
                    cx.notify();
                });
            },
            move |_, cx| {
                let _ = drag_rel.update(cx, |this, cx| {
                    let (f1, f2) = (this.tiling.fraction1, this.tiling.fraction2);
                    this.store.update(cx, |store, cx| {
                        store.edit([], cx, |_, layout| {
                            layout.split_fraction = f1;
                            layout.split_fraction2 = f2;
                        });
                    });
                });
            },
            cx,
        );
        let center = div()
            .id("workspace-drop")
            .flex()
            .flex_1()
            .min_w_0()
            .h_full()
            .bg(theme(cx).backing(c.base))
            .on_drag_move::<DragTab>(cx.listener(
                move |this, event: &gpui::DragMoveEvent<DragTab>, _, cx| {
                    let local_x = f32::from(event.event.position.x) - drag_left;
                    let local_y = f32::from(event.event.position.y) - drag_top;
                    let zone = tiling::tile_zone(local_x, local_y, ws_w, ws_h, false);
                    if this.tiling.set_drag_zone(zone) {
                        cx.notify();
                    }
                },
            ))
            .on_drop::<DragTab>(move |dragged, window, cx| {
                let _ = drop_tab.update(cx, |this, cx| {
                    let zone = this.tiling.drag_zone;
                    this.tiling.set_drag_zone(None);
                    match zone {
                        Some(tiling::TileZone::Right) => {
                            this.split_room(dragged.0.clone(), false, window, cx);
                        }
                        Some(tiling::TileZone::Below) => {
                            this.split_room(dragged.0.clone(), true, window, cx);
                        }
                        _ => this.run(Cmd::Open(dragged.0.clone()), window, cx),
                    }
                    cx.notify();
                });
            })
            .child(tiled);

        let entity = cx.entity().downgrade();
        let released = entity.clone();
        let start = side;
        let body = div()
            .flex()
            .flex_1()
            .min_h_0()
            .when(chrome.sidebar, |this| {
                this.child(
                    div()
                        .flex_none()
                        .w(px(side))
                        .h_full()
                        .child(cached(self.sidebar.clone(), |style| style.size_full())),
                )
                .child(
                    Splitter::new(
                        "sidebar-splitter",
                        "Resize sidebar",
                        Axis::Horizontal,
                        move |delta, _, cx| {
                            let _ = entity.update(cx, |this, cx| {
                                let width = this.dragged.unwrap_or(start) + f32::from(delta);
                                this.dragged = Some(width.clamp(165., widest));
                                cx.notify();
                            });
                        },
                    )
                    .on_release(move |_, cx| {
                        let _ = released.update(cx, |this, cx| {
                            if let Some(width) = this.dragged.take() {
                                this.store.update(cx, |store, cx| {
                                    store.configure(cx, |settings| {
                                        settings.sidebar = f64::from(width)
                                    });
                                });
                            }
                        });
                    })
                    .thickness(px(SPLITTER)),
                )
            })
            .child(center)
            .when_some(self.members.clone().filter(|_| members), |this, list| {
                this.child(
                    div()
                        .flex_none()
                        .w(px(member_width))
                        .h_full()
                        .border_l_1()
                        .border_color(c.line)
                        .child(cached(list, |style| style.size_full())),
                )
            });

        let dismiss_self = cx.entity().downgrade();
        let content = div()
            .relative()
            .flex()
            .flex_col()
            .size_full()
            .when(theme(cx).has_wallpaper(), |this| {
                this.when_some(self.wallpaper_image(), |this, image| {
                    this.child(
                        gpui::img(gpui::ImageSource::Render(image))
                            .absolute()
                            .top_0()
                            .left_0()
                            .size_full()
                            .opacity(theme(cx).wallpaper_alpha())
                            .object_fit(gpui::ObjectFit::Cover),
                    )
                })
            })
            .child(self.menu_row(cx))
            .children(update_bar)
            .child(body)
            .when(chrome.status, |this| {
                this.child(
                    div()
                        .flex_none()
                        .h(px(status::HEIGHT))
                        .child(cached(self.status.clone(), |style| style.size_full())),
                )
            })
            .when_some(self.context.as_ref(), |this, (menu, ..)| {
                this.child(context_menu_layer(menu, cx))
            })
            .when_some(self.account_menu.as_ref(), |this, (menu, _)| {
                this.child(self.render_account_menu(menu, width, cx))
            })
            .when_some(self.self_profile.as_ref(), |this, (view, _)| {
                this.child(self_profile_popover(
                    view,
                    gpui::point(px(6.), px((viewport_h - 44.).max(60.))),
                    move |_, cx| {
                        let _ = dismiss_self.update(cx, |shell, cx| {
                            shell.self_profile = None;
                            cx.notify();
                        });
                    },
                ))
            })
            .when_some(self.profile_popout.as_ref(), |this, (view, _)| {
                this.child(self.render_profile_popout(view, width, cx))
            })
            .when_some(self.modal.as_ref(), |this, modal| {
                this.child(self.render_modal_overlay(modal, window.viewport_size(), cx))
            })
            .when_some(self.prompt.as_ref(), |this, prompt| {
                this.child(prompt.dialog.clone())
            })
            .when_some(toast, |this, (toast_view, bounds)| {
                this.child(
                    gpui::deferred(
                        gpui::anchored().position(bounds.origin).child(
                            div()
                                .id("toast-overlay")
                                .debug_selector(|| "toast-overlay".into())
                                .w(bounds.size.width)
                                .h(bounds.size.height)
                                .occlude()
                                .shadow_lg()
                                .child(toast_view),
                        ),
                    )
                    .with_priority(3),
                )
            });

        let scale = window.scale_factor();
        let mut frame = Frame::new(chrome.title, &self.focus, content)
            .transparent(theme(cx).window_transparent())
            .icon(art::icon(cx, (16. * scale).round() as u32));
        if let Some(active) = self.active {
            frame = frame.active(active);
        }
        div()
            .size_full()
            // The talk key is taken on the way down, before any box or menu sees it.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, window, cx| {
                if this.talk_down(event, cx) {
                    cx.stop_propagation();
                    window.prevent_default();
                    return;
                }
                if this.capturing_key(cx) {
                    return;
                }
                let typing = window
                    .context_stack()
                    .iter()
                    .any(|context| context.contains("Input"));
                if let Some(action) = this.voice_held.press_voice(
                    this.store.read(cx).settings(),
                    &event.keystroke,
                    typing,
                ) {
                    cx.stop_propagation();
                    window.prevent_default();
                    if !event.is_held && !this.hotkeys.has_backend() {
                        this.voice_action(action, cx);
                    }
                }
            }))
            .capture_key_up(cx.listener(|this, event: &KeyUpEvent, _, cx| {
                this.voice_held.release(&event.keystroke);
                this.talk_up(&event.keystroke.key, cx);
            }))
            .on_modifiers_changed(cx.listener(|this, _, _, cx| this.talk_modifiers(cx)))
            .on_key_down(cx.listener(Self::key_down))
            .on_key_up(cx.listener(Self::key_up))
            .child(frame)
    }
}
