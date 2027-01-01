//! Restoring our windows on wlroots compositors, which tray hosts and notification servers
//! there often give no activation token for. `wlr-foreign-toplevel-management` can lift a
//! minimize; KDE and GNOME do not offer it and go by the token instead.

use std::sync::OnceLock;
use wayland_client::{
    Connection, Dispatch, Proxy as _, QueueHandle, event_created_child,
    globals::{GlobalListContents, registry_queue_init},
    protocol::{wl_registry::WlRegistry, wl_seat::WlSeat},
};
use wayland_protocols::xdg::activation::v1::client::xdg_activation_v1::XdgActivationV1;
use wayland_protocols_wlr::foreign_toplevel::v1::client::{
    zwlr_foreign_toplevel_handle_v1::{self as handle, ZwlrForeignToplevelHandleV1},
    zwlr_foreign_toplevel_manager_v1::{self as manager, ZwlrForeignToplevelManagerV1},
};

#[derive(Default)]
struct Toplevel {
    title: String,
    app_id: String,
    minimized: bool,
}

#[derive(Default)]
struct State {
    toplevels: Vec<(ZwlrForeignToplevelHandleV1, Toplevel)>,
}

impl State {
    fn entry(&mut self, handle: &ZwlrForeignToplevelHandleV1) -> Option<&mut Toplevel> {
        self.toplevels
            .iter_mut()
            .find(|(held, _)| held.id() == handle.id())
            .map(|(_, toplevel)| toplevel)
    }
}

impl Dispatch<WlRegistry, GlobalListContents> for State {
    fn event(
        _: &mut Self,
        _: &WlRegistry,
        _: <WlRegistry as wayland_client::Proxy>::Event,
        _: &GlobalListContents,
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<WlSeat, ()> for State {
    fn event(
        _: &mut Self,
        _: &WlSeat,
        _: <WlSeat as wayland_client::Proxy>::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, ()> for State {
    fn event(
        state: &mut Self,
        _: &ZwlrForeignToplevelManagerV1,
        event: manager::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        if let manager::Event::Toplevel { toplevel } = event {
            state.toplevels.push((toplevel, Toplevel::default()));
        }
    }

    event_created_child!(State, ZwlrForeignToplevelManagerV1, [
        manager::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, ()> for State {
    fn event(
        state: &mut Self,
        toplevel: &ZwlrForeignToplevelHandleV1,
        event: handle::Event,
        _: &(),
        _: &Connection,
        _: &QueueHandle<Self>,
    ) {
        let Some(entry) = state.entry(toplevel) else {
            return;
        };
        match event {
            handle::Event::Title { title } => entry.title = title,
            handle::Event::AppId { app_id } => entry.app_id = app_id,
            handle::Event::State { state } => {
                entry.minimized = state
                    .as_chunks::<4>()
                    .0
                    .contains(&(handle::State::Minimized as u32).to_ne_bytes());
            }
            _ => {}
        }
    }
}

/// Which of our windows "show Houki" means: whatever is minimized, else the main window,
/// whose title is the app's name, alone or after the room's.
fn wanted(toplevels: &[&Toplevel]) -> Vec<usize> {
    let ours = |toplevel: &&Toplevel| toplevel.app_id == "houki";
    let minimized: Vec<usize> = (0..toplevels.len())
        .filter(|&at| ours(&toplevels[at]) && toplevels[at].minimized)
        .collect();
    if !minimized.is_empty() {
        return minimized;
    }
    (0..toplevels.len())
        .filter(|&at| {
            let title = toplevels[at].title.as_str();
            ours(&toplevels[at])
                && (title == "Houki" || title.ends_with(" - Houki"))
                && title != "Preferences - Houki"
        })
        .take(1)
        .collect()
}

fn run() -> Option<()> {
    let conn = Connection::connect_to_env().ok()?;
    let (globals, mut queue) = registry_queue_init::<State>(&conn).ok()?;
    let qh = queue.handle();
    let manager: ZwlrForeignToplevelManagerV1 = globals.bind(&qh, 1..=3, ()).ok()?;
    let seat: WlSeat = globals.bind(&qh, 1..=1, ()).ok()?;
    let mut state = State::default();
    // One trip for the windows, another for what each of them says about itself.
    queue.roundtrip(&mut state).ok()?;
    queue.roundtrip(&mut state).ok()?;
    let listed: Vec<&Toplevel> = state.toplevels.iter().map(|(_, top)| top).collect();
    for at in wanted(&listed) {
        let (window, toplevel) = &state.toplevels[at];
        if toplevel.minimized {
            window.unset_minimized();
        }
        window.activate(&seat);
    }
    manager.stop();
    queue.roundtrip(&mut state).ok()?;
    Some(())
}

/// Whether the compositor offers any of `interfaces`.
fn advertises(interfaces: &[&str]) -> bool {
    let Ok(conn) = Connection::connect_to_env() else {
        return false;
    };
    let Ok((globals, _queue)) = registry_queue_init::<State>(&conn) else {
        return false;
    };
    globals.contents().with_list(|list| {
        list.iter()
            .any(|global| interfaces.contains(&global.interface.as_str()))
    })
}

/// Whether the compositor lets a minimized window ask to come back at all. Without either
/// protocol, and without a taskbar, a window Houki minimized could be gone for good.
pub fn restorable() -> bool {
    static RESTORABLE: OnceLock<bool> = OnceLock::new();
    *RESTORABLE.get_or_init(|| {
        advertises(&[
            XdgActivationV1::interface().name,
            ZwlrForeignToplevelManagerV1::interface().name,
        ])
    })
}

/// Whether the compositor lets a window be anchored to a corner of the screen. GNOME's
/// does not.
pub fn layer_shell() -> bool {
    static LAYER_SHELL: OnceLock<bool> = OnceLock::new();
    *LAYER_SHELL.get_or_init(|| advertises(&["zwlr_layer_shell_v1"]))
}

/// Restores from a thread of its own; does nothing where the protocol is missing.
pub fn restore() {
    let _ = std::thread::Builder::new()
        .name("houki-restore".into())
        .spawn(run);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minimized_windows_come_back_before_the_main_one_is_raised() {
        let top = |title: &str, app_id: &str, minimized| Toplevel {
            title: title.into(),
            app_id: app_id.into(),
            minimized,
        };
        let other = top("#a - Houki", "browser", true);
        let preferences = top("Preferences - Houki", "houki", false);
        let main = top("#general - Houki", "houki", false);
        assert_eq!(wanted(&[&other, &preferences, &main]), [2]);
        let gone = top("Houki", "houki", true);
        assert_eq!(wanted(&[&other, &preferences, &gone]), [2]);
    }
}
