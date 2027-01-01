//! Carries out commands from shortcuts, menus and panes.

use super::{
    Addons, AddonsEvent, Cmd, MessageLogWindow, PinnedWindow, Preferences, PreferencesEvent, Shell,
    pinned::PinnedEvent,
    preferences::Page,
    tiling::TileContent,
    voice::{Pane, Spec},
};
use crate::{
    calls::actions,
    social::NotificationsTab,
    store::{MessageChange, StoreEvent},
    ui::{Button, ButtonKind, Dialog, DialogButton, DialogEvent},
    updater::{
        self, InstallKind, UpdateError,
        github::{self, Update},
    },
};
use aaacord_state::{
    Layout, Room, Settings, Workspace,
    settings::{self as stored, ServerGroup},
    shortcuts::Action,
    sidebar::{self, Row, RowKind},
    workspace::{DM_GROUP_ID, FAVORITES_ID},
};
use aaacord_types::{FRIENDS_ID, Id};
use gpui::{
    App, AppContext as _, ClipboardItem, Context, Entity, InteractiveElement as _, IntoElement,
    ParentElement as _, Styled as _, Subscription, Window, div, prelude::FluentBuilder as _, px,
};
use gpui_component::input::{InputEvent, InputState};

pub(super) struct Prompt {
    pub(super) dialog: Entity<Dialog>,
    _events: Vec<Subscription>,
}

/// What the text entered in a prompt is for.
#[derive(Clone, Debug)]
enum Purpose {
    Nothing,
    Update,
    NewGroup(Option<Id>),
    Rename(Id),
    Letter(Id),
    ImportLegacy(std::path::PathBuf),
}

impl Shell {
    /// Shows a room or page in its tab. Also marks it read, as looking at it does.
    pub fn open(&mut self, id: Id, cx: &mut Context<Self>) {
        self.visit(cx, move |space, layout| space.open(&id, layout));
    }

