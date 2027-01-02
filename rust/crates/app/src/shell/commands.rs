//! Everything the shell can do, and the menus that ask for it. Menu item ids are indexes
//! into the table built with the menu, so a choice never has to be parsed back.

use crate::{
    icons::glyph,
    ui::{MenuEntry, MenuItem},
};
use aaacord_state::{
    Layout, Room, Settings, Workspace,
    shortcuts::Action,
    sidebar::{self, Row, RowKind},
    workspace::{DM_GROUP_ID, FAVORITES_ID},
};
use aaacord_types::Id;

#[derive(Clone, Debug, PartialEq)]
pub enum Cmd {
    Run(Action),
    SelectTab(usize),
    Open(Id),
    Close(Id),
    CloseOthers(Id),
    CloseRight(Id),
    ShiftTab(Id, isize),
    ToggleStar(Id),
    MarkRead(Id),
    MarkGroup(Id),
    MarkAll,
    /// Folds or unfolds a sidebar section or category.
    ToggleFold(Id),
    CopyId(Id),
    /// Moves a server, direct message or channel row up or down.
    Step(Box<Row>, isize),
    FavoriteServer(Id),
    ToggleMute(Id),
    NewGroup(Option<Id>),
    AssignGroup {
        server: Id,
        group: Id,
    },
    Ungroup(Id),
    RenameGroup(Id),
    LetterGroup(Id),
    ColorGroup(Id, &'static str),
    StepGroup(Id, isize),
    DeleteGroup(Id),
    ToggleTabBar,
    ToggleTopmost,
    /// Show a voice channel or DM and join its call.
    JoinVoice(Id),
    LeaveCall,
    /// Watch a stream in the current call.
    Watch(Id),
    VoiceSettings,
    Pins,
    OpenAddons,
    OpenMessageLog,
    SplitRight(Option<Id>),
    SplitBelow(Option<Id>),
    DockTools {
        below: bool,
    },
    CloseSplit,
    OpenSearch,
    OpenFriends,
    OpenNotifications,
    OpenSelfProfile,
    OpenAccounts,
    OpenSignIn,
    OpenJoinServer,
    OpenLeaveServer(Id),
    OpenServerNickname(Id),
    OpenCreateInvite(Id),
    ToggleThreads,
    OpenCreateThread,
    LoadOlder,
    OpenProfile(Id),
    Exit,
    CheckForUpdates,
    About,
}

/// The commands behind the menu being shown.
#[derive(Debug, Default)]
pub struct Table {
    commands: Vec<Cmd>,
    /// The session cannot keep a window above others.
    pub wayland: bool,
}

impl Table {
    pub fn clear(&mut self) {
        self.commands.clear();
    }

    pub fn get(&self, id: &str) -> Option<Cmd> {
        self.commands.get(id.parse::<usize>().ok()?).cloned()
    }

    fn item(&mut self, label: &str, command: Cmd) -> MenuItem {
        self.commands.push(command);
        MenuItem::new((self.commands.len() - 1).to_string(), label.to_string())
    }
}

/// An item for a feature that has not been ported yet: visible, never pretending to work.
fn later(label: &'static str) -> MenuEntry {
    MenuItem::new(label, label).enabled(false).into()
}

fn shortcut(settings: &Settings, action: Action) -> String {
    let chord = action.chord(settings);
    if chord.is_empty() {
        String::new()
    } else {
        chord.to_string()
    }
}

/// What the Voice menu may offer now; the shell reads it from the call center.
#[derive(Clone, Debug, Default)]
pub struct VoiceMenu {
    pub join_label: &'static str,
    /// The channel or DM Join would call.
    pub join: Option<Id>,
    pub in_call: bool,
    /// Whether we are muted, while that can be changed.
    pub muted: Option<bool>,
    pub deafened: Option<bool>,
    /// The Go Live window is open.
    pub sharing_open: bool,
    pub can_share: bool,
    /// Who else in the call is streaming, with their names.
    pub streams: Vec<(Id, String)>,
}

fn voice_entries(voice: &VoiceMenu, settings: &Settings, table: &mut Table) -> Vec<MenuEntry> {
    let run = |table: &mut Table, label: &str, action: Action, enabled: bool| -> MenuEntry {
        table
            .item(label, Cmd::Run(action))
            .shortcut(shortcut(settings, action))
            .enabled(enabled)
            .into()
    };
    let join_label = if voice.join_label.is_empty() {
        "Join voice"
    } else {
        voice.join_label
    };
    let join = match &voice.join {
        Some(room) => table.item(join_label, Cmd::JoinVoice(room.clone())).into(),
        None => later(join_label),
    };
    let leave = table
        .item("Leave voice", Cmd::LeaveCall)
        .enabled(voice.in_call)
        .into();
    let watch = if voice.streams.is_empty() {
        later("Watch stream")
    } else {
        let streams = voice
            .streams
            .iter()
            .map(|(owner, name)| table.item(name, Cmd::Watch(owner.clone())).into())
            .collect();
        MenuItem::new("watch", "Watch stream")
            .submenu(streams)
            .into()
    };
    let mute = if voice.muted == Some(true) {
        "Unmute"
    } else {
        "Mute"
    };
    let deafen = if voice.deafened == Some(true) {
        "Undeafen"
    } else {
        "Deafen"
    };
    let live = if voice.sharing_open {
        "Show my stream"
    } else {
        "Go Live…"
    };
    vec![
        join,
        run(
            table,
            "Open voice mixer…",
            Action::CallDetails,
            voice.in_call,
        ),
        run(table, mute, Action::MuteVoice, voice.muted.is_some()),
        run(table, deafen, Action::DeafenVoice, voice.deafened.is_some()),
        leave,
        MenuEntry::Separator,
        run(
            table,
            live,
            Action::ShareScreen,
            voice.sharing_open || voice.can_share,
        ),
        watch,
        MenuEntry::Separator,
        table
            .item("Voice & video settings…", Cmd::VoiceSettings)
            .into(),
    ]
}

pub const MENUS: [&str; 6] = ["View", "Workspace", "Channel", "Voice", "Tools", "Help"];

/// The entries of one menu bar title.
pub fn menu(
    index: usize,
    settings: &Settings,
    workspace: &Workspace,
    voice: &VoiceMenu,
    split_open: bool,
    table: &mut Table,
) -> Vec<MenuEntry> {
    table.clear();
    let current = workspace.current();
    let room = current.filter(|room| !room.is_page());
    let room_id = room.map(|room| room.channel.id.clone());
    let run = |table: &mut Table, label: &str, action: Action| -> MenuItem {
        table
            .item(label, Cmd::Run(action))
            .shortcut(shortcut(settings, action))
    };
    match index {
        0 => vec![
            run(table, "Show sidebar", Action::ToggleSidebar)
                .checked(settings.show_sidebar)
                .into(),
            run(table, "Show member list", Action::ToggleMembers)
                .checked(settings.show_member_list)
                .into(),
            run(table, "Theme…", Action::Theme).into(),
            table
                .item("Show tab bar", Cmd::ToggleTabBar)
                .checked(settings.show_tabs)
                .into(),
            run(table, "Show status bar", Action::ToggleStatus)
                .checked(settings.show_status)
                .into(),
            table
                .item("Always on top", Cmd::ToggleTopmost)
                .checked(settings.topmost)
                .enabled(!table.wayland)
                .into(),
            MenuEntry::Separator,
            run(table, "Larger text", Action::Bigger).into(),
            run(table, "Smaller text", Action::Smaller).into(),
        ],
        1 => vec![
            table
                .item("Split current channel right", Cmd::SplitRight(None))
                .enabled(current.is_some())
                .into(),
            table
                .item("Split current channel below", Cmd::SplitBelow(None))
                .enabled(current.is_some())
                .into(),
            table
                .item("Dock tools right", Cmd::DockTools { below: false })
                .into(),
            table
                .item("Dock tools below", Cmd::DockTools { below: true })
                .into(),
            table
                .item("Close split", Cmd::CloseSplit)
                .enabled(split_open)
                .into(),
            MenuEntry::Separator,
            run(table, "Find a channel…", Action::Switch).into(),
            run(table, "Next tab", Action::NextTab).into(),
            run(table, "Close tab", Action::CloseTab)
                .enabled(current.is_some())
                .into(),
            run(table, "Reopen closed tab", Action::Reopen).into(),
            run(table, "Previous tab", Action::PrevTab).into(),
            run(table, "Go back", Action::Back).into(),
            run(table, "Go forward", Action::Forward).into(),
            MenuEntry::Separator,
            table.item("Exit", Cmd::Exit).into(),
        ],
        2 => vec![
            run(table, "Toggle favorite", Action::Star)
                .enabled(current.is_some_and(|room| !room.is_page()))
                .into(),
            run(table, "Find in this channel", Action::Find).into(),
            table.item("Search conversations…", Cmd::OpenSearch).into(),
            table
                .item("Pinned messages…", Cmd::Pins)
                .enabled(room.is_some())
                .into(),
            run(table, "Bookmarks…", Action::Bookmarks).into(),
            run(table, "Activity…", Action::Inbox).into(),
            table
                .item("Threads…", Cmd::ToggleThreads)
                .enabled(room.is_some_and(super::header::has_threads))
                .into(),
            run(table, "Mark read", Action::MarkChannel)
                .enabled(room_id.is_some())
                .into(),
            table
                .item("Mark all loaded channels read", Cmd::MarkAll)
                .into(),
            run(table, "Refresh messages", Action::Refresh)
                .enabled(room.is_some())
                .into(),
            table
                .item("Load older messages", Cmd::LoadOlder)
                .enabled(room.is_some())
                .into(),
            MenuEntry::Separator,
            run(table, "Attach files…", Action::Attach)
                .enabled(room.is_some())
                .into(),
        ],
        3 => voice_entries(voice, settings, table),
        4 => vec![
            table.item("My profile…", Cmd::OpenSelfProfile).into(),
            table.item("Friends…", Cmd::OpenFriends).into(),
            table.item("Notifications…", Cmd::OpenNotifications).into(),
            table.item("Add a server…", Cmd::OpenJoinServer).into(),
            table.item("Message log…", Cmd::OpenMessageLog).into(),
            table.item("Add-ons…", Cmd::OpenAddons).into(),
            MenuEntry::Separator,
            table.item("Accounts…", Cmd::OpenAccounts).into(),
            run(table, "Preferences…", Action::Preferences)
                .glyph(glyph::SETTINGS)
                .into(),
            table.item("Set status", Cmd::OpenSelfProfile).into(),
        ],
        _ => vec![
            run(table, "Keyboard shortcuts", Action::Help).into(),
            table
                .item("Check for updates…", Cmd::CheckForUpdates)
                .into(),
            MenuEntry::Separator,
            table.item("About", Cmd::About).into(),
        ],
    }
}

/// The menu of a sidebar row. Empty when the row has none.
pub fn row_menu(
    row: &Row,
    rows: &[Row],
    settings: &Settings,
    workspace: &Workspace,
    layout: &Layout,
    joinable: bool,
    table: &mut Table,
) -> Vec<MenuEntry> {
    table.clear();
    let id = row.id.clone();
    let mut entries: Vec<MenuEntry> = Vec::new();
    let steps = |table: &mut Table, up: &str, down: &str, entries: &mut Vec<MenuEntry>| {
        for (label, delta) in [(up, -1), (down, 1)] {
            let possible = can_step(rows, row, settings, workspace, delta);
            entries.push(
                table
                    .item(label, Cmd::Step(Box::new(row.clone()), delta))
                    .enabled(possible)
                    .into(),
            );
        }
    };
    let mute = |table: &mut Table| -> MenuEntry {
        let label = if layout.muted.contains(&id) {
            "Unmute notifications"
        } else {
            "Mute notifications"
        };
        table.item(label, Cmd::ToggleMute(id.clone())).into()
    };
    match &row.kind {
        RowKind::Channel { kind } => {
            if kind.is_voice() {
                let label = if row.locked {
                    "Join voice (Locked)"
                } else {
                    "Join voice"
                };
                entries.push(
                    table
                        .item(label, Cmd::JoinVoice(id.clone()))
                        .enabled(joinable)
                        .into(),
                );
                entries.push(table.item("Open text chat", Cmd::Open(id.clone())).into());
            } else {
                entries.push(table.item("Open tab", Cmd::Open(id.clone())).into());
            }
            let starred = layout.stars.contains(&id);
            entries.push(
                table
                    .item(
                        if starred {
                            "Remove favorite"
                        } else {
                            "Add favorite"
                        },
                        Cmd::ToggleStar(id.clone()),
                    )
                    .into(),
            );
            entries.push(table.item("Mark read", Cmd::MarkRead(id.clone())).into());
            entries.push(
                table
                    .item("Copy channel ID", Cmd::CopyId(id.clone()))
                    .into(),
            );
            steps(table, "Move up", "Move down", &mut entries);
            entries.push(MenuEntry::Separator);
            entries.push(mute(table));
        }
        RowKind::Section { favorite, .. } => {
            if &*id == FAVORITES_ID {
                return Vec::new();
            }
            entries.push(
                table
                    .item("Mark group read", Cmd::MarkGroup(id.clone()))
                    .into(),
            );
            if &*id != DM_GROUP_ID {
                entries.push(
                    table
                        .item(
                            if *favorite {
                                "Remove favorite server"
                            } else {
                                "Add favorite server"
                            },
                            Cmd::FavoriteServer(id.clone()),
                        )
                        .into(),
                );
                steps(table, "Move server up", "Move server down", &mut entries);
                let groups = settings.server_groups_of(workspace.id());
                let inside = groups.iter().find(|g| g.server_ids.contains(&id));
                let mut choices: Vec<MenuEntry> = groups
                    .iter()
                    .map(|group| {
                        let assign = Cmd::AssignGroup {
                            server: id.clone(),
                            group: group.id.clone(),
                        };
                        table
                            .item(&group.name, assign)
                            .checked(inside.is_some_and(|g| g.id == group.id))
                            .into()
                    })
                    .collect();
                if !choices.is_empty() {
                    choices.push(MenuEntry::Separator);
                }
                choices.push(
                    table
                        .item("New group…", Cmd::NewGroup(Some(id.clone())))
                        .into(),
                );
                entries.push(
                    MenuItem::new("to-group", "Add to server group")
                        .submenu(choices)
                        .into(),
                );
                entries.push(
                    table
                        .item("Remove from group", Cmd::Ungroup(id.clone()))
                        .enabled(inside.is_some())
                        .into(),
                );
                entries.push(MenuEntry::Separator);
                entries.push(
                    table
                        .item("Create invite…", Cmd::OpenCreateInvite(id.clone()))
                        .into(),
                );
                entries.push(
                    table
                        .item("Edit nickname…", Cmd::OpenServerNickname(id.clone()))
                        .into(),
                );
                entries.push(
                    table
                        .item("Leave server…", Cmd::OpenLeaveServer(id.clone()))
                        .into(),
                );
            }
            entries.push(MenuEntry::Separator);
            entries.push(mute(table));
        }
        RowKind::ServerGroup { .. } => {
            let groups = settings.server_groups_of(workspace.id());
            let Some(at) = groups.iter().position(|g| g.section_id() == *id.as_ref()) else {
                return Vec::new();
            };
            let group = &groups[at];
            let key = group.id.clone();
            entries.push(
                table
                    .item("Rename group…", Cmd::RenameGroup(key.clone()))
                    .into(),
            );
            entries.push(
                table
                    .item("Change letter/icon…", Cmd::LetterGroup(key.clone()))
                    .into(),
            );
            let colors = aaacord_state::palette::ServerGroupPalette::CHOICES
                .iter()
                .map(|choice| {
                    table
                        .item(choice.0, Cmd::ColorGroup(key.clone(), choice.1))
                        .checked(group.color.eq_ignore_ascii_case(choice.1))
                        .into()
                })
                .collect();
            entries.push(
                MenuItem::new("color", "Change color…")
                    .submenu(colors)
                    .into(),
            );
            entries.push(
                table
                    .item("Move group up", Cmd::StepGroup(key.clone(), -1))
                    .enabled(at > 0)
                    .into(),
            );
            entries.push(
                table
                    .item("Move group down", Cmd::StepGroup(key.clone(), 1))
                    .enabled(at + 1 < groups.len())
                    .into(),
            );
            entries.push(table.item("Delete group", Cmd::DeleteGroup(key)).into());
        }
        RowKind::Friends
        | RowKind::Notifications
        | RowKind::Category
        | RowKind::Participant { .. } => {}
    }
    entries
}

/// The nearest row in `delta`'s direction that this row may trade places with.
pub fn step_target<'a>(
    rows: &'a [Row],
    row: &Row,
    settings: &Settings,
    workspace: &Workspace,
    delta: isize,
) -> Option<&'a Row> {
    let at = rows.iter().position(|other| other.same_entry(row))?;
    let allowed = |other: &&Row| sidebar::can_reorder(settings, workspace, row, other);
    if delta < 0 {
        rows[..at].iter().rev().find(allowed)
    } else {
        rows[at + 1..].iter().find(allowed)
    }
}