    /// Runs a change that may bring another room to the front, then marks that room read.
    fn visit(
        &mut self,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Workspace, &mut Layout) -> bool,
    ) {
        self.store.update(cx, |store, cx| {
            let changed = store.edit([], cx, change);
            if !changed {
                return;
            }
            let current = store.workspace().current_id().cloned();
            let unread = current.filter(|room| store.is_unread(room));
            let read = unread.is_some_and(|id| store.mark_read(&[id], false, cx));
            store.sync_tabs();
            cx.emit(StoreEvent::Tabs);
            if read {
                cx.emit(StoreEvent::Sidebar);
            }
        });
    }

    fn edit(
        &mut self,
        event: StoreEvent,
        cx: &mut Context<Self>,
        change: impl FnOnce(&mut Workspace, &mut Layout),
    ) {
        self.store
            .update(cx, |store, cx| store.edit([event], cx, change));
    }

    fn configure(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        self.store
            .update(cx, |store, cx| store.configure(cx, change));
    }

    /// Shows the conversation again in place of a pane docked as a tab.
    pub(super) fn leave_tab_pane(&mut self, cx: &mut Context<Self>) {
        if self.voice.tab.take().is_some() {
            cx.notify();
        }
    }

    pub fn run(&mut self, command: Cmd, window: &mut Window, cx: &mut Context<Self>) {
        match command {
            Cmd::Run(action) => self.action(action, window, cx),
            Cmd::JoinVoice(room) => self.join_voice(room, window, cx),
            Cmd::LeaveCall => {
                actions::leave(&self.voice.center, cx);
            }
            Cmd::Watch(owner) => self.watch_stream(owner, cx),
            Cmd::VoiceSettings => self.open_voice_settings(cx),
            Cmd::SelectTab(at) => {
                self.leave_tab_pane(cx);
                if let Some(id) = self.store.read(cx).workspace().tabs().get(at).cloned() {
                    self.open(id, cx);
                }
            }
            Cmd::Open(id) => {
                self.leave_tab_pane(cx);
                self.open(id, cx);
                // A click on a row or tab moved focus there; the message box wants it.
                self.focus_room(window, cx);
            }
            Cmd::Close(id) => self.visit(cx, |space, layout| space.close(&id, layout)),
            Cmd::CloseOthers(id) => self.visit(cx, |space, layout| {
                space.close_others(&id, layout);
                true
            }),
            Cmd::CloseRight(id) => self.visit(cx, |space, layout| {
                space.close_to_right(&id, layout);
                true
            }),
            Cmd::ShiftTab(id, step) => {
                self.edit(StoreEvent::Tabs, cx, |space, _| {
                    space.move_tab(&id, step);
                });
            }
            // A page is always in the sidebar and has no place among the favorites.
            Cmd::ToggleStar(id) if Room::is_page_id(&id) => {}
            Cmd::ToggleStar(id) => {
                self.edit(StoreEvent::Sidebar, cx, |_, layout| {
                    layout.toggle_star(&id);
                });
            }
            Cmd::MarkRead(id) => self.mark_read(vec![id], cx),
            Cmd::MarkGroup(group) => {
                let store = self.store.read(cx);
                let rooms = if &*group == FAVORITES_ID {
                    store.layout().stars.iter().cloned().collect()
                } else {
                    store
                        .workspace()
                        .group(&group)
                        .map_or_else(Vec::new, |group| group.rooms.clone())
                };
                self.mark_read(rooms, cx);
            }
            Cmd::MarkAll => {
                let rooms = self
                    .store
                    .read(cx)
                    .workspace()
                    .rooms()
                    .map(|room| room.channel.id.clone())
                    .collect();
                self.mark_read(rooms, cx);
            }
            Cmd::CopyId(id) => {
                cx.write_to_clipboard(ClipboardItem::new_string(id.to_string()));
                self.tell("Channel ID copied", cx);
            }
            Cmd::ToggleFold(id) => {
                self.edit(StoreEvent::Sidebar, cx, |space, layout| {
                    let folded = layout.toggle_folded(&id);
                    // Remember which servers were opened, so signing in leaves them so.
                    if folded {
                        layout.servers.shift_remove(&id);
                    } else if space.group(&id).is_some() {
                        layout.servers.insert(id);
                    }
                });
            }
            Cmd::Step(row, delta) => self.step_row(&row, delta, cx),
            Cmd::FavoriteServer(id) => {
                self.edit(StoreEvent::Sidebar, cx, |_, layout| {
                    sidebar::toggle_favorite_server(layout, &id);
                });
            }
            Cmd::ToggleMute(id) => {
                self.edit(StoreEvent::Sidebar, cx, |_, layout| {
                    if !layout.muted.shift_remove(&id) {
                        layout.muted.insert(id);
                    }
                });
            }
            Cmd::NewGroup(server) => {
                self.ask("New group", "", Purpose::NewGroup(server), window, cx)
            }
            Cmd::AssignGroup { server, group } => self.groups(cx, |list| {
                stored::assign_server(list, &server, &group);
            }),
            Cmd::Ungroup(server) => self.groups(cx, |list| {
                stored::remove_server(list, &server);
            }),
            Cmd::RenameGroup(id) => {
                let name = self.group_field(&id, |group| group.name.clone(), cx);
                self.ask("Rename group", &name, Purpose::Rename(id), window, cx);
            }
            Cmd::LetterGroup(id) => {
                let letter = self.group_field(&id, |group| group.letter.clone(), cx);
                self.ask(
                    "Change letter or icon",
                    &letter,
                    Purpose::Letter(id),
                    window,
                    cx,
                );
            }
            Cmd::ColorGroup(id, color) => self.groups(cx, |list| {
                // Palette colors are always valid.
                let _ = stored::set_group_color(list, &id, color);
            }),
            Cmd::StepGroup(id, delta) => self.groups(cx, |list| {
                stored::move_group(list, &id, delta);
            }),
            Cmd::DeleteGroup(id) => self.groups(cx, |list| {
                stored::delete_group(list, &id);
            }),
            Cmd::ToggleTabBar => self.configure(cx, |s| s.show_tabs = !s.show_tabs),
            Cmd::ToggleTopmost => self.configure(cx, |s| s.topmost = !s.topmost),
            Cmd::Pins => self.open_pinned(cx),
            Cmd::OpenAddons => self.open_addons(cx),
            Cmd::OpenMessageLog => self.open_message_log(cx),
            Cmd::SplitRight(room) => {
                let target = room.or_else(|| self.store.read(cx).workspace().current_id().cloned());
                if let Some(id) = target {
                    self.split_room(id, false, window, cx);
                } else {
                    self.tell("Choose a channel to split first.", cx);
                }
            }
            Cmd::SplitBelow(room) => {
                let target = room.or_else(|| self.store.read(cx).workspace().current_id().cloned());
                if let Some(id) = target {
                    self.split_room(id, true, window, cx);
                } else {
                    self.tell("Choose a channel to split first.", cx);
                }
            }
            Cmd::DockTools { below } => self.dock_tools(below, window, cx),
            Cmd::CloseSplit => {
                let tertiary = self.tiling.tertiary.is_some();
                self.close_split_slot(tertiary, window, cx);
            }
            Cmd::ImportLegacySettings => self.prompt_import_legacy_settings(window, cx),
            Cmd::OpenSearch => {
                self.open_search(crate::tools::SearchArea::LoadedMessages, window, cx)
            }
            Cmd::OpenFriends => {
                self.open(Id::from(FRIENDS_ID), cx);
            }
            Cmd::OpenNotifications => {
                self.open(Id::from(aaacord_types::NOTIFICATIONS_ID), cx);
            }
            Cmd::OpenSelfProfile => self.open_self_profile(window, cx),
            Cmd::OpenAccounts => self.open_accounts(window, cx),
            Cmd::OpenSignIn => self.open_signin(crate::signin::SignInMode::AddAccount, window, cx),
            Cmd::OpenJoinServer => self.open_join_server(window, cx),
            Cmd::OpenLeaveServer(guild_id) => self.open_leave_server(guild_id, cx),
            Cmd::OpenServerNickname(guild_id) => self.open_server_nickname(guild_id, window, cx),
            Cmd::OpenCreateInvite(guild_id) => self.open_create_invite(guild_id, window, cx),
            Cmd::ToggleThreads => self.open_threads(window, cx),
            Cmd::OpenCreateThread => self.open_create_thread(window, cx),
            Cmd::LoadOlder => {
                if let Some(id) = self.chrome.room.clone() {
                    self.store.update(cx, |store, cx| {
                        store.live_load_history(&id, true, cx);
                    });
                }
            }
            Cmd::OpenProfile(user_id) => self.open_profile(user_id, window, cx),
            Cmd::Exit => {
                self.exiting = true;
                self.release_tray();
                self.close(window, cx);
                cx.quit();
            }
            Cmd::CheckForUpdates => self.check_for_updates(true, window, cx),
            Cmd::About => self.show(
                "About",
                format!(
                    "Houki {} ({})\n\nAn independent Discord client. Discord may restrict \
                     accounts that use unofficial clients.",
                    env!("CARGO_PKG_VERSION"),
                    self.updates.kind.summary()
                ),
                window,
                cx,
            ),
        }
    }

    fn action(&mut self, action: Action, window: &mut Window, cx: &mut Context<Self>) {
        let current = self.store.read(cx).workspace().current_id().cloned();
        match action {
            Action::Switch | Action::NewTab => {
                if !self.store.read(cx).settings().show_sidebar {
                    self.configure(cx, |settings| settings.show_sidebar = true);
                }
                self.sidebar
                    .update(cx, |sidebar, cx| sidebar.focus_filter(window, cx));
            }
            Action::NextTab => self.visit(cx, |space, layout| space.cycle(1, layout)),
            Action::PrevTab => self.visit(cx, |space, layout| space.cycle(-1, layout)),
            Action::CloseTab => {
                if let Some(id) = current {
                    self.visit(cx, |space, layout| space.close(&id, layout));
                }
            }
            Action::Reopen => self.visit(cx, |space, layout| space.reopen(layout)),
            Action::Back => self.visit(cx, |space, layout| space.navigate(-1, layout)),
            Action::Forward => self.visit(cx, |space, layout| space.navigate(1, layout)),
            Action::Star => {
                if let Some(id) = current {
                    self.run(Cmd::ToggleStar(id), window, cx);
                }
            }
            Action::Attach => {
                let composer = current
                    .as_deref()
                    .and_then(|room| self.rooms.get(room))
                    .map(|views| views.composer.clone());
                if let Some(composer) = composer {
                    composer.update(cx, |composer, cx| composer.attach(window, cx));
                }
            }
            Action::ToggleMembers => {
                self.configure(cx, |s| s.show_member_list = !s.show_member_list)
            }
            Action::ToggleSidebar => self.configure(cx, |s| s.show_sidebar = !s.show_sidebar),
            Action::ToggleStatus => self.configure(cx, |s| s.show_status = !s.show_status),
            Action::Bigger | Action::Smaller => {
                let step = if action == Action::Bigger { 1 } else { -1 };
                let size = (self.store.read(cx).settings().size + step).clamp(10, 24);
                self.configure(cx, |settings| settings.size = size);
                self.tell(format!("Text size {size} px"), cx);
            }
            Action::MarkChannel => {
                if let Some(id) = current {
                    self.mark_read(vec![id], cx);
                }
            }
            Action::Theme | Action::Preferences => self.open_preferences(cx),
            Action::Help => {
                let settings = self.store.read(cx).settings();
                let lines: Vec<String> = Action::ALL
                    .iter()
                    .filter_map(|action| {
                        let chord = action.chord(settings);
                        (!chord.is_empty()).then(|| format!("{chord}  —  {}", action.label()))
                    })
                    .collect();
                self.show("Keyboard shortcuts", lines.join("\n"), window, cx);
            }
            Action::Find => self.open_search(crate::tools::SearchArea::LoadedMessages, window, cx),
            Action::Bookmarks => self.open_notifications(NotificationsTab::Bookmarks, window, cx),
            Action::Inbox => self.open_notifications(NotificationsTab::Activity, window, cx),
            Action::Refresh => {
                if let Some(id) = current {
                    self.store.update(cx, |store, cx| {
                        store.live_load_history(&id, false, cx);
                    });
                }
            }
            Action::Explore => {
                self.tell(format!("{} is not ported yet", action.label()), cx);
            }
            Action::MuteVoice | Action::DeafenVoice | Action::ShareScreen | Action::CallDetails => {
                self.voice_action(action, cx)
            }
        }
    }

    fn mark_read(&mut self, rooms: Vec<Id>, cx: &mut Context<Self>) {
        self.store.update(cx, |store, cx| {
            store.mark_read(&rooms, true, cx);
            cx.emit(StoreEvent::Sidebar);
        });
    }

    fn step_row(&mut self, row: &Row, delta: isize, cx: &mut Context<Self>) {
        self.edit(StoreEvent::Sidebar, cx, |space, layout| match row.kind {
            RowKind::Section { .. } if row.is_server() => {
                sidebar::move_server(space, layout, &row.id, delta);
            }
            RowKind::Channel { kind } if kind.is_dm() => {
                sidebar::move_dm(space, layout, &row.id, delta);
            }
            RowKind::Channel { .. }
                if row
                    .group_id
                    .as_deref()
                    .is_some_and(|g| !matches!(g, DM_GROUP_ID | FAVORITES_ID)) =>
            {
                sidebar::move_channel(space, layout, &row.id, delta);
            }
            _ => {}
        });
    }

    /// Completes a drag in the sidebar.
    pub(super) fn drop_row(
        &mut self,
        source: &Row,
        target: &Row,
        after: bool,
        cx: &mut Context<Self>,
    ) {
        let store = self.store.read(cx);
        // The rules read the whole settings and the workspace together, which the store
        // only lends apart, so they run on a copy and the new order is copied back.
        let mut settings = store.settings().clone();
        if sidebar::drop_row(&mut settings, store.workspace(), source, target, after).is_none() {
            return;
        }
        let account = store.workspace().id().clone();
        let Some(moved) = settings.profiles.shift_remove(&*account) else {
            return;
        };
        self.edit(StoreEvent::Sidebar, cx, |_, layout| *layout = moved);
    }

    fn groups(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Vec<ServerGroup>)) {
        let account = self.store.read(cx).workspace().id().clone();
        self.configure(cx, |settings| change(settings.server_groups_mut(&account)));
    }

    fn group_field(
        &self,
        id: &str,
        field: impl FnOnce(&ServerGroup) -> String,
        cx: &Context<Self>,
    ) -> String {
        let store = self.store.read(cx);
        store
            .settings()
            .server_groups_of(store.workspace().id())
            .iter()
            .find(|group| &*group.id == id)
            .map(field)
            .unwrap_or_default()
    }

    /// A message with one button.
    fn show(
        &mut self,
        title: &'static str,
        message: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let buttons = vec![DialogButton::new("ok", "OK", ButtonKind::Primary)];
        let dialog = cx.new(|cx| Dialog::new(title, message, buttons, 0, window, cx));
        self.hold(dialog, None, Purpose::Nothing, window, cx);
    }

    /// Asks for one line of text.
    fn ask(
        &mut self,
        title: &'static str,
        value: &str,
        purpose: Purpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let value = value.to_string();
        let input = cx.new(|cx| InputState::new(window, cx).default_value(value));
        let buttons = vec![
            DialogButton::new("ok", "Save", ButtonKind::Primary),
            DialogButton::new("cancel", "Cancel", ButtonKind::Normal),
        ];
        let field = input.clone();
        let dialog = cx
            .new(|cx| Dialog::new(title, "", buttons, 0, window, cx).with_input(field, window, cx));
        self.hold(dialog, Some(input), purpose, window, cx);
    }

    fn hold(
        &mut self,
        dialog: Entity<Dialog>,
        input: Option<Entity<InputState>>,
        purpose: Purpose,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let (field, done) = (input.clone(), purpose.clone());
        let mut events = vec![cx.subscribe_in(
            &dialog,
            window,
            move |this, _, event: &DialogEvent, window, cx| {
                if matches!(done, Purpose::Update) {
                    this.dismiss(window, cx);
                    match event.0.as_deref() {
                        Some("update") => this.download_update(window, cx),
                        Some("notes") => this.release_notes(window, cx),
                        _ => this.defer_update(cx),
                    }
                    return;
                }
                if event.0.as_deref() == Some("ok") {
                    let text = field.as_ref().map(|field| field.read(cx).value());
                    this.answer(&done, text.as_deref().unwrap_or_default(), cx);
                }
                this.dismiss(window, cx);
            },
        )];
        if let Some(input) = input {
            events.push(cx.subscribe_in(
                &input,
                window,
                move |this, input, event: &InputEvent, window, cx| {
                    if matches!(event, InputEvent::PressEnter { .. }) {
                        let text = input.read(cx).value();
                        this.answer(&purpose, &text, cx);
                        this.dismiss(window, cx);
                    }
                },
            ));
        }
        self.prompt = Some(Prompt {
            dialog,
            _events: events,
        });
        cx.notify();
    }

    fn dismiss(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.prompt = None;
        window.focus(&self.focus, cx);
        self.focus_room(window, cx);
        cx.notify();
    }

    fn answer(&mut self, purpose: &Purpose, text: &str, cx: &mut Context<Self>) {
        match purpose {
            Purpose::Nothing | Purpose::Update => {}
            Purpose::NewGroup(server) => self.groups(cx, |list| {
                stored::create_group(list, text, server.as_deref());
            }),
            Purpose::Rename(id) => self.groups(cx, |list| {
                stored::rename_group(list, id, text);
            }),
            Purpose::Letter(id) => {
                let mut refused = None;
                self.groups(cx, |list| {
                    refused = stored::set_group_letter(list, id, text).err();
                });
                if let Some(reason) = refused {
                    self.tell(reason, cx);
                }
            }
            Purpose::ImportLegacy(path) => {
                let mut outcome = None;
                self.store.update(cx, |store, cx| {
                    store.configure(cx, |settings| {
                        outcome = Some(settings.import_from(path));
                    });
                });
                match outcome {
                    Some(Ok(report)) => self.tell(
                        format!(
                            "Imported {} profile(s), {} server group(s), {} shortcut(s), {} favorite emoji.",
                            report.profiles,
                            report.server_groups,
                            report.shortcuts,
                            report.emoji_favorites
                        ),
                        cx,
                    ),
                    Some(Err(err)) => self.tell(format!("Could not import settings: {err}"), cx),
                    None => {}
                }
            }
        }
    }

    /// Opens Preferences in its own window, or brings it forward.
    fn open_preferences(&mut self, cx: &mut Context<Self>) {
        self.show_preferences(None, cx);
    }

    /// The gear of the mixer and call widget, and "Voice & video settings…".
    pub(super) fn open_voice_settings(&mut self, cx: &mut Context<Self>) {
        self.show_preferences(Some(Page::Voice), cx);
    }

    /// Tools > Add-ons….
    pub(super) fn open_addons(&mut self, cx: &mut Context<Self>) {
        self.show_addons(None, cx);
    }

    /// Opens the Add-ons window or brings it forward, on one add-on if named.
    fn show_addons(&mut self, addon: Option<&'static str>, cx: &mut Context<Self>) {
        if let Pane::Window { window, view, .. } = &self.addons
            && let Some(view) = view.upgrade()
        {
            let window = *window;
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    window.activate_window();
                    if let Some(addon) = addon {
                        view.update(cx, |view, cx| view.show(addon, window, cx));
                    }
                });
            });
            return;
        }
        if matches!(self.addons, Pane::Opening(_)) {
            return;
        }
        let store = self.store.clone();
        let interactive = self.interactive;
        self.addons = Pane::Opening(0);
        self.spawn_window(
            Spec {
                title: "Add-ons - Houki".into(),
                framed: false,
                size: (660., 500.),
                min: (480., 360.),
                escape_closes: false,
                topmost: false,
            },
            move |window, cx| {
                cx.new(|cx| {
                    let mut view = Addons::new(store, window, cx);
                    if interactive {
                        view.enable_native_image_picker();
                    }
                    if let Some(addon) = addon {
                        view.show(addon, window, cx);
                    }
                    view
                })
            },
            |this, window, view, cx| {
                if let Some(entity) = view.upgrade() {
                    cx.subscribe(&entity, |this, _, event: &AddonsEvent, cx| match event {
                        AddonsEvent::OpenMessageLog => this.open_message_log(cx),
                        AddonsEvent::ReloadBackground => {
                            this.in_main(cx, Self::reload_wallpaper);
                        }
                    })
                    .detach();
                }
                this.addons = Pane::Window { window, view };
            },
            cx,
        );
    }

    fn show_preferences(&mut self, page: Option<Page>, cx: &mut Context<Self>) {
        if let Pane::Window { window, view, .. } = &self.preferences
            && let Some(view) = view.upgrade()
        {
            let window = *window;
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, cx| {
                    window.activate_window();
                    if let Some(page) = page {
                        view.update(cx, |view, cx| view.show_page(page, window, cx));
                    }
                });
            });
            return;
        }
        if matches!(self.preferences, Pane::Opening(_)) {
            return;
        }
        let target = page.unwrap_or(Page::Appearance);
        let store = self.store.clone();
        self.preferences = Pane::Opening(0);
        self.spawn_window(
            Spec {
                title: "Preferences - Houki".into(),
                framed: false,
                size: (706., 580.),
                min: (655., 390.),
                escape_closes: false,
                topmost: false,
            },
            move |window, cx| {
                cx.new(|cx| {
                    let mut view = Preferences::new(store, window, cx);
                    view.show_page(target, window, cx);
                    view
                })
            },
            |this, window, view, cx| {
                if let Some(entity) = view.upgrade() {
                    cx.subscribe(
                        &entity,
                        |this, _, event: &PreferencesEvent, cx| match event {
                            PreferencesEvent::OpenAddons => this.open_addons(cx),
                            PreferencesEvent::TestAlert(settings) => {
                                let payload = super::alerts::format_alert(
                                    settings,
                                    "Houki",
                                    None,
                                    "Houki",
                                    "Test notification",
                                    false,
                                );
                                this.dispatch_alert(settings, false, payload, cx);
                            }
                            PreferencesEvent::PreviewSound {
                                choice,
                                fallback,
                                volume,
                            } => {
                                this.preview_sound(choice, *fallback, *volume, cx);
                            }
                            PreferencesEvent::ImportLegacySettings
                            | PreferencesEvent::CheckForUpdates => {
                                let updates = matches!(event, PreferencesEvent::CheckForUpdates);
                                let main = this.voice.main;
                                let weak = cx.weak_entity();
                                cx.defer(move |cx| {
                                    let _ = main.update(cx, |_, window, cx| {
                                        let _ = weak.update(cx, |shell, cx| {
                                            if updates {
                                                shell.check_for_updates(true, window, cx);
                                            } else {
                                                shell.prompt_import_legacy_settings(window, cx);
                                            }
                                        });
                                        window.activate_window();
                                    });
                                });
                            }
                        },
                    )
                    .detach();
                }
                this.preferences = Pane::Window { window, view };
            },
            cx,
        );
    }

    /// Opens the pinned messages pop-out window for the active room, or retargets and
    /// activates the existing window if one is already open.
    pub(super) fn open_pinned(&mut self, cx: &mut Context<Self>) {
        let room_id = {
            let store = self.store.read(cx);
            store
                .workspace()
                .current()
                .filter(|room| !room.is_page())
                .map(|room| room.channel.id.clone())
        };
        let Some(room_id) = room_id else {
            self.tell("Open a channel to see its pinned messages.", cx);
            return;
        };
        if let Pane::Window { window, view, .. } = &self.pinned
            && let Some(view) = view.upgrade()
        {
            let window = *window;
            let next = room_id.clone();
            view.update(cx, |view, cx| view.set_room(next, cx));
            self.sync_pinned_indicator(cx);
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| window.activate_window());
            });
            return;
        }
        if matches!(self.pinned, Pane::Opening(_)) {
            return;
        }
        let store = self.store.clone();
        let initial = room_id.clone();
        self.pinned = Pane::Opening(0);
        self.spawn_window(
            Spec {
                title: "Pinned messages - Houki".into(),
                framed: false,
                size: (440., 520.),
                min: (320., 260.),
                escape_closes: true,
                topmost: false,
            },
            move |window, cx| cx.new(|cx| PinnedWindow::new(store, initial, window, cx)),
            |this, window, view, cx| {
                if let Some(entity) = view.upgrade() {
                    cx.subscribe(&entity, |this, _, event: &PinnedEvent, cx| match event {
                        PinnedEvent::Jump { room, message } => {
                            let (room, message) = (room.clone(), message.clone());
                            if this.chrome.room.as_ref() != Some(&room) {
                                this.open(room.clone(), cx);
                            }
                            this.store
                                .update(cx, |store, cx| store.reveal(&room, &message, cx));
                            let main = this.voice.main;
                            cx.defer(move |cx| {
                                let _ = main.update(cx, |_, window, _| window.activate_window());
                            });
                        }
                        PinnedEvent::Unpin { room, message } => {
                            let (room, message) = (room.clone(), message.clone());
                            this.store.update(cx, |store, cx| {
                                if store.workspace().is_demo() {
                                    store.edit(
                                        [StoreEvent::Messages {
                                            room: room.clone(),
                                            change: MessageChange::Updated(message.clone()),
                                        }],
                                        cx,
                                        |space, _| {
                                            if let Some(r) = space.room_mut(&room)
                                                && let Some(slot) =
                                                    r.messages.iter_mut().find(|p| p.id == message)
                                            {
                                                let mut updated = (**slot).clone();
                                                updated.pinned = false;
                                                *slot = std::sync::Arc::new(updated);
                                            }
                                        },
                                    );
                                } else {
                                    store.live_set_pin(&room, &message, false, cx);
                                }
                            });
                        }
                    })
                    .detach();
                }
                this.pinned = Pane::Window { window, view };
                this.sync_pinned_indicator(cx);
            },
            cx,
        );
    }

    pub(super) fn sync_pinned_indicator(&mut self, cx: &mut Context<Self>) {
        let open_for_current = match (&self.pinned, &self.chrome.room) {
            (Pane::Window { view, .. }, Some(current)) => view
                .upgrade()
                .is_some_and(|view| view.read(cx).room() == current),
            _ => false,
        };
        self.header
            .update(cx, |header, cx| header.set_pins_open(open_for_current, cx));
    }

    pub(super) fn open_message_log(&mut self, cx: &mut Context<Self>) {
        if !self.store.read(cx).settings().message_log {
            self.show_addons(Some("message-logger"), cx);
            return;
        }
        if let Pane::Window { window, view, .. } = &self.message_log
            && view.upgrade().is_some()
        {
            let window = *window;
            cx.defer(move |cx| {
                let _ = window.update(cx, |_, window, _| window.activate_window());
            });
            return;
        }
        if matches!(self.message_log, Pane::Opening(_)) {
            return;
        }
        let store = self.store.clone();
        self.message_log = Pane::Opening(0);
        self.spawn_window(
            Spec {
                title: "Message log - Houki".into(),
                framed: false,
                size: (500., 430.),
                min: (286., 200.),
                escape_closes: true,
                topmost: false,
            },
            move |window, cx| cx.new(|cx| MessageLogWindow::new(store, window, cx)),
            |this, window, view, _| {
                this.message_log = Pane::Window { window, view };
            },
            cx,
        );
    }

    pub(super) fn prompt_import_legacy_settings(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(path) = aaacord_state::settings::legacy_settings_path() else {
            self.tell("Could not locate LOCALAPPDATA for 0.10.0 settings.", cx);
            return;
        };
        let message = format!(
            "Read preferences, shortcuts, and layout from {}? The 0.10.0 file will only be read \
             and never modified.",
            path.display()
        );
        let buttons = vec![
            DialogButton::new("ok", "Import", ButtonKind::Primary),
            DialogButton::new("cancel", "Cancel", ButtonKind::Normal),
        ];
        let dialog =
            cx.new(|cx| Dialog::new("Import 0.10.0 settings", message, buttons, 0, window, cx));
        self.hold(dialog, None, Purpose::ImportLegacy(path), window, cx);
    }

    pub(super) fn handle_displaced_tile(
        &mut self,
        replaced: Option<TileContent>,
        cx: &mut Context<Self>,
    ) {
        if let Some(content @ (TileContent::Mixer | TileContent::Viewer)) = replaced {
            self.move_docked_tool_to_tab(content, cx);
        }
    }

    pub(super) fn split_room(
        &mut self,
        room: Id,
        below: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.leave_tab_pane(cx);
        let mut replaced = None;
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                let outcome = self.tiling.split_room(room, below, layout);
                replaced = outcome.replaced;
            });
        });
        self.handle_displaced_tile(replaced, cx);
        self.sync_splits(window, cx);
        cx.notify();
    }

    pub(super) fn dock_tools(&mut self, below: bool, window: &mut Window, cx: &mut Context<Self>) {
        self.leave_tab_pane(cx);
        let mut replaced = None;
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                replaced = self.tiling.dock_tools(below, layout);
            });
        });
        self.handle_displaced_tile(replaced, cx);
        self.sync_splits(window, cx);
        cx.notify();
    }

    pub(super) fn close_split_slot(
        &mut self,
        tertiary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let mut closed = None;
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                closed = self.tiling.close_slot(tertiary, layout);
            });
        });
        match closed {
            Some(TileContent::Mixer) => self.close_mixer(cx),
            Some(TileContent::Viewer) => self.close_viewer(false, cx),
            _ => {}
        }
        self.sync_splits(window, cx);
        cx.notify();
    }

    pub(super) fn toggle_split_axis(
        &mut self,
        tertiary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                let slot = if tertiary {
                    self.tiling.tertiary.as_mut()
                } else {
                    self.tiling.secondary.as_mut()
                };
                if let Some(slot) = slot {
                    slot.below = !slot.below;
                    self.tiling.normalize(layout);
                }
            });
        });
        self.sync_splits(window, cx);
        cx.notify();
    }

    pub(super) fn swap_split_pane(
        &mut self,
        tertiary: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let Some(current) = self.chrome.room.clone() else {
            return;
        };
        let mut next_primary = None;
        self.store.update(cx, |store, cx| {
            store.edit([], cx, |_, layout| {
                next_primary = self.tiling.swap_with_primary(tertiary, &current, layout);
            });
        });
        if let Some(target) = next_primary {
            self.open(target, cx);
        }
        self.sync_splits(window, cx);
        cx.notify();
    }
}