fn can_step(
    rows: &[Row],
    row: &Row,
    settings: &Settings,
    workspace: &Workspace,
    delta: isize,
) -> bool {
    step_target(rows, row, settings, workspace, delta).is_some()
}

/// The menu of a tab.
pub fn tab_menu(
    id: &Id,
    workspace: &Workspace,
    layout: &Layout,
    table: &mut Table,
) -> Vec<MenuEntry> {
    table.clear();
    let tabs = workspace.tabs();
    let Some(at) = tabs.iter().position(|tab| tab == id) else {
        return Vec::new();
    };
    let mut entries: Vec<MenuEntry> = vec![
        table
            .item("Move left", Cmd::ShiftTab(id.clone(), -1))
            .enabled(at > 0)
            .into(),
        table
            .item("Move right", Cmd::ShiftTab(id.clone(), 1))
            .enabled(at + 1 < tabs.len())
            .into(),
    ];
    if !Room::is_page_id(id) {
        let label = if layout.stars.contains(id) {
            "Remove favorite"
        } else {
            "Add favorite"
        };
        entries.push(table.item(label, Cmd::ToggleStar(id.clone())).into());
    }
    entries.push(MenuEntry::Separator);
    entries.push(table.item("Close tab", Cmd::Close(id.clone())).into());
    entries.push(
        table
            .item("Close other tabs", Cmd::CloseOthers(id.clone()))
            .enabled(tabs.len() > 1)
            .into(),
    );
    entries.push(
        table
            .item("Close tabs to the right", Cmd::CloseRight(id.clone()))
            .enabled(at + 1 < tabs.len())
            .into(),
    );
    entries.push(
        table
            .item("Reopen closed tab", Cmd::Run(Action::Reopen))
            .into(),
    );
    entries.push(
        table
            .item("Split right", Cmd::SplitRight(Some(id.clone())))
            .into(),
    );
    entries.push(
        table
            .item("Split below", Cmd::SplitBelow(Some(id.clone())))
            .into(),
    );
    entries
}