pub(super) struct Updates {
    kind: InstallKind,
    checked: bool,
    checking: bool,
    manual: bool,
    available: Option<Update>,
    progress: Option<String>,
}

impl Updates {
    pub(super) fn new() -> Self {
        Self {
            kind: InstallKind::current(),
            checked: false,
            checking: false,
            manual: false,
            available: None,
            progress: None,
        }
    }
}

// Run only for the lifetime of one request on GPUI's background executor.
// reqwest needs a Tokio reactor, including before a user signs in.
fn run_update<T>(future: impl Future<Output = Result<T, UpdateError>>) -> Result<T, UpdateError> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?
        .block_on(future)
}

impl Shell {
    #[cfg(test)]
    pub(super) fn set_updater_for_test(&mut self, kind: InstallKind) {
        self.updates.kind = kind;
    }

    fn auto_check_enabled(&self, cx: &App) -> bool {
        let store = self.store.read(cx);
        !self.updates.checked
            && !store.is_offline()
            && store.settings().check_for_updates.0
            && self.updates.kind.supports_auto_check()
    }

    /// Run once, when the interactive window opens.
    pub(super) fn start_updates(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(message) = updater::take_failure() {
            self.show("Update failed", message.to_owned(), window, cx);
        }
        let kind = self.updates.kind.clone();
        cx.background_spawn(async move { updater::sweep(&kind) })
            .detach();
        self.schedule_update_check(window, cx);
    }

    fn schedule_update_check(&self, window: &mut Window, cx: &mut Context<Self>) {
        if !self.auto_check_enabled(cx) {
            return;
        }
        let delay = cx
            .background_executor()
            .timer(std::time::Duration::from_secs(3));
        cx.spawn_in(window, async move |this, cx| {
            delay.await;
            let _ = this.update_in(cx, |this, window, cx| {
                if this.auto_check_enabled(cx) && !this.exiting {
                    this.check_for_updates(false, window, cx);
                }
            });
        })
        .detach();
    }

    fn check_for_updates(&mut self, manual: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.store.read(cx).is_offline() {
            if manual {
                self.show("Updates", UpdateError::Offline.to_string(), window, cx);
            }
            return;
        }
        if self.updates.progress.is_some() {
            return;
        }
        self.updates.manual |= manual;
        if self.updates.checking {
            return;
        }
        self.updates.checked = true;
        self.updates.checking = true;
        self.updates.available = None;
        if manual {
            self.tell("Checking for updates…", cx);
        }
        cx.notify();
        let guard = self.store.read(cx).guard().clone();
        let kind = self.updates.kind.clone();
        let task = cx.background_spawn(async move { run_update(github::check(&guard, &kind)) });
        cx.spawn_in(window, async move |this, cx| {
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.updates.checking = false;
                let manual = std::mem::take(&mut this.updates.manual);
                if manual {
                    this.status.update(cx, |s, cx| s.clear_notice(cx));
                }
                match result {
                    Ok(Some(update)) => {
                        this.updates.available = Some(update);
                        if manual {
                            this.offer_update(window, cx);
                        }
                    }
                    Ok(None) if manual => {
                        this.show("Updates", "Houki is up to date.".into(), window, cx)
                    }
                    Err(error) if manual => {
                        this.show("Update failed", error.to_string(), window, cx)
                    }
                    _ => {}
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn offer_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(update) = &self.updates.available else {
            return;
        };
        let mut message = format!("Houki {} is available.", update.version);
        if let Some(reason) = update.unavailable_reason {
            message.push_str(&format!("\n{reason}"));
        }
        let mut buttons = vec![DialogButton::new("later", "Later", ButtonKind::Normal)];
        if update.download.is_some() {
            buttons.push(DialogButton::new(
                "notes",
                "Release notes",
                ButtonKind::Normal,
            ));
            buttons.push(DialogButton::new(
                "update",
                "Update & restart",
                ButtonKind::Primary,
            ));
        } else {
            buttons.push(DialogButton::new(
                "notes",
                "Open releases",
                ButtonKind::Primary,
            ));
        }
        let dialog = cx.new(|cx| Dialog::new("Update available", message, buttons, 0, window, cx));
        self.hold(dialog, None, Purpose::Update, window, cx);
    }

    fn release_notes(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(url) = self.updates.available.as_ref().map(|u| u.url.clone()) {
            self.confirm_open_url(&url, window, cx);
        }
    }

    fn defer_update(&mut self, cx: &mut Context<Self>) {
        self.updates.available = None;
        cx.notify();
    }

    fn update_progress(&mut self, line: String, cx: &mut Context<Self>) {
        self.tell(line.clone(), cx);
        self.updates.progress = Some(line);
        cx.notify();
    }

    fn download_update(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.updates.progress.is_some()
            || self.updates.checking
            || self.store.read(cx).is_offline()
        {
            return;
        }
        let Some(asset) = self
            .updates
            .available
            .take()
            .and_then(|update| update.download)
        else {
            return;
        };
        let guard = self.store.read(cx).guard().clone();
        let kind = self.updates.kind.clone();
        self.update_progress("Preparing update…".to_owned(), cx);
        // Coalesce chunks. Dropping the sender ends the receiver without a timer.
        let (tx, mut rx) = tokio::sync::watch::channel(String::new());
        let task = cx.background_spawn(async move {
            let mut last = String::new();
            run_update(updater::prepare(&kind, &guard, &asset, |count, total| {
                let line = match total {
                    Some(size) if size > 0 => format!("Downloading Houki… {}%", count * 100 / size),
                    _ => format!("Downloading Houki… {:.1} MiB", count as f64 / 1048576.),
                };
                if line != last {
                    last.clone_from(&line);
                    let _ = tx.send(line);
                }
            }))
        });
        cx.spawn_in(window, async move |this, cx| {
            while rx.changed().await.is_ok() {
                let line = rx.borrow_and_update().clone();
                if this
                    .update(cx, |this, cx| this.update_progress(line, cx))
                    .is_err()
                {
                    return;
                }
            }
            let result = task.await;
            let _ = this.update_in(cx, |this, window, cx| {
                this.updates.progress = None;
                if this.exiting {
                    return;
                }
                match result.and_then(|ready| {
                    // Saved before anything is replaced; a failed save stops the update.
                    this.remember_window(window, cx);
                    this.store.update(cx, |store, _| store.save_now())?;
                    ready.launch()
                }) {
                    Ok(updater::ApplyOutcome::RestartPending) => {
                        this.release_tray();
                        this.exiting = true;
                        cx.quit();
                    }
                    Err(error) => {
                        this.tell("Update failed.", cx);
                        this.show("Update failed", error.to_string(), window, cx);
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    pub(super) fn update_bar(&self, cx: &mut Context<Self>) -> Option<impl IntoElement + use<>> {
        let colors = crate::theme::theme(cx).colors;
        let bar = div()
            .flex()
            .flex_none()
            .items_center()
            .h(px(super::UPDATE_ROW))
            .px(px(8.))
            .gap(px(5.))
            .bg(colors.panel)
            .border_b_1()
            .border_color(colors.line);
        if let Some(progress) = &self.updates.progress {
            return Some(bar.child(progress.clone()));
        }
        let update = self.updates.available.as_ref()?;
        Some(
            bar.child(
                div()
                    .flex_1()
                    .truncate()
                    .child(format!("Houki {} is available.", update.version)),
            )
            .when(update.download.is_some(), |this| {
                this.child(
                    div().debug_selector(|| "update-restart".into()).child(
                        Button::new("update-restart", "Update & restart")
                            .compact()
                            .on_click(
                                cx.listener(|this, _, window, cx| this.download_update(window, cx)),
                            ),
                    ),
                )
            })
            .child(
                Button::new("update-notes", "Release notes")
                    .compact()
                    .on_click(cx.listener(|this, _, window, cx| this.release_notes(window, cx))),
            )
            .child(
                div().debug_selector(|| "update-later".into()).child(
                    Button::new("update-later", "Later")
                        .compact()
                        .on_click(cx.listener(|this, _, _, cx| this.defer_update(cx))),
                ),
            ),
        )
    }
}