#[cfg(test)]
mod tests {
    use super::*;
    use aaacord_state::sidebar::{SidebarInput, rows};

    fn demo() -> (Settings, Workspace) {
        let mut settings = Settings::default();
        let layout = settings.profile_mut(aaacord_types::DEMO_ID);
        let workspace = aaacord_state::sample::create(layout, chrono::Utc::now());
        (settings, workspace)
    }

    fn items(entries: &[MenuEntry]) -> Vec<&MenuItem> {
        entries
            .iter()
            .flat_map(|entry| match entry {
                MenuEntry::Item(item) if item.submenu.is_empty() => vec![item],
                MenuEntry::Item(item) => items(&item.submenu),
                MenuEntry::Separator | MenuEntry::QuickBar(_) => Vec::new(),
            })
            .collect()
    }

    #[test]
    fn every_enabled_menu_item_has_a_command_and_the_rest_are_disabled() {
        let (settings, workspace) = demo();
        let mut table = Table::default();
        for index in 0..MENUS.len() {
            let entries = menu(
                index,
                &settings,
                &workspace,
                &VoiceMenu::default(),
                false,
                &mut table,
            );
            for item in items(&entries) {
                assert_eq!(
                    table.get(&item.id).is_some(),
                    item.enabled || item.id.parse::<usize>().is_ok(),
                    "{}",
                    item.label
                );
            }
        }
    }

    #[test]
    fn row_menus_offer_what_applies_to_the_row() {
        let (settings, mut workspace) = demo();
        let layout = settings.profiles[aaacord_types::DEMO_ID].clone();
        workspace.restore(true, &layout);
        let all = rows(&SidebarInput::new(&workspace, &settings));
        let mut table = Table::default();
        let mut labels = |row: &Row| -> Vec<String> {
            items(&row_menu(
                row, &all, &settings, &workspace, &layout, false, &mut table,
            ))
            .iter()
            .map(|item| item.label.to_string())
            .collect()
        };
        let friends = all.iter().find(|r| r.kind == RowKind::Friends);
        assert!(labels(friends.expect("friends")).is_empty());
        let general = all.iter().find(|r| &*r.id == "studio/general");
        let channel = labels(general.expect("a channel"));
        assert!(channel.contains(&"Open tab".to_string()));
        assert!(channel.contains(&"Mute notifications".to_string()));
        let studio = all.iter().find(|r| &*r.id == "studio" && r.is_server());
        let server = labels(studio.expect("a server"));
        assert!(server.contains(&"Add favorite server".to_string()));
        assert!(server.contains(&"New group…".to_string()));
    }

    #[test]
    fn moving_a_channel_finds_its_neighbour_in_the_same_category() {
        let (settings, mut workspace) = demo();
        let layout = settings.profiles[aaacord_types::DEMO_ID].clone();
        workspace.restore(true, &layout);
        let all = rows(&SidebarInput::new(&workspace, &settings));
        let general = all
            .iter()
            .find(|r| &*r.id == "studio/general")
            .expect("general");
        let up = step_target(&all, general, &settings, &workspace, -1).expect("a row above");
        assert_eq!(up.group_id, general.group_id);
        assert_eq!(up.category_id, general.category_id);
    }
}
